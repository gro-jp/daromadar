//! `HnswStore<L: PointLog>` (spec 02 §11, §14, §16): the `VectorStore` over an in-memory index per collection,
//! made durable by a `PointLog`.
//!
//! Concurrency (§14.4): a `std::sync::RwLock` per collection for the index plus a `tokio::sync::Mutex` write gate.
//! Queries hold the read lock for their whole (CPU-bound) duration; a writer appends to the log first, then applies
//! op by op under the write lock. A handle sees writes of other handles on the same log only on its next write or
//! `refresh` (catch-up), made safe by collection incarnations, the persisted replay floor and unconditional delete
//! logging.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, RwLock, RwLockReadGuard, RwLockWriteGuard};

use nuqta_core::{
    Clock, CollectionName, CollectionRecord, CollectionSpec, EnsureOutcome, Filter, Lsn,
    NuqtaError, Point, PointId, PointLog, PointOp, PointRecord, Query, ReadOptions, ScoredPoint,
    ScrollPage, SnapshotMeta, VectorStore, validate,
};
use sha2::{Digest, Sha256};

use crate::config::HnswStoreConfig;
use crate::index::{CollectionIndex, PlanTrace};
use crate::snapshot;

/// Page size of every `read_since` loop.
const PAGE: u32 = 1000;

/// Where `open` got a collection from (§16).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OpenSource {
    /// A snapshot at this lsn, then replay.
    Snapshot {
        /// The snapshot's lsn.
        lsn: Lsn,
    },
    /// A full rebuild from the log.
    Rebuilt,
    /// No snapshot and no ops.
    Empty,
}

/// How one collection was opened.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CollectionOpen {
    /// The collection.
    pub name: CollectionName,
    /// Snapshot, rebuild or empty.
    pub source: OpenSource,
    /// Snapshots tried and rejected, newest first, with the reason.
    pub rejected_snapshots: Vec<(Lsn, &'static str)>,
    /// Ops applied after the snapshot (or from the start).
    pub replayed_ops: u64,
    /// Time taken, by the injected clock.
    pub elapsed_ms: i64,
}

/// What `open` did, per collection.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct OpenReport {
    /// One entry per collection, by name.
    pub collections: Vec<CollectionOpen>,
}

/// A collection's maintenance state (§14.3).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MaintenanceStatus {
    /// Live points.
    pub live: u64,
    /// Tombstoned slots.
    pub tombstones: u64,
    /// The last applied lsn.
    pub applied_lsn: Lsn,
    /// Ops applied since the last snapshot.
    pub ops_since_snapshot: u64,
    /// `tombstones ≥ min_tombstones` and `tombstones / slots ≥ tombstone_ratio`.
    pub needs_compaction: bool,
    /// Snapshots enabled and `ops_since_snapshot ≥ every_ops`.
    pub needs_snapshot: bool,
}

/// The outcome of a compaction.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CompactionReport {
    /// Slots before (live and tombstoned).
    pub slots_before: u64,
    /// Slots after (live only, plus ops applied during catch-up).
    pub slots_after: u64,
    /// Ops applied to the built index during catch-up.
    pub replayed_ops: u64,
    /// The snapshot written afterwards, when snapshots are enabled.
    pub snapshot: Option<SnapshotMeta>,
}

/// Clears a collection's "compaction outstanding" flag when the job or its result is dropped.
#[derive(Debug)]
struct CompactGuard(Arc<AtomicBool>);

impl Drop for CompactGuard {
    fn drop(&mut self) {
        self.0.store(false, Ordering::SeqCst);
    }
}

/// Phase 1 of a compaction: the live set cloned at `applied_lsn` X (§14.3).
#[derive(Debug)]
pub struct CompactionJob {
    name: CollectionName,
    index: CollectionIndex,
    guard: CompactGuard,
}

/// Phase 2's result, ready for [`HnswStore::finish_compaction`].
#[derive(Debug)]
pub struct BuiltIndex {
    name: CollectionName,
    index: CollectionIndex,
    guard: CompactGuard,
}

