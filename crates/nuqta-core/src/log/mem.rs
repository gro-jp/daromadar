//! `MemPointLog` (spec 02 §10.4): the in-memory `PointLog`. Clones share one log, so tests can open two stores on
//! it. Every method runs under one lock acquisition, so the incarnation and floor rules of §10.1 hold atomically.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use sha2::{Digest, Sha256};

use super::{
    AppendReceipt, CollectionRecord, LoggedOp, MAX_READ_LIMIT, PointLog, PointOp, SnapshotMeta,
};
use crate::error::NuqtaError;
use crate::types::{CollectionName, CollectionSpec, EnsureOutcome, Lsn, PointId};

/// The `PointLog` methods, for [`MemPointLog::fail_next`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum LogOpKind {
    /// `create_collection`.
    CreateCollection,
    /// `get_collection`.
    GetCollection,
    /// `list_collections`.
    ListCollections,
    /// `drop_collection`.
    DropCollection,
    /// `append`.
    Append,
    /// `read_since`.
    ReadSince,
    /// `head_lsn`.
    HeadLsn,
    /// `put_snapshot`.
    PutSnapshot,
    /// `list_snapshots`.
    ListSnapshots,
    /// `read_snapshot`.
    ReadSnapshot,
    /// `delete_snapshots_before`.
    DeleteSnapshotsBefore,
    /// `prune_tombstones`.
    PruneTombstones,
}

#[derive(Debug)]
struct MemColl {
    record: CollectionRecord,
    latest: BTreeMap<PointId, (Lsn, PointOp)>,
    by_lsn: BTreeMap<Lsn, PointId>,
    snapshots: BTreeMap<Lsn, (SnapshotMeta, Vec<u8>)>,
}

#[derive(Debug)]
struct MemState {
    colls: BTreeMap<CollectionName, MemColl>,
    /// Log-wide; starts at 1.
    next_incarnation: u64,
    /// One-shot injected faults (`fail_next`).
    faults: Vec<LogOpKind>,
}

impl Default for MemState {
    fn default() -> Self {
        Self {
            colls: BTreeMap::new(),
            next_incarnation: 1,
            faults: Vec::new(),
        }
    }
}

impl MemState {
    fn fault(&mut self, kind: LogOpKind) -> Result<(), NuqtaError> {
        if let Some(i) = self.faults.iter().position(|k| *k == kind) {
            self.faults.remove(i);
            return Err(NuqtaError::Storage("injected fault".into()));
        }
        Ok(())
    }

    fn coll(&self, c: &CollectionName) -> Result<&MemColl, NuqtaError> {
        self.colls
            .get(c)
            .ok_or_else(|| NuqtaError::CollectionNotFound(c.to_string()))
    }

    fn coll_mut(&mut self, c: &CollectionName) -> Result<&mut MemColl, NuqtaError> {
        self.colls
            .get_mut(c)
            .ok_or_else(|| NuqtaError::CollectionNotFound(c.to_string()))
    }
}

/// The in-memory `PointLog`. Not durable; clones share one log.
#[derive(Debug, Clone, Default)]
pub struct MemPointLog {
    state: Arc<Mutex<MemState>>,
}

impl MemPointLog {
    /// An empty log.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    fn lock(&self) -> MutexGuard<'_, MemState> {
        // Every method leaves the state consistent before it can panic, so a poisoned lock is still usable.
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Makes the next call of `kind` fail with `Storage("injected fault")` and no effect (tests only).
    #[cfg(any(test, feature = "testkit"))]
    pub fn fail_next(&self, kind: LogOpKind) {
        self.lock().faults.push(kind);
    }
}

