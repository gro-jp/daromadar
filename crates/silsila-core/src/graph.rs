//! `Graph` (the engine entry point) and `Space` (one namespace) with the commit protocol of spec 03 §4.7.

use std::collections::{BTreeMap, HashMap};
use std::fmt;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, PoisonError, RwLock, RwLockReadGuard, RwLockWriteGuard};

use crate::arena::Arena;
use crate::config::SilsilaConfig;
use crate::error::{SilsilaError, StoreError};
use crate::inject::{Clock, IdGen};
use crate::model::{
    EpochMs, FactVersion, FactVersionId, Interval, NamespaceId, NamespaceName, NamespaceRecord,
    NodeId, NodeRecord, PredicateDef, PredicateName, Rev, RevisionInfo,
};
use crate::ops::{WriteBatch, WriteResult};
use crate::plan::{Planned, dedup_result, plan_write};
use crate::ppr::{PprReference, PprRequest, PprResult};
use crate::query::{
    EdgePage, FactPage, FactQuery, NeighbourQuery, NodeCursor, NodeLookup, RevisionChanges,
    SpaceStats, VersionCursor,
};
use crate::redact::{
    PlannedRedaction, RedactRequest, RedactResult, RedactTicket, plan_redaction, version_request,
};
use crate::store::{AppendOutcome, CreateOutcome, GraphStore, RevisionBatch};
use crate::view::{TemporalView, TxView};

/// Batches fetched per `revisions_since` call during catch-up.
const CATCH_UP_PAGE: u32 = 256;

struct GraphShared {
    store: Arc<dyn GraphStore>,
    clock: Arc<dyn Clock>,
    ids: Arc<dyn IdGen>,
    cfg: SilsilaConfig,
}

/// The engine entry point. A host holds one `Arc<Graph>`, resolves each namespace by name once, keeps the
/// engine-generated ids, and gets one `Arc<Space>` per namespace from [`Graph::space`].
pub struct Graph {
    shared: Arc<GraphShared>,
    spaces: RwLock<HashMap<NamespaceId, Arc<Space>>>,
}

impl fmt::Debug for Graph {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Graph")
            .field("cfg", &self.shared.cfg)
            .finish_non_exhaustive()
    }
}

impl Graph {
    /// A graph over `store`. Limits in `cfg` above the constants of [`crate::limits`] are clamped.
    pub fn new(
        store: Arc<dyn GraphStore>,
        clock: Arc<dyn Clock>,
        ids: Arc<dyn IdGen>,
        cfg: SilsilaConfig,
    ) -> Self {
        Self {
            shared: Arc::new(GraphShared {
                store,
                clock,
                ids,
                cfg: cfg.clamped(),
            }),
            spaces: RwLock::new(HashMap::new()),
        }
    }

    /// Creates a namespace; idempotent by name: same attributes → the existing id; different attributes →
    /// `NamespaceConflict`.
    pub async fn create_namespace(
        &self,
        name: &NamespaceName,
        attributes: BTreeMap<String, String>,
    ) -> Result<NamespaceId, SilsilaError> {
        let record = NamespaceRecord {
            id: NamespaceId(self.shared.ids.new_uuid()),
            name: name.clone(),
            created_at_ms: EpochMs(self.shared.clock.now_ms()),
            attributes,
        };
        match self.shared.store.create_namespace(&record).await? {
            CreateOutcome::Created => Ok(record.id),
            CreateOutcome::Existing(existing) if existing.attributes == record.attributes => {
                Ok(existing.id)
            }
            CreateOutcome::Existing(_) => Err(SilsilaError::NamespaceConflict),
        }
    }

    /// The id of an existing namespace.
    pub async fn lookup_namespace(
        &self,
        name: &NamespaceName,
    ) -> Result<Option<NamespaceId>, SilsilaError> {
        Ok(self
            .shared
            .store
            .namespace_by_name(name)
            .await?
            .map(|r| r.id))
    }

    /// Every namespace, sorted by name.
    pub async fn list_namespaces(&self) -> Result<Vec<NamespaceRecord>, SilsilaError> {
        Ok(self.shared.store.list_namespaces().await?)
    }