impl CompactionJob {
    /// Builds the replacement index: inserts the live points in ascending lsn order. Synchronous and lock-free, so
    /// the caller can run it on a blocking thread.
    #[must_use]
    pub fn build(self) -> BuiltIndex {
        let mut index = self.index;
        index.build_graph();
        BuiltIndex {
            name: self.name,
            index,
            guard: self.guard,
        }
    }

    /// The collection being compacted.
    #[must_use]
    pub fn collection(&self) -> &CollectionName {
        &self.name
    }
}

#[derive(Debug)]
struct CollectionHandle {
    write_gate: tokio::sync::Mutex<()>,
    index: RwLock<CollectionIndex>,
    compacting: Arc<AtomicBool>,
}

impl CollectionHandle {
    fn new(ix: CollectionIndex) -> Self {
        Self {
            write_gate: tokio::sync::Mutex::new(()),
            index: RwLock::new(ix),
            compacting: Arc::new(AtomicBool::new(false)),
        }
    }

    fn read(&self) -> Result<RwLockReadGuard<'_, CollectionIndex>, NuqtaError> {
        self.index.read().map_err(|_| NuqtaError::Poisoned)
    }

    fn write(&self) -> Result<RwLockWriteGuard<'_, CollectionIndex>, NuqtaError> {
        self.index.write().map_err(|_| NuqtaError::Poisoned)
    }
}

type Handles = BTreeMap<CollectionName, Arc<CollectionHandle>>;

/// nuqta's HNSW `VectorStore` over a `PointLog`.
pub struct HnswStore<L: PointLog> {
    log: L,
    clock: Arc<dyn Clock>,
    config: HnswStoreConfig,
    collections: RwLock<Handles>,
}

impl<L: PointLog + std::fmt::Debug> std::fmt::Debug for HnswStore<L> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let names: Vec<CollectionName> = self
            .collections
            .read()
            .map(|m| m.keys().cloned().collect())
            .unwrap_or_default();
        f.debug_struct("HnswStore")
            .field("log", &self.log)
            .field("config", &self.config)
            .field("collections", &names)
            .finish()
    }
}

fn not_found(c: &CollectionName) -> NuqtaError {
    NuqtaError::CollectionNotFound(c.to_string())
}

impl<L: PointLog> HnswStore<L> {
    /// Opens the store: for every collection of the log, the newest valid snapshot at or above the replay floor,
    /// then replay; else a rebuild from the log (§16). A bad snapshot never fails `open`; it is reported.
    ///
    /// # Errors
    ///
    /// Log errors.
    pub async fn open(
        log: L,
        clock: Arc<dyn Clock>,
        config: HnswStoreConfig,
    ) -> Result<(Self, OpenReport), NuqtaError> {
        let store = Self {
            log,
            clock,
            config,
            collections: RwLock::new(BTreeMap::new()),
        };
        let mut report = OpenReport::default();
        for rec in store.log.list_collections().await? {
            let (ix, rep) = store.load(rec, None).await?;
            store
                .handles_mut()?
                .insert(rep.name.clone(), Arc::new(CollectionHandle::new(ix)));
            report.collections.push(rep);
        }
        Ok((store, report))
    }

    /// The store's configuration.
    #[must_use]
    pub fn config(&self) -> &HnswStoreConfig {
        &self.config
    }

    /// The underlying log.
    #[must_use]
    pub fn log(&self) -> &L {
        &self.log
    }

