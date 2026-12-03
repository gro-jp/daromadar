//! The §14.1/§14.4 concurrency paths that sequential writers never reach: a foreign write between the freshness
//! check and the append (seen only through the receipt), a write that lands in an incarnation dropped right after it,
//! and a prune between reading the record and replaying a snapshot on open. [`HookLog`] wraps a [`MemPointLog`] and
//! runs one armed foreign action at a chosen point of the store's own calls.

use std::sync::Mutex;

use nuqta_core::{AppendReceipt, CollectionRecord, LoggedOp};

use super::*;

/// Where an armed action runs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum At {
    /// After `head_lsn` read the head (so the caller sees the old one).
    AfterHead,
    /// After a successful `append`, before it returns.
    AfterAppend,
    /// Before `read_since` reads.
    BeforeReadSince,
}

/// A foreign action on the shared log.
#[derive(Debug, Clone)]
enum Act {
    /// Another writer appends these ops to the current incarnation.
    Append(Vec<PointOp>),
    /// Another writer drops the collection and creates it again with this spec.
    Recreate(CollectionSpec),
    /// Another writer prunes up to this lsn.
    Prune(Lsn),
}

/// Armed actions in order; at each call only the first entry for that point counts: it fires once its skip count
/// is used up.
#[derive(Debug, Clone, Default)]
struct HookLog {
    inner: MemPointLog,
    armed: Arc<Mutex<Vec<(At, usize, Act)>>>,
}

impl HookLog {
    fn arm(&self, at: At, act: Act) {
        self.arm_after(at, 0, act);
    }

    /// Fires at the `skip + 1`-th call at `at` once this entry is the first one armed there.
    fn arm_after(&self, at: At, skip: usize, act: Act) {
        self.armed.lock().unwrap().push((at, skip, act));
    }

    fn pending(&self) -> usize {
        self.armed.lock().unwrap().len()
    }

    async fn fire(&self, c: &CollectionName, at: At) {
        let act = {
            let mut armed = self.armed.lock().unwrap();
            match armed.iter().position(|(a, _, _)| *a == at) {
                Some(i) if armed[i].1 > 0 => {
                    armed[i].1 -= 1;
                    None
                }
                Some(i) => Some(armed.remove(i).2),
                None => None,
            }
        };
        match act {
            None => {}
            Some(Act::Append(ops)) => {
                let inc = self
                    .inner
                    .get_collection(c)
                    .await
                    .unwrap()
                    .unwrap()
                    .incarnation;
                self.inner.append(c, inc, &ops).await.unwrap();
            }
            Some(Act::Recreate(spec)) => {
                assert!(self.inner.drop_collection(c).await.unwrap());
                self.inner.create_collection(&spec, 0).await.unwrap();
            }
            Some(Act::Prune(up_to)) => {
                self.inner.prune_tombstones(c, up_to).await.unwrap();
            }
        }
    }
}

#[async_trait::async_trait]
impl PointLog for HookLog {
    async fn create_collection(
        &self,
        spec: &CollectionSpec,
        created_at_ms: i64,
    ) -> Result<EnsureOutcome, NuqtaError> {
        self.inner.create_collection(spec, created_at_ms).await
    }
    async fn get_collection(
        &self,
        name: &CollectionName,
    ) -> Result<Option<CollectionRecord>, NuqtaError> {
        self.inner.get_collection(name).await
    }
    async fn list_collections(&self) -> Result<Vec<CollectionRecord>, NuqtaError> {
        self.inner.list_collections().await
    }
    async fn drop_collection(&self, name: &CollectionName) -> Result<bool, NuqtaError> {
        self.inner.drop_collection(name).await
    }
    async fn append(
        &self,
        c: &CollectionName,
        incarnation: u64,
        ops: &[PointOp],
    ) -> Result<AppendReceipt, NuqtaError> {
        let r = self.inner.append(c, incarnation, ops).await?;
        self.fire(c, At::AfterAppend).await;
        Ok(r)
    }
    async fn read_since(
        &self,
        c: &CollectionName,
        incarnation: u64,
        after: Lsn,
        limit: u32,
    ) -> Result<Vec<LoggedOp>, NuqtaError> {
        self.fire(c, At::BeforeReadSince).await;
        self.inner.read_since(c, incarnation, after, limit).await
    }
    async fn head_lsn(&self, c: &CollectionName) -> Result<Lsn, NuqtaError> {
        let head = self.inner.head_lsn(c).await?;
        self.fire(c, At::AfterHead).await;
        Ok(head)
    }
    async fn put_snapshot(
        &self,
        c: &CollectionName,
        meta: &SnapshotMeta,
        blob: &[u8],
    ) -> Result<(), NuqtaError> {
        self.inner.put_snapshot(c, meta, blob).await
    }
    async fn list_snapshots(&self, c: &CollectionName) -> Result<Vec<SnapshotMeta>, NuqtaError> {
        self.inner.list_snapshots(c).await
    }
    async fn read_snapshot(
        &self,
        c: &CollectionName,
        lsn: Lsn,
    ) -> Result<Option<Vec<u8>>, NuqtaError> {
        self.inner.read_snapshot(c, lsn).await
    }
    async fn delete_snapshots_before(
        &self,
        c: &CollectionName,
        lsn: Lsn,
    ) -> Result<u64, NuqtaError> {
        self.inner.delete_snapshots_before(c, lsn).await
    }
    async fn prune_tombstones(&self, c: &CollectionName, up_to: Lsn) -> Result<u64, NuqtaError> {
        self.inner.prune_tombstones(c, up_to).await
    }
}