    /// The namespace's handle; loads it on first use (`store.load_namespace`) and caches it.
    pub async fn space(&self, ns: NamespaceId) -> Result<Arc<Space>, SilsilaError> {
        if let Some(s) = self.registry().get(&ns) {
            return Ok(s.clone());
        }
        let snapshot = self
            .shared
            .store
            .load_namespace(ns)
            .await
            .map_err(|e| match e {
                StoreError::NamespaceNotFound(id) => SilsilaError::NamespaceNotFound(id),
                other => SilsilaError::Store(other),
            })?;
        let space = Arc::new(Space {
            shared: self.shared.clone(),
            id: ns,
            writer: tokio::sync::Mutex::new(()),
            arena: RwLock::new(Arena::load(snapshot)?),
            needs_resync: AtomicBool::new(false),
        });
        let mut reg = self.spaces.write().unwrap_or_else(PoisonError::into_inner);
        Ok(reg.entry(ns).or_insert(space).clone())
    }

    /// Drops the cached arena; the next [`Graph::space`] reloads it.
    pub fn evict(&self, ns: NamespaceId) {
        self.spaces
            .write()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(&ns);
    }

    fn registry(&self) -> RwLockReadGuard<'_, HashMap<NamespaceId, Arc<Space>>> {
        self.spaces.read().unwrap_or_else(PoisonError::into_inner)
    }
}

/// One namespace: synchronous reads under the arena read lock, writes serialised by an async writer mutex.
pub struct Space {
    shared: Arc<GraphShared>,
    id: NamespaceId,
    writer: tokio::sync::Mutex<()>,
    arena: RwLock<Arena>,
    needs_resync: AtomicBool,
}

impl fmt::Debug for Space {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Space")
            .field("id", &self.id)
            .field("head", &self.head())
            .finish_non_exhaustive()
    }
}

/// What one append path commits.
enum Commit {
    Write(RevisionBatch),
    Redaction(RevisionBatch),
}

