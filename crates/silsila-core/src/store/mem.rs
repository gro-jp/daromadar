//! `MemGraphStore`: the in-memory reference store (spec 03 §8), with the same checks as PostgreSQL (CAS, unique
//! keys, SIL-7 references, current-only closes, once-only ticketed redaction, all-or-nothing) and, under
//! `cfg(any(test, feature = "testkit"))`, fault injection.

#[cfg(any(test, feature = "testkit"))]
use std::collections::VecDeque;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, MutexGuard, PoisonError};

use super::{
    AppendOutcome, CreateOutcome, GraphStore, NamespaceSnapshot, RevisionBatch,
    check_redacted_body, check_redacted_node,
};
use crate::error::StoreError;
use crate::hash::{IdMap, IdSet};
use crate::model::{
    EpochMs, FactObject, FactVersionBody, FactVersionId, NamespaceId, NamespaceName,
    NamespaceRecord, NodeId, NodeKey, NodeKind, NodeRecord, PredicateDef, PredicateName, Rev,
    RevisionInfo, RevisionKind,
};

/// A fault for the next `append_revision` or `redact` call (spec 03 §8).
#[cfg(any(test, feature = "testkit"))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Fault {
    /// Returns `Err(Backend)` without writing.
    FailBeforeCommit,
    /// Commits, then returns `Err(Backend)` (an unknown outcome for the caller).
    FailAfterCommit,
    /// Returns `RevisionConflict` without writing, as if another writer had appended.
    Conflict,
}

#[derive(Debug)]
struct MemNs {
    record: NamespaceRecord,
    revisions: Vec<RevisionInfo>,
    idem: HashMap<String, Rev>,
    predicates: BTreeMap<PredicateName, PredicateDef>,
    /// Keyed by engine-generated ids: hashed with `IdHasher`; outputs are sorted where order matters.
    nodes: IdMap<NodeId, NodeRecord>,
    node_keys: HashMap<(NodeKind, NodeKey), NodeId>,
    versions: IdMap<FactVersionId, (FactVersionBody, Option<Rev>)>,
}

#[derive(Debug, Default)]
struct MemInner {
    by_id: BTreeMap<NamespaceId, MemNs>,
    by_name: BTreeMap<NamespaceName, NamespaceId>,
}

/// In-memory `GraphStore`. Hosts use it in their own fast tests; it is not behind the `testkit` feature.
#[derive(Debug, Default)]
pub struct MemGraphStore {
    inner: Mutex<MemInner>,
    appends: AtomicU64,
    #[cfg(any(test, feature = "testkit"))]
    faults: Mutex<VecDeque<Fault>>,
}

fn integrity(msg: String) -> StoreError {
    StoreError::Integrity(msg)
}

impl MemGraphStore {
    /// An empty store.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Number of committed appends (both `append_revision` and `redact`).
    #[must_use]
    pub fn append_count(&self) -> u64 {
        self.appends.load(Ordering::SeqCst)
    }

    /// Arms `f` for the next `append_revision` or `redact` call. Faults queue up: each call consumes one.
    #[cfg(any(test, feature = "testkit"))]
    pub fn inject_once(&self, f: Fault) {
        self.faults
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push_back(f);
    }

    fn lock(&self) -> MutexGuard<'_, MemInner> {
        self.inner.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Runs one append path with the armed fault, if any.
    fn append_with_faults(
        &self,
        batch: &RevisionBatch,
        commit: impl FnOnce(&mut MemNs, &RevisionBatch) -> Result<AppendOutcome, StoreError>,
    ) -> Result<AppendOutcome, StoreError> {
        #[cfg(any(test, feature = "testkit"))]
        let fault = self
            .faults
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .pop_front();
        let mut g = self.lock();
        let ns = g
            .by_id
            .get_mut(&batch.namespace)
            .ok_or(StoreError::NamespaceNotFound(batch.namespace))?;
        #[cfg(any(test, feature = "testkit"))]
        match fault {
            Some(Fault::FailBeforeCommit) => {
                return Err(StoreError::Backend("injected failure before commit".into()));
            }
            Some(Fault::Conflict) => {
                return Err(StoreError::RevisionConflict {
                    expected: Rev(batch.info.rev.0.saturating_sub(1)),
                    actual: ns.head(),
                });
            }
            Some(Fault::FailAfterCommit) | None => {}
        }
        let out = commit(ns, batch)?;
        if out == AppendOutcome::Appended {
            self.appends.fetch_add(1, Ordering::SeqCst);
            #[cfg(any(test, feature = "testkit"))]
            if fault == Some(Fault::FailAfterCommit) {
                return Err(StoreError::Backend("injected failure after commit".into()));
            }
        }
        Ok(out)
    }
}