    fn handles(&self) -> Result<RwLockReadGuard<'_, Handles>, NuqtaError> {
        self.collections.read().map_err(|_| NuqtaError::Poisoned)
    }

    fn handles_mut(&self) -> Result<RwLockWriteGuard<'_, Handles>, NuqtaError> {
        self.collections.write().map_err(|_| NuqtaError::Poisoned)
    }

    fn handle(&self, c: &CollectionName) -> Result<Arc<CollectionHandle>, NuqtaError> {
        self.handles()?.get(c).cloned().ok_or_else(|| not_found(c))
    }

    /// Removes `h` from the map if it is still the handle of `c`.
    fn forget(&self, c: &CollectionName, h: &Arc<CollectionHandle>) {
        if let Ok(mut m) = self.handles_mut()
            && m.get(c).is_some_and(|x| Arc::ptr_eq(x, h))
        {
            m.remove(c);
        }
    }

    // ---- open / reload (§16, §14.4) ----

    async fn load(
        &self,
        rec: CollectionRecord,
        target: Option<Lsn>,
    ) -> Result<(CollectionIndex, CollectionOpen), NuqtaError> {
        let start = self.clock.now_ms();
        let name = rec.spec.name.clone();
        let mut rec = rec;
        let mut retried = false;
        loop {
            match self.load_once(&rec, target).await {
                Ok((ix, source, rejected_snapshots, replayed_ops)) => {
                    let open = CollectionOpen {
                        name,
                        source,
                        rejected_snapshots,
                        replayed_ops,
                        elapsed_ms: self.clock.now_ms().saturating_sub(start),
                    };
                    return Ok((ix, open));
                }
                // A concurrent prune: retry once from a re-read record.
                Err(NuqtaError::ReplayGap { .. }) if !retried => {
                    retried = true;
                    rec = self
                        .log
                        .get_collection(&name)
                        .await?
                        .ok_or_else(|| not_found(&name))?;
                }
                Err(e) => return Err(e),
            }
        }
    }

    async fn load_once(
        &self,
        rec: &CollectionRecord,
        target: Option<Lsn>,
    ) -> Result<(CollectionIndex, OpenSource, Vec<(Lsn, &'static str)>, u64), NuqtaError> {
        let c = &rec.spec.name;
        let head = self.log.head_lsn(c).await?;
        let mut rejected = Vec::new();
        let mut base = None;
        for m in self.log.list_snapshots(c).await? {
            if m.lsn < rec.replay_floor {
                rejected.push((m.lsn, "below replay floor"));
                continue;
            }
            if target.is_some_and(|t| m.lsn > t) {
                rejected.push((m.lsn, "above catch-up target"));
                continue;
            }
            match self.log.read_snapshot(c, m.lsn).await? {
                None => rejected.push((m.lsn, "missing")),
                Some(blob) => match snapshot::decode(&blob, &rec.spec, head, rec.incarnation) {
                    Ok(ix) => {
                        base = Some(ix);
                        break;
                    }
                    Err(reason) => rejected.push((m.lsn, reason)),
                },
            }
        }
        let (mut ix, snap) = match base {
            Some(ix) => {
                let l = ix.applied_lsn;
                (ix, Some(l))
            }
            None => (
                CollectionIndex::new(rec.spec.clone(), rec.incarnation),
                None,
            ),
        };
        let mut replayed = 0u64;
        let mut cursor = ix.applied_lsn;
        loop {
            let ops = self
                .log
                .read_since(c, rec.incarnation, cursor, PAGE)
                .await?;
            let Some(last) = ops.last() else { break };
            cursor = last.lsn;
            for op in &ops {
                if target.is_some_and(|t| op.lsn > t) {
                    continue;
                }
                ix.apply(op.lsn, &op.op)?;
                replayed += 1;
            }
        }
        let end = target.unwrap_or(head);
        if ix.applied_lsn < end {
            ix.applied_lsn = end;
        }
        let source = match snap {
            Some(lsn) => OpenSource::Snapshot { lsn },
            None if replayed > 0 => OpenSource::Rebuilt,
            None => OpenSource::Empty,
        };
        Ok((ix, source, rejected, replayed))
    }

    /// Rebuilds `h`'s index from the log (re-reading the record); removes the handle and returns
    /// `CollectionNotFound` if the collection is gone. Call with the write gate held.
    async fn reload(
        &self,
        c: &CollectionName,
        h: &Arc<CollectionHandle>,
        target: Option<Lsn>,
    ) -> Result<(), NuqtaError> {
        let Some(rec) = self.log.get_collection(c).await? else {
            self.forget(c, h);
            return Err(not_found(c));
        };
        let (mut ix, _) = self.load(rec, target).await?;
        let mut cur = h.write()?;
        ix.slot_limit = cur.slot_limit;
        *cur = ix;
        Ok(())
    }

    /// Applies the log's ops up to `target` (§14.4). `ReplayGap` → reload up to `target`; `IncarnationChanged` →
    /// full reload. Call with the write gate held. Returns the number of ops applied.
    async fn catch_up(
        &self,
        c: &CollectionName,
        h: &Arc<CollectionHandle>,
        target: Lsn,
    ) -> Result<u64, NuqtaError> {
        let (inc, mut cursor) = {
            let ix = h.read()?;
            (ix.incarnation, ix.applied_lsn)
        };
        let mut n = 0u64;
        while cursor < target {
            let ops = match self.log.read_since(c, inc, cursor, PAGE).await {
                Ok(ops) => ops,
                Err(NuqtaError::ReplayGap { .. }) => {
                    self.reload(c, h, Some(target)).await?;
                    return Ok(n);
                }
                Err(NuqtaError::IncarnationChanged(_)) => {
                    self.reload(c, h, None).await?;
                    return Ok(n);
                }
                Err(e) => return Err(e),
            };
            let Some(last) = ops.last() else { break };
            cursor = last.lsn;
            let mut ix = h.write()?;
            for op in ops.iter().filter(|o| o.lsn <= target) {
                ix.apply(op.lsn, &op.op)?;
                n += 1;
            }
        }
        let mut ix = h.write()?;
        if ix.applied_lsn < target {
            ix.applied_lsn = target;
        }
        Ok(n)
    }

    // ---- write path (§14.1) ----

    /// Appends `ops` (validated against `spec0`) and applies them. Returns how many deletes hit a live point.
    async fn write(
        &self,
        c: &CollectionName,
        h: &Arc<CollectionHandle>,
        spec0: &CollectionSpec,
        ops: &[PointOp],
        new_slots: usize,
    ) -> Result<u64, NuqtaError> {
        let _gate = h.write_gate.lock().await;
        let mismatch = || NuqtaError::SpecMismatch(c.to_string());
        for attempt in 0..2 {
            {
                let ix = h.read()?;
                if ix.spec != *spec0 {
                    return Err(mismatch());
                }
                ix.check_capacity(new_slots)?;
            }
            let head = match self.log.head_lsn(c).await {
                Ok(head) => head,
                Err(NuqtaError::CollectionNotFound(_)) => {
                    self.forget(c, h);
                    return Err(not_found(c));
                }
                Err(e) => return Err(e),
            };
            let applied = h.read()?.applied_lsn;
            if head > applied {
                self.catch_up(c, h, head).await?;
            }
            let (inc, applied) = {
                let ix = h.read()?;
                if ix.spec != *spec0 {
                    return Err(mismatch());
                }
                ix.check_capacity(new_slots)?;
                (ix.incarnation, ix.applied_lsn)
            };
            match self.log.append(c, inc, ops).await {
                Ok(r) => {
                    if r.first.0 != applied.0 + 1 {
                        self.catch_up(c, h, Lsn(r.first.0 - 1)).await?;
                    }
                    if h.read()?.incarnation != r.incarnation {
                        // The write landed in a dropped incarnation: retry once against the reloaded index.
                        continue;
                    }
                    let mut deleted = 0u64;
                    for (i, op) in ops.iter().enumerate() {
                        let lsn = Lsn(r.first.0 + u64::try_from(i).unwrap_or(u64::MAX));
                        if h.write()?.apply(lsn, op)? {
                            deleted += 1;
                        }
                    }
                    return Ok(deleted);
                }
                Err(NuqtaError::IncarnationChanged(_)) if attempt == 0 => {
                    self.reload(c, h, None).await?;
                }
                Err(e) => return Err(e),
            }
        }
        Err(NuqtaError::IncarnationChanged(c.to_string()))
    }

    // ---- maintenance (§14.3) ----

    /// The collection's maintenance state.
    ///
    /// # Errors
    ///
    /// `CollectionNotFound`, `Poisoned`.
    pub fn maintenance_status(&self, c: &CollectionName) -> Result<MaintenanceStatus, NuqtaError> {
        let h = self.handle(c)?;
        let ix = h.read()?;
        let slots = u64::from(ix.n_slots());
        let cc = self.config.compaction;
        #[allow(clippy::cast_precision_loss)] // counts far below 2^53
        let ratio = if slots == 0 {
            0.0
        } else {
            ix.tombstones as f64 / slots as f64
        };
        Ok(MaintenanceStatus {
            live: ix.live_count(),
            tombstones: ix.tombstones,
            applied_lsn: ix.applied_lsn,
            ops_since_snapshot: ix.ops_since_snapshot,
            needs_compaction: ix.tombstones >= cc.min_tombstones && ratio >= cc.tombstone_ratio,
            needs_snapshot: self.config.snapshot.enabled
                && ix.ops_since_snapshot >= self.config.snapshot.every_ops,
        })
    }

    /// Phase 1: clones the live set at the current `applied_lsn` under the read lock. At most one compaction per
    /// collection is outstanding.
    ///
    /// # Errors
    ///
    /// `InvalidQuery("compaction in progress")`, `CollectionNotFound`, `Poisoned`.
    pub fn prepare_compaction(&self, c: &CollectionName) -> Result<CompactionJob, NuqtaError> {
        let h = self.handle(c)?;
        if h.compacting.swap(true, Ordering::SeqCst) {
            return Err(NuqtaError::InvalidQuery("compaction in progress"));
        }
        let guard = CompactGuard(Arc::clone(&h.compacting));
        let index = h.read()?.live_copy();
        Ok(CompactionJob {
            name: c.clone(),
            index,
            guard,
        })
    }

    /// Phase 3: under the write gate, catches the built index up from X, swaps it in, then snapshots (or, with
    /// snapshots off, prunes tombstones up to `applied_lsn`). `ReplayGap` or `IncarnationChanged` discard the job
    /// and reload the handle.
    ///
    /// # Errors
    ///
    /// Log errors, `CollectionNotFound`, `Poisoned`, and the discarding errors above.
    pub async fn finish_compaction(
        &self,
        built: BuiltIndex,
    ) -> Result<CompactionReport, NuqtaError> {
        let BuiltIndex {
            name,
            mut index,
            guard,
        } = built;
        let c = &name;
        let h = self.handle(c)?;
        let _gate = h.write_gate.lock().await;
        let inc = index.incarnation;
        let head = self.log.head_lsn(c).await?;
        let mut cursor = index.applied_lsn;
        let mut replayed = 0u64;
        loop {
            let ops = match self.log.read_since(c, inc, cursor, PAGE).await {
                Ok(ops) => ops,
                Err(e @ (NuqtaError::ReplayGap { .. } | NuqtaError::IncarnationChanged(_))) => {
                    self.reload(c, &h, None).await?;
                    return Err(e);
                }
                Err(e) => return Err(e),
            };
            let Some(last) = ops.last() else { break };
            cursor = last.lsn;
            for op in &ops {
                index.apply(op.lsn, &op.op)?;
                replayed += 1;
            }
        }
        if index.applied_lsn < head {
            index.applied_lsn = head;
        }
        let slots_before;
        {
            let mut cur = h.write()?;
            if cur.incarnation != inc {
                return Err(NuqtaError::IncarnationChanged(c.to_string()));
            }
            slots_before = u64::from(cur.n_slots());
            index.slot_limit = cur.slot_limit;
            index.ops_since_snapshot = cur.ops_since_snapshot;
            *cur = index;
        }
        drop(guard);
        let slots_after = u64::from(h.read()?.n_slots());
        let snapshot = if self.config.snapshot.enabled {
            Some(self.snapshot_of(c, &h).await?)
        } else {
            let applied = h.read()?.applied_lsn;
            self.log.prune_tombstones(c, applied).await?;
            None
        };
        Ok(CompactionReport {
            slots_before,
            slots_after,
            replayed_ops: replayed,
            snapshot,
        })
    }

    /// Writes a snapshot of the collection at its `applied_lsn`, then keeps the newest `snapshot.keep` snapshots
    /// and prunes tombstones up to the oldest kept one (§10.3).
    ///
    /// # Errors
    ///
    /// Log errors, `CollectionNotFound`, `Poisoned`.
    pub async fn snapshot(&self, c: &CollectionName) -> Result<SnapshotMeta, NuqtaError> {
        let h = self.handle(c)?;
        self.snapshot_of(c, &h).await
    }

    async fn snapshot_of(
        &self,
        c: &CollectionName,
        h: &Arc<CollectionHandle>,
    ) -> Result<SnapshotMeta, NuqtaError> {
        let (blob, lsn, ops_at) = {
            let ix = h.read()?;
            (snapshot::encode(&ix), ix.applied_lsn, ix.ops_since_snapshot)
        };
        let meta = SnapshotMeta {
            lsn,
            len: u64::try_from(blob.len()).unwrap_or(u64::MAX),
            sha256: Sha256::digest(&blob).into(),
            created_at_ms: self.clock.now_ms(),
        };
        self.log.put_snapshot(c, &meta, &blob).await?;
        {
            let mut ix = h.write()?;
            ix.ops_since_snapshot = ix.ops_since_snapshot.saturating_sub(ops_at);
        }
        let snaps = self.log.list_snapshots(c).await?;
        let keep = self.config.snapshot.keep.max(1);
        if let Some(oldest) = snaps.get(keep.min(snaps.len()).saturating_sub(1)) {
            let oldest = oldest.lsn;
            self.log.delete_snapshots_before(c, oldest).await?;
            self.log.prune_tombstones(c, oldest).await?;
        }
        Ok(meta)
    }

    /// Catches the collection up to the log head (foreign writes). Returns the number of ops applied.
    ///
    /// # Errors
    ///
    /// Log errors, `CollectionNotFound` (the handle is removed), `Poisoned`.
    pub async fn refresh(&self, c: &CollectionName) -> Result<u64, NuqtaError> {
        let h = self.handle(c)?;
        let _gate = h.write_gate.lock().await;
        let head = match self.log.head_lsn(c).await {
            Ok(head) => head,
            Err(NuqtaError::CollectionNotFound(_)) => {
                self.forget(c, &h);
                return Err(not_found(c));
            }
            Err(e) => return Err(e),
        };
        let inc = h.read()?.incarnation;
        let rec_inc = self.log.get_collection(c).await?.map(|r| r.incarnation);
        if rec_inc != Some(inc) {
            self.reload(c, &h, None).await?;
            return Ok(0);
        }
        self.catch_up(c, &h, head).await
    }

    /// `query` with the planner's trace (diagnostics for tests and benchmarks).
    ///
    /// # Errors
    ///
    /// As [`VectorStore::query`].
    pub async fn query_with_trace(
        &self,
        c: &CollectionName,
        q: Query,
    ) -> Result<(Vec<ScoredPoint>, PlanTrace), NuqtaError> {
        let h = self.handle(c)?;
        let ix = h.read()?;
        let q = validate::query(&ix.spec, q)?;
        Ok(ix.query(&q, &self.config))
    }

    #[cfg(test)]
    pub(crate) fn set_slot_limit(&self, c: &CollectionName, limit: u32) {
        if let Ok(h) = self.handle(c)
            && let Ok(mut ix) = h.write()
        {
            ix.slot_limit = limit;
        }
    }

    #[cfg(test)]
    pub(crate) fn poison(&self, c: &CollectionName) {
        if let Ok(h) = self.handle(c) {
            let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                let _g = h.index.write();
                panic!("poisoning the index lock on purpose");
            }));
        }
    }
}