impl Space {
    fn read(&self) -> RwLockReadGuard<'_, Arena> {
        self.arena.read().unwrap_or_else(PoisonError::into_inner)
    }

    fn write_lock(&self) -> RwLockWriteGuard<'_, Arena> {
        self.arena.write().unwrap_or_else(PoisonError::into_inner)
    }

    /// The arena, for crate tests that check internals.
    #[cfg(test)]
    pub(crate) fn arena(&self) -> RwLockReadGuard<'_, Arena> {
        self.read()
    }

    fn max_limit(&self) -> usize {
        self.shared.cfg.max_query_limit
    }

    /// The namespace id.
    pub fn id(&self) -> NamespaceId {
        self.id
    }

    /// The namespace record.
    pub fn record(&self) -> NamespaceRecord {
        self.read().record.clone()
    }

    /// The head revision.
    pub fn head(&self) -> Rev {
        self.read().head()
    }

    /// One revision's info.
    pub fn revision(&self, rev: Rev) -> Option<RevisionInfo> {
        let a = self.read();
        let i = usize::try_from(rev.0.checked_sub(1)?).ok()?;
        a.revisions.get(i).cloned()
    }

    /// `max { r : committed_at_ms(r) <= t }`, or 0 (§5.2).
    pub fn rev_at_time(&self, t: EpochMs) -> Rev {
        self.read().rev_at_time(t)
    }

    /// `committed_at_ms(r)`; revision 0 has the namespace's `created_at_ms`; `None` after the head.
    pub fn time_of_rev(&self, r: Rev) -> Option<EpochMs> {
        let a = self.read();
        (r <= a.head()).then(|| a.time_of_rev(r))
    }

    /// One predicate.
    pub fn predicate(&self, name: &PredicateName) -> Option<PredicateDef> {
        self.read().def(name).cloned()
    }

    /// Every predicate, sorted by name.
    pub fn predicates(&self) -> Vec<PredicateDef> {
        self.read()
            .predicates
            .values()
            .map(|(_, d)| d.clone())
            .collect()
    }

    /// A node visible at `tx` (created at or before the resolved revision).
    pub fn node(
        &self,
        lookup: &NodeLookup,
        tx: TxView,
    ) -> Result<Option<NodeRecord>, SilsilaError> {
        self.read().node(lookup, tx)
    }

    /// Facts visible in `q.view` (current / valid-at / as-of-revision / as-of-time / both axes).
    pub fn facts(&self, q: &FactQuery) -> Result<FactPage, SilsilaError> {
        self.read().facts(q, self.max_limit())
    }

    /// Every version ever written for the subject (optionally one predicate), any tx state, with the stored
    /// `tx_to`, in (tx_from, id) order.
    pub fn history(
        &self,
        subject: NodeId,
        predicate: Option<&PredicateName>,
    ) -> Result<Vec<FactVersion>, SilsilaError> {
        Ok(self.read().history(subject, predicate))
    }

    /// The valid-time timeline believed at `tx`: visible versions with `ValidView::All` (or
    /// `Overlapping(window)`).
    pub fn timeline(
        &self,
        subject: NodeId,
        tx: TxView,
        window: Option<Interval>,
    ) -> Result<Vec<FactVersion>, SilsilaError> {
        self.read().timeline(subject, tx, window)
    }

    /// Edges of a node.
    pub fn neighbours(&self, q: &NeighbourQuery) -> Result<EdgePage, SilsilaError> {
        self.read().neighbours(q, self.max_limit())
    }

    /// Visible node-object facts whose subject and object are both in `nodes`.
    pub fn induced_facts(
        &self,
        nodes: &[NodeId],
        view: TemporalView,
        limit: usize,
    ) -> Result<FactPage, SilsilaError> {
        self.read()
            .induced_facts(nodes, view, limit, self.max_limit())
    }

    /// Everything one revision changed (`RevisionInFuture` for revision 0 or after the head).
    pub fn revision_changes(&self, rev: Rev) -> Result<RevisionChanges, SilsilaError> {
        self.read().revision_changes(rev)
    }

    /// All versions in (tx_from, id) order with the stored `tx_to`, for host-side reindexing and export.
    pub fn scan_versions(&self, after: Option<VersionCursor>, limit: usize) -> Vec<FactVersion> {
        self.read()
            .scan_versions(after, limit.min(self.max_limit()))
    }

    /// All nodes in (created_rev, id) order, for host-side scans and export.
    pub fn scan_nodes(&self, after: Option<NodeCursor>, limit: usize) -> Vec<NodeRecord> {
        self.read().scan_nodes(after, limit.min(self.max_limit()))
    }

    /// Forward-push PPR (§7).
    pub fn ppr(&self, req: &PprRequest) -> Result<PprResult, SilsilaError> {
        self.read().ppr(req)
    }

    /// Power-iteration PPR (§7.5).
    pub fn ppr_reference(
        &self,
        req: &PprRequest,
        tol: f64,
        max_iter: u32,
    ) -> Result<PprReference, SilsilaError> {
        self.read().ppr_reference(req, tol, max_iter)
    }

    /// A PPR request with this engine's configured defaults.
    pub fn ppr_request(&self, seeds: Vec<(NodeId, f64)>, view: TemporalView) -> PprRequest {
        PprRequest::with_defaults(&self.shared.cfg.ppr_defaults, seeds, view)
    }

    /// Counts.
    pub fn stats(&self) -> SpaceStats {
        self.read().stats()
    }

    /// SIL-3, SIL-4 and SIL-5 at every revision (slow-tier verify routine, §6.4).
    pub fn verify_history(&self) -> Result<(), SilsilaError> {
        self.read().verify_history()
    }

    /// Writes one batch (§4.2, §4.7).
    pub async fn write(&self, batch: WriteBatch) -> Result<WriteResult, SilsilaError> {
        let _w = self.writer.lock().await;
        self.resync_if_needed().await?;
        for _ in 0..self.shared.cfg.write_retries {
            let planned = {
                let a = self.read();
                plan_write(
                    &a,
                    &batch,
                    self.shared.clock.now_ms(),
                    self.shared.ids.as_ref(),
                    &self.shared.cfg,
                )?
            };
            let (rb, result) = match planned {
                Planned::Dedup(rev) => return Ok(dedup_result(rev)),
                Planned::NoChange(result) => return Ok(result),
                Planned::Batch(rb, result) => (rb, result),
            };
            match self.commit(Commit::Write(*rb)).await? {
                Some(AppendOutcome::Appended) => return Ok(result),
                Some(AppendOutcome::Duplicate { rev }) => return Ok(dedup_result(rev)),
                None => {}
            }
        }
        Err(SilsilaError::Contention)
    }

    /// Redacts content under a host ticket (§4.8).
    pub async fn redact(&self, req: RedactRequest) -> Result<RedactResult, SilsilaError> {
        let _w = self.writer.lock().await;
        self.resync_if_needed().await?;
        for _ in 0..self.shared.cfg.write_retries {
            let planned = {
                let a = self.read();
                plan_redaction(&a, &req, self.shared.clock.now_ms())?
            };
            let (rb, result) = match planned {
                PlannedRedaction::Dedup(rev) => return Ok(RedactResult::dedup(rev)),
                PlannedRedaction::NoChange(result) => return Ok(result),
                PlannedRedaction::Batch(rb, result) => (rb, result),
            };
            match self.commit(Commit::Redaction(*rb)).await? {
                Some(AppendOutcome::Appended) => return Ok(result),
                Some(AppendOutcome::Duplicate { rev }) => return Ok(RedactResult::dedup(rev)),
                None => {}
            }
        }
        Err(SilsilaError::Contention)
    }

    /// The host entry point of §4.8: one version, `Expand::SameObject`, `RedactFields::ALL`, `source_id =
    /// ticket.id`, `idempotency_key = "redact:<ticket id>:<version>"`.
    pub async fn redact_version(
        &self,
        version: FactVersionId,
        ticket: RedactTicket,
    ) -> Result<RedactResult, SilsilaError> {
        self.redact(version_request(version, ticket)).await
    }

    /// Applies revisions another writer committed; returns the head.
    pub async fn refresh(&self) -> Result<Rev, SilsilaError> {
        let _w = self.writer.lock().await;
        self.catch_up().await?;
        Ok(self.head())
    }

    /// Appends one planned batch. `Some(outcome)` ends the write; `None` means a revision conflict, after which
    /// the arena caught up and the caller plans again.
    async fn commit(&self, c: Commit) -> Result<Option<AppendOutcome>, SilsilaError> {
        let (rb, outcome) = match c {
            Commit::Write(rb) => {
                let o = self.shared.store.append_revision(&rb).await;
                (rb, o)
            }
            Commit::Redaction(rb) => {
                let o = self.shared.store.redact(&rb).await;
                (rb, o)
            }
        };
        match outcome {
            Ok(AppendOutcome::Appended) => {
                if let Err(e) = self.write_lock().apply(&rb) {
                    self.needs_resync.store(true, Ordering::SeqCst);
                    return Err(e);
                }
                Ok(Some(AppendOutcome::Appended))
            }
            Ok(dup @ AppendOutcome::Duplicate { .. }) => {
                self.catch_up().await?;
                Ok(Some(dup))
            }
            Err(StoreError::RevisionConflict { .. }) => {
                self.catch_up().await?;
                Ok(None)
            }
            Err(e) => {
                // Outcome unknown (e.g. the connection dropped during COMMIT): resync before the next write.
                self.needs_resync.store(true, Ordering::SeqCst);
                Err(e.into())
            }
        }
    }

    async fn resync_if_needed(&self) -> Result<(), SilsilaError> {
        if self.needs_resync.load(Ordering::SeqCst) {
            self.catch_up().await?;
        }
        Ok(())
    }

    /// Applies `revisions_since(head)` until the store has nothing newer (§4.7).
    async fn catch_up(&self) -> Result<(), SilsilaError> {
        let result = async {
            loop {
                let head = self.head();
                let batches = self
                    .shared
                    .store
                    .revisions_since(self.id, head, CATCH_UP_PAGE)
                    .await?;
                if batches.is_empty() {
                    return Ok::<(), SilsilaError>(());
                }
                let mut a = self.write_lock();
                for b in &batches {
                    a.apply(b)?;
                }
            }
        }
        .await;
        self.needs_resync.store(result.is_err(), Ordering::SeqCst);
        result
    }
}