impl MemNs {
    fn head(&self) -> Rev {
        Rev(self.revisions.len() as u64)
    }

    fn head_at(&self) -> EpochMs {
        self.revisions
            .last()
            .map_or(self.record.created_at_ms, |r| r.committed_at_ms)
    }

    /// Dedupe and compare-and-set, shared by both append paths. `Some` ends the call.
    fn precheck(&self, info: &RevisionInfo) -> Option<Result<AppendOutcome, StoreError>> {
        if let Some(k) = &info.idempotency_key
            && let Some(rev) = self.idem.get(k)
        {
            return Some(Ok(AppendOutcome::Duplicate { rev: *rev }));
        }
        let head = self.head();
        if info.rev != head.next() || info.committed_at_ms < self.head_at() {
            return Some(Err(StoreError::RevisionConflict {
                expected: Rev(info.rev.0.saturating_sub(1)),
                actual: head,
            }));
        }
        None
    }

    fn push_revision(&mut self, info: &RevisionInfo) {
        if let Some(k) = &info.idempotency_key {
            self.idem.insert(k.clone(), info.rev);
        }
        self.revisions.push(info.clone());
    }

    fn append_write(&mut self, b: &RevisionBatch) -> Result<AppendOutcome, StoreError> {
        if b.is_redaction() || !b.redacted.is_empty() || !b.redacted_nodes.is_empty() {
            return Err(integrity(
                "append_revision carries redaction content".into(),
            ));
        }
        if let Some(done) = self.precheck(&b.info) {
            return done;
        }
        self.check_write(b)?;
        let rev = b.info.rev;
        self.push_revision(&b.info);
        for p in &b.predicates {
            self.predicates.insert(p.name.clone(), p.clone());
        }
        for n in &b.nodes {
            self.node_keys.insert((n.kind.clone(), n.key.clone()), n.id);
            self.nodes.insert(n.id, n.clone());
        }
        for id in &b.closes {
            if let Some((_, tx_to)) = self.versions.get_mut(id) {
                *tx_to = Some(rev);
            }
        }
        for v in &b.inserts {
            self.versions.insert(v.id, (v.clone(), None));
        }
        Ok(AppendOutcome::Appended)
    }

    /// Every check of `append_revision`, before anything is written.
    fn check_write(&self, b: &RevisionBatch) -> Result<(), StoreError> {
        let rev = b.info.rev;
        let mut preds = HashSet::new();
        for p in &b.predicates {
            if p.defined_rev != rev
                || self.predicates.contains_key(&p.name)
                || !preds.insert(&p.name)
            {
                return Err(integrity(format!("predicate {}", p.name)));
            }
        }
        let mut node_ids = IdSet::default();
        let mut keys = HashSet::new();
        for n in &b.nodes {
            let key = (n.kind.clone(), n.key.clone());
            if n.created_rev != rev
                || n.redacted_rev.is_some()
                || self.nodes.contains_key(&n.id)
                || self.node_keys.contains_key(&key)
                || !node_ids.insert(n.id)
                || !keys.insert(key)
            {
                return Err(integrity(format!("node {}", n.id)));
            }
        }
        let mut closes = IdSet::default();
        for id in &b.closes {
            let current = matches!(self.versions.get(id), Some((_, None)));
            if !current || !closes.insert(*id) {
                return Err(integrity(format!("close of {id} (not a current version)")));
            }
        }
        let batch_ids: IdSet<FactVersionId> = b.inserts.iter().map(|v| v.id).collect();
        if batch_ids.len() != b.inserts.len() {
            return Err(integrity("duplicate version id in batch".into()));
        }
        let node_exists = |id: &NodeId| self.nodes.contains_key(id) || node_ids.contains(id);
        for v in &b.inserts {
            let refs_ok = node_exists(&v.subject)
                && (self.predicates.contains_key(&v.predicate) || preds.contains(&v.predicate))
                && match &v.object {
                    FactObject::Node(n) => node_exists(n),
                    FactObject::Literal(_) => true,
                };
            let prior_ok = v
                .prior
                .is_none_or(|p| self.versions.contains_key(&p) || batch_ids.contains(&p));
            let mark_ok = v.redaction.as_ref().is_none_or(|m| {
                m.rev < rev
                    && !(m.object && matches!(v.object, FactObject::Node(_)))
                    && self.revisions.get(rev_index(m.rev)).is_some_and(|r| {
                        r.rev == m.rev && matches!(r.kind, RevisionKind::Redaction { .. })
                    })
            });
            if v.tx_from != rev
                || self.versions.contains_key(&v.id)
                || !refs_ok
                || !prior_ok
                || !mark_ok
                || !v.valid.is_valid()
                || v.evidence_count == 0
            {
                return Err(integrity(format!("insert of version {}", v.id)));
            }
        }
        Ok(())
    }