#[async_trait::async_trait]
impl<L: PointLog> VectorStore for HnswStore<L> {
    async fn ensure_collection(&self, spec: CollectionSpec) -> Result<EnsureOutcome, NuqtaError> {
        let spec = validate::spec(spec)?;
        let outcome = self
            .log
            .create_collection(&spec, self.clock.now_ms())
            .await?;
        let rec = self
            .log
            .get_collection(&spec.name)
            .await?
            .ok_or_else(|| not_found(&spec.name))?;
        if rec.spec != spec {
            return Err(NuqtaError::SpecMismatch(spec.name.to_string()));
        }
        let existing = self.handles()?.get(&spec.name).cloned();
        match existing {
            Some(h) => {
                if h.read()?.incarnation != rec.incarnation {
                    let _gate = h.write_gate.lock().await;
                    self.reload(&spec.name, &h, None).await?;
                }
            }
            None => {
                let ix = if outcome == EnsureOutcome::Created {
                    CollectionIndex::new(spec.clone(), rec.incarnation)
                } else {
                    self.load(rec, None).await?.0
                };
                self.handles_mut()?
                    .entry(spec.name.clone())
                    .or_insert_with(|| Arc::new(CollectionHandle::new(ix)));
            }
        }
        Ok(outcome)
    }