async fn open_hooked(log: &HookLog) -> HnswStore<HookLog> {
    HnswStore::open(
        log.clone(),
        Arc::new(ManualClock::new(1_000)),
        HnswStoreConfig::default(),
    )
    .await
    .unwrap()
    .0
}

fn up(n: u128) -> PointOp {
    PointOp::Upsert(pt(n, [9.0, 9.0, f32::from(u16::try_from(n).unwrap())]))
}

#[tokio::test]
async fn receipt_reveals_a_foreign_write_between_check_and_append() {
    let log = HookLog::default();
    let a = open_hooked(&log).await;
    let sp = spec("rcpt");
    let c = &sp.name;
    a.ensure_collection(sp.clone()).await.unwrap();
    a.upsert(c, pts(0..2)).await.unwrap();
    // The freshness check sees head 2 = applied; the foreign upsert of 7 takes lsn 3; A's own op gets lsn 4.
    log.arm(At::AfterHead, Act::Append(vec![up(7)]));
    a.upsert(c, pts(3..4)).await.unwrap();
    assert_eq!(log.pending(), 0);
    assert_eq!(
        all_ids(&a, c).await,
        vec![0, 1, 3, 7],
        "the receipt catch-up applied 7"
    );
    assert_eq!(a.maintenance_status(c).unwrap().applied_lsn, Lsn(4));
    let got = a
        .get(
            c,
            &[PointId::from_u128(3), PointId::from_u128(7)],
            ReadOptions::ALL,
        )
        .await
        .unwrap();
    assert!(got.iter().all(Option::is_some));
    // A delete of an id another writer inserts between the check and the append: the collapsed log keeps only the
    // delete for 9, so the catch-up never sees the insert and the count is 0 (the best-effort case of §14.1); the
    // log and the index stay correct.
    log.arm(At::AfterHead, Act::Append(vec![up(9)]));
    assert_eq!(a.delete(c, &[PointId::from_u128(9)]).await.unwrap(), 0);
    assert_eq!(all_ids(&a, c).await, vec![0, 1, 3, 7]);
    // A reopened store equals the live one.
    let b = open_hooked(&log).await;
    assert_eq!(all_ids(&b, c).await, vec![0, 1, 3, 7]);
    assert_eq!(log.inner.head_lsn(c).await.unwrap(), Lsn(6));
}

#[tokio::test]
async fn write_into_a_dropped_incarnation_is_retried_once() {
    let log = HookLog::default();
    let a = open_hooked(&log).await;
    let sp = spec("drop");
    let c = &sp.name;
    a.ensure_collection(sp.clone()).await.unwrap();
    a.upsert(c, pts(0..2)).await.unwrap();
    // A foreign op makes the receipt skip an lsn; right after A's append the collection is recreated (same spec),
    // so the catch-up finds a new incarnation, reloads, and the write is retried against it.
    log.arm(At::AfterHead, Act::Append(vec![up(7)]));
    log.arm(At::AfterAppend, Act::Recreate(sp.clone()));
    a.upsert(c, pts(3..4)).await.unwrap();
    assert_eq!(log.pending(), 0);
    assert_eq!(
        all_ids(&a, c).await,
        vec![3],
        "only the retried write is in the new incarnation"
    );
    assert_eq!(log.inner.head_lsn(c).await.unwrap(), Lsn(1));
    let b = open_hooked(&log).await;
    assert_eq!(all_ids(&b, c).await, vec![3]);
}