#[async_trait::async_trait]
impl PointLog for MemPointLog {
    async fn create_collection(
        &self,
        spec: &CollectionSpec,
        created_at_ms: i64,
    ) -> Result<EnsureOutcome, NuqtaError> {
        let mut st = self.lock();
        st.fault(LogOpKind::CreateCollection)?;
        let spec = crate::validate::spec(spec.clone())?;
        if let Some(c) = st.colls.get(&spec.name) {
            return if c.record.spec == spec {
                Ok(EnsureOutcome::Existed)
            } else {
                Err(NuqtaError::SpecMismatch(spec.name.to_string()))
            };
        }
        let incarnation = st.next_incarnation;
        st.next_incarnation += 1;
        let record = CollectionRecord {
            spec: spec.clone(),
            incarnation,
            head_lsn: Lsn(0),
            replay_floor: Lsn(0),
            created_at_ms,
        };
        st.colls.insert(
            spec.name,
            MemColl {
                record,
                latest: BTreeMap::new(),
                by_lsn: BTreeMap::new(),
                snapshots: BTreeMap::new(),
            },
        );
        Ok(EnsureOutcome::Created)
    }

    async fn get_collection(
        &self,
        name: &CollectionName,
    ) -> Result<Option<CollectionRecord>, NuqtaError> {
        let mut st = self.lock();
        st.fault(LogOpKind::GetCollection)?;
        Ok(st.colls.get(name).map(|c| c.record.clone()))
    }

    async fn list_collections(&self) -> Result<Vec<CollectionRecord>, NuqtaError> {
        let mut st = self.lock();
        st.fault(LogOpKind::ListCollections)?;
        Ok(st.colls.values().map(|c| c.record.clone()).collect())
    }

    async fn drop_collection(&self, name: &CollectionName) -> Result<bool, NuqtaError> {
        let mut st = self.lock();
        st.fault(LogOpKind::DropCollection)?;
        Ok(st.colls.remove(name).is_some())
    }

    async fn append(
        &self,
        c: &CollectionName,
        incarnation: u64,
        ops: &[PointOp],
    ) -> Result<AppendReceipt, NuqtaError> {
        let mut st = self.lock();
        st.fault(LogOpKind::Append)?;
        let coll = st.coll_mut(c)?;
        if coll.record.incarnation != incarnation {
            return Err(NuqtaError::IncarnationChanged(c.to_string()));
        }
        if ops.is_empty() {
            return Err(NuqtaError::InvalidQuery("empty append"));
        }
        let mut seen = std::collections::BTreeSet::new();
        for (i, op) in ops.iter().enumerate() {
            if !seen.insert(op.id()) {
                return Err(NuqtaError::DuplicateId { index: i });
            }
        }
        let first = Lsn(coll.record.head_lsn.0 + 1);
        let mut lsn = coll.record.head_lsn;
        for op in ops {
            lsn = Lsn(lsn.0 + 1);
            let id = op.id();
            if let Some((old, _)) = coll.latest.insert(id, (lsn, op.clone())) {
                coll.by_lsn.remove(&old);
            }
            coll.by_lsn.insert(lsn, id);
        }
        coll.record.head_lsn = lsn;
        Ok(AppendReceipt {
            incarnation,
            first,
            last: lsn,
        })
    }

    async fn read_since(
        &self,
        c: &CollectionName,
        incarnation: u64,
        after: Lsn,
        limit: u32,
    ) -> Result<Vec<LoggedOp>, NuqtaError> {
        let mut st = self.lock();
        st.fault(LogOpKind::ReadSince)?;
        let coll = st.coll(c)?;
        if coll.record.incarnation != incarnation {
            return Err(NuqtaError::IncarnationChanged(c.to_string()));
        }
        if after.0 > 0 && after < coll.record.replay_floor {
            return Err(NuqtaError::ReplayGap {
                floor: coll.record.replay_floor.0,
            });
        }
        if limit == 0 || limit > MAX_READ_LIMIT {
            return Err(NuqtaError::InvalidQuery("limit"));
        }
        let limit = usize::try_from(limit).unwrap_or(usize::MAX);
        Ok(coll
            .by_lsn
            .range(Lsn(after.0.saturating_add(1))..)
            .take(limit)
            .filter_map(|(lsn, id)| {
                coll.latest.get(id).map(|(_, op)| LoggedOp {
                    lsn: *lsn,
                    op: op.clone(),
                })
            })
            .collect())
    }