    fn append_redaction(&mut self, b: &RevisionBatch) -> Result<AppendOutcome, StoreError> {
        if !b.is_redaction()
            || !b.predicates.is_empty()
            || !b.nodes.is_empty()
            || !b.closes.is_empty()
            || !b.inserts.is_empty()
        {
            return Err(integrity("redact carries write content".into()));
        }
        if let Some(done) = self.precheck(&b.info) {
            return done;
        }
        let rev = b.info.rev;
        let mut seen = IdSet::default();
        for v in &b.redacted {
            let Some((old, _)) = self.versions.get(&v.id) else {
                return Err(integrity(format!("redaction of unknown version {}", v.id)));
            };
            if !seen.insert(v.id) {
                return Err(integrity(format!("version {} listed twice", v.id)));
            }
            check_redacted_body(old, v, rev)
                .map_err(|what| integrity(format!("redaction of version {}: {what}", v.id)))?;
        }
        let mut new_keys = HashSet::new();
        for n in &b.redacted_nodes {
            let Some(old) = self.nodes.get(&n.id) else {
                return Err(integrity(format!("redaction of unknown node {}", n.id)));
            };
            check_redacted_node(old, n, rev)
                .map_err(|what| integrity(format!("redaction of node {}: {what}", n.id)))?;
            let key = (n.kind.clone(), n.key.clone());
            let taken = self.node_keys.get(&key).is_some_and(|id| *id != n.id);
            if taken || !new_keys.insert(key) {
                return Err(integrity(format!(
                    "redacted key of node {} is not unique",
                    n.id
                )));
            }
        }
        self.push_revision(&b.info);
        for v in &b.redacted {
            if let Some((body, _)) = self.versions.get_mut(&v.id) {
                *body = v.clone();
            }
        }
        for n in &b.redacted_nodes {
            if let Some(old) = self.nodes.insert(n.id, n.clone()) {
                self.node_keys.remove(&(old.kind, old.key));
            }
            self.node_keys.insert((n.kind.clone(), n.key.clone()), n.id);
        }
        Ok(AppendOutcome::Appended)
    }

    fn revisions_since(&self, after: Rev, limit: u32) -> Vec<RevisionBatch> {
        let head = self.head();
        let end = Rev(after.0.saturating_add(u64::from(limit)).min(head.0));
        if after >= end {
            return Vec::new();
        }
        let in_range = |r: Rev| r > after && r <= end;
        let mut out: BTreeMap<Rev, RevisionBatch> = (after.0 + 1..=end.0)
            .filter_map(|r| self.revisions.get(rev_index(Rev(r))))
            .map(|info| (info.rev, RevisionBatch::empty(self.record.id, info.clone())))
            .collect();
        for p in self.predicates.values().filter(|p| in_range(p.defined_rev)) {
            if let Some(b) = out.get_mut(&p.defined_rev) {
                b.predicates.push(p.clone());
            }
        }
        for n in self.nodes.values() {
            if let Some(b) = out.get_mut(&n.created_rev) {
                b.nodes.push(n.clone());
            }
            if let Some(b) = n.redacted_rev.and_then(|k| out.get_mut(&k)) {
                b.redacted_nodes.push(n.clone());
            }
        }
        for (body, tx_to) in self.versions.values() {
            if let Some(b) = out.get_mut(&body.tx_from) {
                b.inserts.push(body.clone());
            }
            if let Some(b) = tx_to.and_then(|r| out.get_mut(&r)) {
                b.closes.push(body.id);
            }
            if let Some(m) = &body.redaction
                && m.rev > body.tx_from
                && let Some(b) = out.get_mut(&m.rev)
            {
                b.redacted.push(body.clone());
            }
        }
        // Canonical order (spec 03 §8): the maps above iterate in hash order.
        for b in out.values_mut() {
            b.nodes.sort_by_key(|n| n.id);
            b.redacted_nodes.sort_by_key(|n| n.id);
            b.closes.sort_unstable();
            b.inserts.sort_by_key(|v| v.id);
            b.redacted.sort_by_key(|v| v.id);
        }
        out.into_values().collect()
    }