    async fn drop_collection(&self, name: &CollectionName) -> Result<bool, NuqtaError> {
        let existed = self.log.drop_collection(name).await?;
        self.handles_mut()?.remove(name);
        Ok(existed)
    }

    async fn collection(
        &self,
        name: &CollectionName,
    ) -> Result<Option<CollectionSpec>, NuqtaError> {
        let Some(h) = self.handles()?.get(name).cloned() else {
            return Ok(None);
        };
        Ok(Some(h.read()?.spec.clone()))
    }

    async fn list_collections(&self) -> Result<Vec<CollectionSpec>, NuqtaError> {
        let hs: Vec<Arc<CollectionHandle>> = self.handles()?.values().cloned().collect();
        hs.iter().map(|h| Ok(h.read()?.spec.clone())).collect()
    }

    async fn upsert(&self, c: &CollectionName, points: Vec<Point>) -> Result<(), NuqtaError> {
        let h = self.handle(c)?;
        let spec0 = h.read()?.spec.clone();
        let points = validate::points(&spec0, points, self.config.max_batch)?;
        if points.is_empty() {
            return Ok(());
        }
        let n = points.len();
        let ops: Vec<PointOp> = points.into_iter().map(PointOp::Upsert).collect();
        self.write(c, &h, &spec0, &ops, n).await.map(|_| ())
    }