    async fn head_lsn(&self, c: &CollectionName) -> Result<Lsn, NuqtaError> {
        let mut st = self.lock();
        st.fault(LogOpKind::HeadLsn)?;
        Ok(st.coll(c)?.record.head_lsn)
    }

    async fn put_snapshot(
        &self,
        c: &CollectionName,
        meta: &SnapshotMeta,
        blob: &[u8],
    ) -> Result<(), NuqtaError> {
        let mut st = self.lock();
        st.fault(LogOpKind::PutSnapshot)?;
        let coll = st.coll_mut(c)?;
        if meta.lsn > coll.record.head_lsn {
            return Err(NuqtaError::InvalidQuery("snapshot lsn above head"));
        }
        if u64::try_from(blob.len()).ok() != Some(meta.len) {
            return Err(NuqtaError::InvalidQuery("snapshot length"));
        }
        let digest: [u8; 32] = Sha256::digest(blob).into();
        if digest != meta.sha256 {
            return Err(NuqtaError::Corrupt("snapshot digest"));
        }
        coll.snapshots
            .insert(meta.lsn, (meta.clone(), blob.to_vec()));
        Ok(())
    }

    async fn list_snapshots(&self, c: &CollectionName) -> Result<Vec<SnapshotMeta>, NuqtaError> {
        let mut st = self.lock();
        st.fault(LogOpKind::ListSnapshots)?;
        Ok(st
            .coll(c)?
            .snapshots
            .values()
            .rev()
            .map(|(m, _)| m.clone())
            .collect())
    }

    async fn read_snapshot(
        &self,
        c: &CollectionName,
        lsn: Lsn,
    ) -> Result<Option<Vec<u8>>, NuqtaError> {
        let mut st = self.lock();
        st.fault(LogOpKind::ReadSnapshot)?;
        Ok(st.coll(c)?.snapshots.get(&lsn).map(|(_, b)| b.clone()))
    }

    async fn delete_snapshots_before(
        &self,
        c: &CollectionName,
        lsn: Lsn,
    ) -> Result<u64, NuqtaError> {
        let mut st = self.lock();
        st.fault(LogOpKind::DeleteSnapshotsBefore)?;
        let coll = st.coll_mut(c)?;
        let keep = coll.snapshots.split_off(&lsn);
        let removed = std::mem::replace(&mut coll.snapshots, keep).len();
        Ok(u64::try_from(removed).unwrap_or(u64::MAX))
    }