#[tokio::test]
async fn write_into_a_dropped_incarnation_with_another_spec_is_a_mismatch() {
    let log = HookLog::default();
    let a = open_hooked(&log).await;
    let sp = spec("drop2");
    let c = &sp.name;
    a.ensure_collection(sp.clone()).await.unwrap();
    a.upsert(c, pts(0..2)).await.unwrap();
    let other = CollectionSpec {
        dimension: 2,
        ..sp.clone()
    };
    log.arm(At::AfterHead, Act::Append(vec![up(7)]));
    log.arm(At::AfterAppend, Act::Recreate(other.clone()));
    assert!(matches!(
        a.upsert(c, pts(3..4)).await,
        Err(NuqtaError::SpecMismatch(_))
    ));
    // Nothing was written to the new incarnation, and A now holds its (empty) index.
    assert_eq!(log.inner.head_lsn(c).await.unwrap(), Lsn(0));
    assert_eq!(a.collection(c).await.unwrap(), Some(other));
    assert_eq!(a.count(c, None).await.unwrap(), 0);
}

#[tokio::test]
async fn a_second_dropped_incarnation_gives_up() {
    let log = HookLog::default();
    let a = open_hooked(&log).await;
    let sp = spec("drop3");
    let c = &sp.name;
    a.ensure_collection(sp.clone()).await.unwrap();
    a.upsert(c, pts(0..2)).await.unwrap();
    log.arm(At::AfterHead, Act::Append(vec![up(7)]));
    log.arm(At::AfterAppend, Act::Recreate(sp.clone()));
    // The reload after the first drop reads the head once; the retry's freshness check is the next read.
    log.arm_after(At::AfterHead, 1, Act::Append(vec![up(7)]));
    log.arm(At::AfterAppend, Act::Recreate(sp.clone()));
    assert!(matches!(
        a.upsert(c, pts(3..4)).await,
        Err(NuqtaError::IncarnationChanged(_))
    ));
    assert_eq!(log.pending(), 0);
    // The handle holds the newest incarnation, which is empty.
    assert_eq!(a.count(c, None).await.unwrap(), 0);
    a.upsert(c, pts(5..6)).await.unwrap();
    assert_eq!(all_ids(&a, c).await, vec![5]);
}

#[tokio::test]
async fn open_retries_once_after_a_prune_between_record_and_replay() {
    let log = HookLog::default();
    let a = open_hooked(&log).await;
    let sp = spec("prune");
    let c = &sp.name;
    a.ensure_collection(sp.clone()).await.unwrap();
    a.upsert(c, pts(0..4)).await.unwrap();
    a.snapshot(c).await.unwrap(); // at lsn 4
    a.delete(c, &[PointId::from_u128(0)]).await.unwrap(); // lsn 5
    a.upsert(c, pts(10..12)).await.unwrap(); // lsn 6, 7
    // Open reads the record (floor 0), accepts the snapshot at 4, and before it replays from 4 another writer
    // prunes to 6: ReplayGap, then one retry from the re-read record, which rejects the snapshot and rebuilds.
    log.arm(At::BeforeReadSince, Act::Prune(Lsn(6)));
    let (b, report) = HnswStore::open(
        log.clone(),
        Arc::new(ManualClock::new(1_000)),
        HnswStoreConfig::default(),
    )
    .await
    .unwrap();
    assert_eq!(log.pending(), 0);
    let open = &report.collections[0];
    assert_eq!(open.source, OpenSource::Rebuilt);
    assert_eq!(
        open.rejected_snapshots,
        vec![(Lsn(4), "below replay floor")]
    );
    assert_eq!(all_ids(&b, c).await, vec![1, 2, 3, 10, 11]);
}

#[tokio::test]
async fn a_write_after_the_collection_was_dropped_elsewhere_forgets_the_handle() {
    let log = HookLog::default();
    let a = open_hooked(&log).await;
    let sp = spec("gone");
    let c = &sp.name;
    a.ensure_collection(sp.clone()).await.unwrap();
    a.upsert(c, pts(0..2)).await.unwrap();
    assert!(log.inner.drop_collection(c).await.unwrap());
    assert!(matches!(
        a.upsert(c, pts(3..4)).await,
        Err(NuqtaError::CollectionNotFound(_))
    ));
    assert_eq!(a.collection(c).await.unwrap(), None);
}