    async fn delete(&self, c: &CollectionName, ids: &[PointId]) -> Result<u64, NuqtaError> {
        let h = self.handle(c)?;
        if !validate::ids(ids, self.config.max_batch)? {
            return Ok(0);
        }
        let spec0 = h.read()?.spec.clone();
        let distinct: BTreeSet<PointId> = ids.iter().copied().collect();
        let ops: Vec<PointOp> = distinct.into_iter().map(PointOp::Delete).collect();
        self.write(c, &h, &spec0, &ops, 0).await
    }

    async fn get(
        &self,
        c: &CollectionName,
        ids: &[PointId],
        read: ReadOptions,
    ) -> Result<Vec<Option<PointRecord>>, NuqtaError> {
        let h = self.handle(c)?;
        validate::ids(ids, self.config.max_batch)?;
        Ok(h.read()?.get(ids, read))
    }

    async fn query(&self, c: &CollectionName, q: Query) -> Result<Vec<ScoredPoint>, NuqtaError> {
        self.query_with_trace(c, q).await.map(|(r, _)| r)
    }

    async fn count(&self, c: &CollectionName, filter: Option<&Filter>) -> Result<u64, NuqtaError> {
        let h = self.handle(c)?;
        if let Some(f) = filter {
            nuqta_core::filter::validate_filter(f)?;
        }
        Ok(h.read()?.count(filter))
    }

    async fn scroll(
        &self,
        c: &CollectionName,
        filter: Option<&Filter>,
        after: Option<PointId>,
        limit: u32,
        read: ReadOptions,
    ) -> Result<ScrollPage, NuqtaError> {
        let h = self.handle(c)?;
        validate::scroll_limit(limit)?;
        if let Some(f) = filter {
            nuqta_core::filter::validate_filter(f)?;
        }
        Ok(h.read()?.scroll(filter, after, limit, read))
    }
}

#[cfg(test)]
mod tests;