    async fn prune_tombstones(&self, c: &CollectionName, up_to: Lsn) -> Result<u64, NuqtaError> {
        let mut st = self.lock();
        st.fault(LogOpKind::PruneTombstones)?;
        let coll = st.coll_mut(c)?;
        let doomed: Vec<(Lsn, PointId)> = coll
            .by_lsn
            .range(..=up_to)
            .filter(|(_, id)| matches!(coll.latest.get(id), Some((_, PointOp::Delete(_)))))
            .map(|(l, id)| (*l, *id))
            .collect();
        for (lsn, id) in &doomed {
            coll.by_lsn.remove(lsn);
            coll.latest.remove(id);
        }
        coll.record.replay_floor = coll.record.replay_floor.max(up_to);
        Ok(u64::try_from(doomed.len()).unwrap_or(u64::MAX))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::{IndexKind, Metric, Payload, Point, Vector};

    crate::assert_point_log_contract!(mem_contract, async { MemPointLog::new() });

    fn spec() -> CollectionSpec {
        CollectionSpec::new(
            CollectionName::parse("c").unwrap(),
            2,
            Metric::Dot,
            IndexKind::Exact,
        )
    }

    fn up(n: u128) -> PointOp {
        PointOp::Upsert(Point {
            id: PointId::from_u128(n),
            vector: Vector(vec![1.0, 0.0]),
            payload: Payload::new(),
        })
    }

    /// PL11: a failed append leaves head and contents unchanged.
    #[tokio::test]
    async fn pl11_failed_append_leaves_log_unchanged() {
        let log = MemPointLog::new();
        let s = spec();
        log.create_collection(&s, 0).await.unwrap();
        let inc = log
            .get_collection(&s.name)
            .await
            .unwrap()
            .unwrap()
            .incarnation;
        log.append(&s.name, inc, &[up(1)]).await.unwrap();
        log.fail_next(LogOpKind::Append);
        assert!(matches!(
            log.append(&s.name, inc, &[up(2), up(3)]).await,
            Err(NuqtaError::Storage(_))
        ));
        assert_eq!(log.head_lsn(&s.name).await.unwrap(), Lsn(1));
        let ops = log.read_since(&s.name, inc, Lsn(0), 100).await.unwrap();
        assert_eq!(
            ops,
            vec![LoggedOp {
                lsn: Lsn(1),
                op: up(1)
            }]
        );
        // The fault is one-shot.
        assert_eq!(
            log.append(&s.name, inc, &[up(2)]).await.unwrap().first,
            Lsn(2)
        );
    }

    #[tokio::test]
    async fn every_method_has_a_fault_hook() {
        let log = MemPointLog::new();
        let s = spec();
        let n = &s.name;
        log.create_collection(&s, 0).await.unwrap();
        let kinds = [
            LogOpKind::CreateCollection,
            LogOpKind::GetCollection,
            LogOpKind::ListCollections,
            LogOpKind::DropCollection,
            LogOpKind::Append,
            LogOpKind::ReadSince,
            LogOpKind::HeadLsn,
            LogOpKind::PutSnapshot,
            LogOpKind::ListSnapshots,
            LogOpKind::ReadSnapshot,
            LogOpKind::DeleteSnapshotsBefore,
            LogOpKind::PruneTombstones,
        ];
        for k in kinds {
            log.fail_next(k);
        }
        let meta = SnapshotMeta {
            lsn: Lsn(0),
            len: 0,
            sha256: Sha256::digest([]).into(),
            created_at_ms: 0,
        };
        assert!(log.create_collection(&s, 0).await.is_err());
        assert!(log.get_collection(n).await.is_err());
        assert!(log.list_collections().await.is_err());
        assert!(log.drop_collection(n).await.is_err());
        assert!(log.append(n, 1, &[up(1)]).await.is_err());
        assert!(log.read_since(n, 1, Lsn(0), 1).await.is_err());
        assert!(log.head_lsn(n).await.is_err());
        assert!(log.put_snapshot(n, &meta, &[]).await.is_err());
        assert!(log.list_snapshots(n).await.is_err());
        assert!(log.read_snapshot(n, Lsn(0)).await.is_err());
        assert!(log.delete_snapshots_before(n, Lsn(0)).await.is_err());
        assert!(log.prune_tombstones(n, Lsn(0)).await.is_err());
        // Nothing changed, and every hook is spent.
        assert!(log.get_collection(n).await.unwrap().is_some());
        assert_eq!(log.head_lsn(n).await.unwrap(), Lsn(0));
    }

    #[tokio::test]
    async fn read_limit_bounds() {
        let log = MemPointLog::new();
        let s = spec();
        log.create_collection(&s, 0).await.unwrap();
        assert!(matches!(
            log.read_since(&s.name, 1, Lsn(0), 0).await,
            Err(NuqtaError::InvalidQuery("limit"))
        ));
        assert!(matches!(
            log.read_since(&s.name, 1, Lsn(0), 10_001).await,
            Err(NuqtaError::InvalidQuery("limit"))
        ));
        assert!(
            log.read_since(&s.name, 1, Lsn(0), 10_000)
                .await
                .unwrap()
                .is_empty()
        );
        // A poisoned lock stays usable.
        let l2 = log.clone();
        let _ = std::thread::spawn(move || {
            let _g = l2.state.lock().unwrap();
            panic!("poison");
        })
        .join();
        assert!(log.get_collection(&s.name).await.unwrap().is_some());
    }
}