    fn snapshot(&self) -> NamespaceSnapshot {
        NamespaceSnapshot {
            record: self.record.clone(),
            head: self.head(),
            revisions: self.revisions.clone(),
            predicates: self.predicates.values().cloned().collect(),
            nodes: self.nodes.values().cloned().collect(),
            versions: self.versions.values().cloned().collect(), // any order (spec 03 §8)
        }
    }
}

fn rev_index(r: Rev) -> usize {
    usize::try_from(r.0.saturating_sub(1)).unwrap_or(usize::MAX)
}

#[async_trait::async_trait]
impl GraphStore for MemGraphStore {
    async fn create_namespace(&self, ns: &NamespaceRecord) -> Result<CreateOutcome, StoreError> {
        let mut g = self.lock();
        if let Some(id) = g.by_name.get(&ns.name)
            && let Some(existing) = g.by_id.get(id)
        {
            return Ok(CreateOutcome::Existing(existing.record.clone()));
        }
        if g.by_id.contains_key(&ns.id) {
            return Err(integrity(format!("namespace id {} exists", ns.id)));
        }
        g.by_name.insert(ns.name.clone(), ns.id);
        g.by_id.insert(
            ns.id,
            MemNs {
                record: ns.clone(),
                revisions: Vec::new(),
                idem: HashMap::new(),
                predicates: BTreeMap::new(),
                nodes: IdMap::default(),
                node_keys: HashMap::new(),
                versions: IdMap::default(),
            },
        );
        Ok(CreateOutcome::Created)
    }

    async fn namespace_by_name(
        &self,
        name: &NamespaceName,
    ) -> Result<Option<NamespaceRecord>, StoreError> {
        let g = self.lock();
        Ok(g.by_name
            .get(name)
            .and_then(|id| g.by_id.get(id))
            .map(|ns| ns.record.clone()))
    }

    async fn list_namespaces(&self) -> Result<Vec<NamespaceRecord>, StoreError> {
        let g = self.lock();
        Ok(g.by_name
            .values()
            .filter_map(|id| g.by_id.get(id))
            .map(|ns| ns.record.clone())
            .collect())
    }

    async fn head(&self, ns: NamespaceId) -> Result<Rev, StoreError> {
        self.lock()
            .by_id
            .get(&ns)
            .map(MemNs::head)
            .ok_or(StoreError::NamespaceNotFound(ns))
    }

    async fn append_revision(&self, batch: &RevisionBatch) -> Result<AppendOutcome, StoreError> {
        self.append_with_faults(batch, MemNs::append_write)
    }

    async fn redact(&self, batch: &RevisionBatch) -> Result<AppendOutcome, StoreError> {
        self.append_with_faults(batch, MemNs::append_redaction)
    }

    async fn load_namespace(&self, ns: NamespaceId) -> Result<NamespaceSnapshot, StoreError> {
        self.lock()
            .by_id
            .get(&ns)
            .map(MemNs::snapshot)
            .ok_or(StoreError::NamespaceNotFound(ns))
    }

    async fn revisions_since(
        &self,
        ns: NamespaceId,
        after: Rev,
        limit: u32,
    ) -> Result<Vec<RevisionBatch>, StoreError> {
        self.lock()
            .by_id
            .get(&ns)
            .map(|n| n.revisions_since(after, limit))
            .ok_or(StoreError::NamespaceNotFound(ns))
    }
}
