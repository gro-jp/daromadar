//! Store-level tests: write path, maintenance, compaction, snapshots, open/recovery, poisoning, capacity.

use std::sync::Arc;

use nuqta_core::testkit::ManualClock;
use nuqta_core::{
    CollectionName, ExactStore, HnswParams, IndexKind, LogOpKind, MemPointLog, Metric, Payload,
    PayloadValue, PointLog, Quantization, Vector,
};

use super::*;
use crate::config::{PlannerConfig, PlannerMode, SnapshotConfig};
use crate::index::PlanPath;

fn name(s: &str) -> CollectionName {
    CollectionName::parse(s).unwrap()
}

fn spec(n: &str) -> CollectionSpec {
    let p = HnswParams {
        m: 4,
        ef_construction: 16,
        seed: 7,
        max_level: 16,
    };
    CollectionSpec::new(name(n), 3, Metric::Euclidean, IndexKind::Hnsw(p))
}

fn pt(n: u128, v: [f32; 3]) -> Point {
    let payload: Payload = [("n".to_owned(), PayloadValue::Int(i64::try_from(n).unwrap()))]
        .into_iter()
        .collect();
    Point {
        id: PointId::from_u128(n),
        vector: Vector(v.to_vec()),
        payload,
    }
}

fn pts(range: std::ops::Range<u128>) -> Vec<Point> {
    range
        .map(|i| pt(i, [f32::from(u16::try_from(i).unwrap()), 1.0, -0.5]))
        .collect()
}

async fn open_with(log: MemPointLog, cfg: HnswStoreConfig) -> (HnswStore<MemPointLog>, OpenReport) {
    HnswStore::open(log, Arc::new(ManualClock::new(1_000)), cfg)
        .await
        .unwrap()
}

async fn open(log: MemPointLog) -> HnswStore<MemPointLog> {
    open_with(log, HnswStoreConfig::default()).await.0
}

fn forced_exact() -> HnswStoreConfig {
    HnswStoreConfig {
        planner: PlannerConfig {
            mode: PlannerMode::ForceExact,
            ..PlannerConfig::default()
        },
        ..HnswStoreConfig::default()
    }
}

async fn all_ids(s: &dyn VectorStore, c: &CollectionName) -> Vec<u128> {
    s.scroll(c, None, None, 1000, ReadOptions::NONE)
        .await
        .unwrap()
        .points
        .iter()
        .map(|p| p.id.as_u128())
        .collect()
}

#[tokio::test]
async fn delete_of_a_non_live_id_logs_a_delete_and_returns_zero() {
    let log = MemPointLog::new();
    let s = open(log.clone()).await;
    let sp = spec("c");
    s.ensure_collection(sp.clone()).await.unwrap();
    s.upsert(&sp.name, pts(0..2)).await.unwrap();
    assert_eq!(
        s.delete(&sp.name, &[PointId::from_u128(99)]).await.unwrap(),
        0
    );
    assert_eq!(log.head_lsn(&sp.name).await.unwrap(), Lsn(3));
    let inc = log
        .get_collection(&sp.name)
        .await
        .unwrap()
        .unwrap()
        .incarnation;
    let ops = log.read_since(&sp.name, inc, Lsn(2), 10).await.unwrap();
    assert_eq!(ops[0].op, PointOp::Delete(PointId::from_u128(99)));
    // Empty batches write nothing.
    s.upsert(&sp.name, vec![]).await.unwrap();
    assert_eq!(s.delete(&sp.name, &[]).await.unwrap(), 0);
    assert_eq!(log.head_lsn(&sp.name).await.unwrap(), Lsn(3));
}

#[tokio::test]
async fn maintenance_thresholds_and_one_compaction_at_a_time() {
    let cfg = HnswStoreConfig {
        compaction: crate::config::CompactionConfig {
            tombstone_ratio: 0.2,
            min_tombstones: 3,
        },
        snapshot: SnapshotConfig {
            every_ops: 5,
            ..SnapshotConfig::default()
        },
        ..HnswStoreConfig::default()
    };
    let (s, _) = open_with(MemPointLog::new(), cfg).await;
    let sp = spec("m");
    let c = &sp.name;
    s.ensure_collection(sp.clone()).await.unwrap();
    s.upsert(c, pts(0..4)).await.unwrap();
    let st = s.maintenance_status(c).unwrap();
    assert_eq!(
        (
            st.live,
            st.tombstones,
            st.ops_since_snapshot,
            st.needs_snapshot,
            st.needs_compaction
        ),
        (4, 0, 4, false, false)
    );
    s.upsert(c, pts(4..10)).await.unwrap();
    assert!(s.maintenance_status(c).unwrap().needs_snapshot);
    s.delete(c, &[PointId::from_u128(0), PointId::from_u128(1)])
        .await
        .unwrap();
    assert!(
        !s.maintenance_status(c).unwrap().needs_compaction,
        "2 < min_tombstones"
    );
    s.delete(c, &[PointId::from_u128(2)]).await.unwrap();
    let st = s.maintenance_status(c).unwrap();
    assert!(st.needs_compaction, "3 of 10 slots tombstoned (0.3 ≥ 0.2)");
    let job = s.prepare_compaction(c).unwrap();
    assert_eq!(job.collection(), c);
    assert!(matches!(
        s.prepare_compaction(c),
        Err(NuqtaError::InvalidQuery("compaction in progress"))
    ));
    drop(job);
    let job = s.prepare_compaction(c).unwrap();
    let report = s.finish_compaction(job.build()).await.unwrap();
    assert_eq!(
        (report.slots_before, report.slots_after, report.replayed_ops),
        (10, 7, 0)
    );
    assert!(report.snapshot.is_some());
    let st = s.maintenance_status(c).unwrap();
    assert_eq!(
        (
            st.tombstones,
            st.ops_since_snapshot,
            st.needs_snapshot,
            st.needs_compaction
        ),
        (0, 0, false, false)
    );
    assert!(
        s.prepare_compaction(c).is_ok(),
        "the flag is released after finish"
    );
    assert!(matches!(
        s.maintenance_status(&name("zz")),
        Err(NuqtaError::CollectionNotFound(_))
    ));
}

#[tokio::test]
async fn three_phase_compaction_with_writes_during_build_equals_exact() {
    let log = MemPointLog::new();
    let (s, _) = open_with(log.clone(), forced_exact()).await;
    let oracle = ExactStore::new();
    let sp = spec("comp");
    let c = &sp.name;
    for st in [&s as &dyn VectorStore, &oracle] {
        st.ensure_collection(sp.clone()).await.unwrap();
        st.upsert(c, pts(0..40)).await.unwrap();
        st.delete(
            c,
            &(0..20)
                .step_by(2)
                .map(PointId::from_u128)
                .collect::<Vec<_>>(),
        )
        .await
        .unwrap();
    }
    let job = s.prepare_compaction(c).unwrap();
    // Writes while the replacement is built.
    for st in [&s as &dyn VectorStore, &oracle] {
        st.upsert(c, pts(40..45)).await.unwrap();
        st.upsert(c, vec![pt(1, [100.0, 0.0, 0.0])]).await.unwrap();
        st.delete(c, &[PointId::from_u128(3), PointId::from_u128(41)])
            .await
            .unwrap();
    }
    let built = job.build();
    let report = s.finish_compaction(built).await.unwrap();
    // 8 ops after X, but the upsert of 41 is collapsed into its delete (§10.2).
    assert_eq!(report.replayed_ops, 7);
    assert_eq!(all_ids(&s, c).await, all_ids(&oracle, c).await);
    for q in [[0.0f32, 1.0, -0.5], [100.0, 0.0, 0.0], [30.0, 1.0, 0.0]] {
        let a = s.query(c, Query::new(q.to_vec(), 10)).await.unwrap();
        let b = oracle.query(c, Query::new(q.to_vec(), 10)).await.unwrap();
        assert_eq!(a, b);
    }
    // The tombstones from before X are gone; the overwrite of 1 and the delete of 3 after X left two.
    assert_eq!(s.maintenance_status(c).unwrap().tombstones, 2);
}

#[tokio::test]
async fn snapshot_reopen_gives_bit_identical_queries() {
    let log = MemPointLog::new();
    let s = open(log.clone()).await;
    let sp = spec("snap");
    let c = &sp.name;
    s.ensure_collection(sp.clone()).await.unwrap();
    s.upsert(c, pts(0..50)).await.unwrap();
    s.delete(c, &[PointId::from_u128(5), PointId::from_u128(6)])
        .await
        .unwrap();
    let meta = s.snapshot(c).await.unwrap();
    assert_eq!(meta.lsn, Lsn(52), "50 upserts and 2 deletes");
    s.upsert(c, pts(50..55)).await.unwrap();
    let (r, report) = open_with(log.clone(), HnswStoreConfig::default()).await;
    let co = &report.collections[0];
    assert_eq!(
        (co.source, co.replayed_ops, co.rejected_snapshots.clone()),
        (OpenSource::Snapshot { lsn: Lsn(52) }, 5, vec![])
    );
    for q in [[0.0f32, 1.0, -0.5], [25.0, 0.0, 0.0], [54.0, 1.0, -0.5]] {
        for cfg_q in [
            Query::new(q.to_vec(), 7),
            Query {
                exact: true,
                ..Query::new(q.to_vec(), 7)
            },
        ] {
            let a = s.query(c, cfg_q.clone()).await.unwrap();
            let b = r.query(c, cfg_q).await.unwrap();
            assert_eq!(
                a.iter()
                    .map(|p| (p.id, p.score.to_bits()))
                    .collect::<Vec<_>>(),
                b.iter()
                    .map(|p| (p.id, p.score.to_bits()))
                    .collect::<Vec<_>>()
            );
        }
    }
    assert_eq!(all_ids(&s, c).await, all_ids(&r, c).await);
}

/// Puts `blob` as the snapshot at `lsn` (with a matching digest, so only nuqta's own checks reject it).
async fn put_raw(log: &MemPointLog, c: &CollectionName, lsn: Lsn, blob: &[u8]) {
    let meta = SnapshotMeta {
        lsn,
        len: u64::try_from(blob.len()).unwrap(),
        sha256: Sha256::digest(blob).into(),
        created_at_ms: 0,
    };
    log.put_snapshot(c, &meta, blob).await.unwrap();
}

#[tokio::test]
async fn corrupt_snapshots_fall_back_to_older_then_rebuild() {
    let log = MemPointLog::new();
    let cfg = HnswStoreConfig {
        snapshot: SnapshotConfig {
            keep: 10,
            ..SnapshotConfig::default()
        },
        ..HnswStoreConfig::default()
    };
    let (s, _) = open_with(log.clone(), cfg).await;
    let sp = spec("corrupt");
    let c = &sp.name;
    s.ensure_collection(sp.clone()).await.unwrap();
    s.upsert(c, pts(0..10)).await.unwrap();
    let older = s.snapshot(c).await.unwrap();
    s.upsert(c, pts(10..20)).await.unwrap();
    let newer = s.snapshot(c).await.unwrap();
    s.upsert(c, pts(20..22)).await.unwrap();
    let good_new = log.read_snapshot(c, newer.lsn).await.unwrap().unwrap();
    let good_old = log.read_snapshot(c, older.lsn).await.unwrap().unwrap();
    let want = all_ids(&s, c).await;
    let mut flipped = good_new.clone();
    flipped[60] ^= 0x10;
    let mut magic = good_new.clone();
    magic[1] = b'Z';
    let mut future = good_new.clone();
    future[8] = 9;
    let truncated = good_new[..good_new.len() - 7].to_vec();
    // A snapshot of another collection's spec (valid on its own).
    let other = open(MemPointLog::new()).await;
    let osp = CollectionSpec {
        dimension: 3,
        metric: Metric::Dot,
        ..sp.clone()
    };
    other.ensure_collection(osp.clone()).await.unwrap();
    other.upsert(c, vec![pt(1, [1.0, 0.0, 0.0])]).await.unwrap();
    let foreign = other
        .log()
        .read_snapshot(c, other.snapshot(c).await.unwrap().lsn)
        .await
        .unwrap()
        .unwrap();
    for (bad, reason) in [
        (&flipped, "digest"),
        (&magic, "magic"),
        (&future, "format"),
        (&truncated, "digest"),
        (&foreign, "spec"),
    ] {
        put_raw(&log, c, newer.lsn, bad).await;
        let (r, report) = open_with(log.clone(), HnswStoreConfig::default()).await;
        let co = &report.collections[0];
        assert_eq!(co.rejected_snapshots, vec![(newer.lsn, reason)]);
        assert_eq!(co.source, OpenSource::Snapshot { lsn: older.lsn });
        assert_eq!(all_ids(&r, c).await, want);
    }
    // Both bad: rebuild from the log.
    let mut old_bad = good_old.clone();
    old_bad[0] = 0;
    put_raw(&log, c, older.lsn, &old_bad).await;
    let (r, report) = open_with(log.clone(), HnswStoreConfig::default()).await;
    let co = &report.collections[0];
    assert_eq!(
        co.rejected_snapshots,
        vec![(newer.lsn, "spec"), (older.lsn, "magic")]
    );
    assert_eq!((co.source, co.replayed_ops), (OpenSource::Rebuilt, 22));
    assert_eq!(all_ids(&r, c).await, want);
    // A snapshot below the replay floor is skipped.
    log.prune_tombstones(c, Lsn(21)).await.unwrap();
    put_raw(&log, c, newer.lsn, &good_new).await;
    let (_, report) = open_with(log.clone(), HnswStoreConfig::default()).await;
    let co = &report.collections[0];
    assert_eq!(
        co.rejected_snapshots,
        vec![
            (newer.lsn, "below replay floor"),
            (older.lsn, "below replay floor")
        ]
    );
    assert_eq!(co.source, OpenSource::Rebuilt);
}

#[tokio::test]
async fn open_reports_empty_and_rebuilt_and_ensure_loads_existing() {
    let log = MemPointLog::new();
    let a = open(log.clone()).await;
    a.ensure_collection(spec("a")).await.unwrap();
    a.ensure_collection(spec("b")).await.unwrap();
    a.upsert(&name("b"), pts(0..3)).await.unwrap();
    let (b, report) = open_with(log.clone(), HnswStoreConfig::default()).await;
    let sources: Vec<(String, OpenSource)> = report
        .collections
        .iter()
        .map(|c| (c.name.to_string(), c.source))
        .collect();
    assert_eq!(
        sources,
        vec![
            ("a".into(), OpenSource::Empty),
            ("b".into(), OpenSource::Rebuilt)
        ]
    );
    assert!(report.collections.iter().all(|c| c.elapsed_ms == 0));
    // A collection created by another handle: ensure on this store reports Existed and loads it.
    a.ensure_collection(spec("c")).await.unwrap();
    a.upsert(&name("c"), pts(0..2)).await.unwrap();
    assert_eq!(
        b.collection(&name("c")).await.unwrap(),
        None,
        "not seen before a call"
    );
    assert_eq!(
        b.ensure_collection(spec("c")).await.unwrap(),
        EnsureOutcome::Existed
    );
    assert_eq!(b.count(&name("c"), None).await.unwrap(), 2);
    // Recreated elsewhere with the same spec: ensure reloads to the new incarnation.
    a.drop_collection(&name("c")).await.unwrap();
    a.ensure_collection(spec("c")).await.unwrap();
    assert_eq!(
        b.ensure_collection(spec("c")).await.unwrap(),
        EnsureOutcome::Existed
    );
    assert_eq!(b.count(&name("c"), None).await.unwrap(), 0);
    assert_eq!(b.list_collections().await.unwrap().len(), 3);
    assert!(matches!(
        b.ensure_collection(CollectionSpec {
            dimension: 4,
            ..spec("c")
        })
        .await,
        Err(NuqtaError::SpecMismatch(_))
    ));
    assert!(format!("{b:?}").contains("HnswStore"));
    assert_eq!(b.config().default_ef_search, 64);
}

#[tokio::test]
async fn refresh_applies_foreign_writes() {
    let log = MemPointLog::new();
    let a = open(log.clone()).await;
    let b = open(log.clone()).await;
    let sp = spec("r");
    a.ensure_collection(sp.clone()).await.unwrap();
    b.ensure_collection(sp.clone()).await.unwrap();
    a.upsert(&sp.name, pts(0..4)).await.unwrap();
    assert_eq!(b.count(&sp.name, None).await.unwrap(), 0);
    assert_eq!(b.refresh(&sp.name).await.unwrap(), 4);
    assert_eq!(b.count(&sp.name, None).await.unwrap(), 4);
    assert_eq!(b.refresh(&sp.name).await.unwrap(), 0);
    // A recreated collection reloads on refresh; a dropped one is forgotten.
    a.drop_collection(&sp.name).await.unwrap();
    a.ensure_collection(sp.clone()).await.unwrap();
    assert_eq!(b.refresh(&sp.name).await.unwrap(), 0);
    assert_eq!(b.count(&sp.name, None).await.unwrap(), 0);
    a.drop_collection(&sp.name).await.unwrap();
    assert!(matches!(
        b.refresh(&sp.name).await,
        Err(NuqtaError::CollectionNotFound(_))
    ));
    assert_eq!(b.collection(&sp.name).await.unwrap(), None);
}

#[tokio::test]
async fn alternating_writers_catch_up_at_the_freshness_check() {
    // Two handles write alternately; each write's freshness check (head > applied) applies the other's ops. The
    // receipt path (a foreign write between the check and the append) is in `hooks`.
    let log = MemPointLog::new();
    let a = open(log.clone()).await;
    let b = open(log.clone()).await;
    let sp = spec("alt");
    a.ensure_collection(sp.clone()).await.unwrap();
    b.ensure_collection(sp.clone()).await.unwrap();
    for i in 0..6u128 {
        let s = if i % 2 == 0 { &a } else { &b };
        s.upsert(&sp.name, vec![pt(i, [1.0, 0.0, 0.0])])
            .await
            .unwrap();
    }
    assert_eq!(
        a.count(&sp.name, None).await.unwrap(),
        5,
        "A saw B's writes up to its last own write"
    );
    a.refresh(&sp.name).await.unwrap();
    assert_eq!(a.count(&sp.name, None).await.unwrap(), 6);
}

#[tokio::test]
async fn poisoned_lock_reports_poisoned() {
    let s = open(MemPointLog::new()).await;
    let sp = spec("p");
    let c = &sp.name;
    s.ensure_collection(sp.clone()).await.unwrap();
    s.upsert(c, pts(0..2)).await.unwrap();
    s.poison(c);
    let p = |r: Result<_, NuqtaError>| matches!(r, Err(NuqtaError::Poisoned));
    assert!(p(s
        .get(c, &[PointId::from_u128(0)], ReadOptions::NONE)
        .await
        .map(|_| ())));
    assert!(p(s
        .query(c, Query::new(vec![1.0, 0.0, 0.0], 1))
        .await
        .map(|_| ())));
    assert!(p(s.count(c, None).await.map(|_| ())));
    assert!(p(s
        .scroll(c, None, None, 5, ReadOptions::NONE)
        .await
        .map(|_| ())));
    assert!(p(s.upsert(c, pts(5..6)).await));
    assert!(p(s.delete(c, &[PointId::from_u128(0)]).await.map(|_| ())));
    assert!(p(s.collection(c).await.map(|_| ())));
    assert!(p(s.maintenance_status(c).map(|_| ())));
    assert!(p(s.snapshot(c).await.map(|_| ())));
}

#[tokio::test]
async fn capacity_error_writes_nothing() {
    let log = MemPointLog::new();
    let s = open(log.clone()).await;
    let sp = spec("cap");
    let c = &sp.name;
    s.ensure_collection(sp.clone()).await.unwrap();
    s.upsert(c, pts(0..2)).await.unwrap();
    s.set_slot_limit(c, 3);
    assert!(matches!(
        s.upsert(c, pts(2..4)).await,
        Err(NuqtaError::CapacityExceeded("slots"))
    ));
    assert_eq!(log.head_lsn(c).await.unwrap(), Lsn(2));
    s.upsert(c, pts(2..3)).await.unwrap();
    assert_eq!(s.count(c, None).await.unwrap(), 3);
    // Deletes need no slots.
    assert_eq!(s.delete(c, &[PointId::from_u128(0)]).await.unwrap(), 1);
}

#[tokio::test]
async fn log_errors_leave_the_index_unchanged() {
    let log = MemPointLog::new();
    let s = open(log.clone()).await;
    let sp = spec("err");
    let c = &sp.name;
    s.ensure_collection(sp.clone()).await.unwrap();
    s.upsert(c, pts(0..3)).await.unwrap();
    log.fail_next(LogOpKind::Append);
    assert!(matches!(
        s.upsert(c, pts(3..5)).await,
        Err(NuqtaError::Storage(_))
    ));
    assert_eq!(s.count(c, None).await.unwrap(), 3);
    log.fail_next(LogOpKind::HeadLsn);
    assert!(matches!(
        s.delete(c, &[PointId::from_u128(0)]).await,
        Err(NuqtaError::Storage(_))
    ));
    log.fail_next(LogOpKind::PutSnapshot);
    assert!(s.snapshot(c).await.is_err());
    log.fail_next(LogOpKind::CreateCollection);
    assert!(s.ensure_collection(spec("other")).await.is_err());
    log.fail_next(LogOpKind::ListCollections);
    assert!(
        HnswStore::open(
            log.clone(),
            Arc::new(ManualClock::new(0)),
            HnswStoreConfig::default()
        )
        .await
        .is_err()
    );
    log.fail_next(LogOpKind::DropCollection);
    assert!(s.drop_collection(c).await.is_err());
    assert_eq!(s.count(c, None).await.unwrap(), 3);
    // Missing collections.
    let m = name("missing");
    assert!(matches!(
        s.query_with_trace(&m, Query::new(vec![1.0], 1)).await,
        Err(NuqtaError::CollectionNotFound(_))
    ));
    assert!(matches!(
        s.prepare_compaction(&m),
        Err(NuqtaError::CollectionNotFound(_))
    ));
    assert!(matches!(
        s.snapshot(&m).await,
        Err(NuqtaError::CollectionNotFound(_))
    ));
    assert!(matches!(
        s.refresh(&m).await,
        Err(NuqtaError::CollectionNotFound(_))
    ));
}

#[tokio::test]
async fn compaction_discarded_when_the_collection_was_recreated() {
    let log = MemPointLog::new();
    let a = open(log.clone()).await;
    let b = open(log.clone()).await;
    let sp = spec("re");
    let c = &sp.name;
    a.ensure_collection(sp.clone()).await.unwrap();
    a.upsert(c, pts(0..5)).await.unwrap();
    let job = a.prepare_compaction(c).unwrap();
    b.ensure_collection(sp.clone()).await.unwrap();
    b.drop_collection(c).await.unwrap();
    b.ensure_collection(sp.clone()).await.unwrap();
    b.upsert(c, pts(10..12)).await.unwrap();
    assert!(matches!(
        a.finish_compaction(job.build()).await,
        Err(NuqtaError::IncarnationChanged(_))
    ));
    // The handle reloaded the new incarnation.
    assert_eq!(all_ids(&a, c).await, vec![10, 11]);
}

#[tokio::test]
async fn snapshots_disabled_prune_after_compaction() {
    let log = MemPointLog::new();
    let cfg = HnswStoreConfig {
        snapshot: SnapshotConfig {
            enabled: false,
            ..SnapshotConfig::default()
        },
        ..HnswStoreConfig::default()
    };
    let (s, _) = open_with(log.clone(), cfg).await;
    let sp = spec("nosnap");
    let c = &sp.name;
    s.ensure_collection(sp.clone()).await.unwrap();
    s.upsert(c, pts(0..4)).await.unwrap();
    s.delete(c, &[PointId::from_u128(1)]).await.unwrap();
    let report = s
        .finish_compaction(s.prepare_compaction(c).unwrap().build())
        .await
        .unwrap();
    assert!(report.snapshot.is_none());
    assert_eq!(
        log.get_collection(c).await.unwrap().unwrap().replay_floor,
        Lsn(5)
    );
    assert!(!s.maintenance_status(c).unwrap().needs_snapshot);
}

#[tokio::test]
async fn query_with_trace_reports_the_route() {
    let s = open(MemPointLog::new()).await;
    let sp = spec("trace");
    s.ensure_collection(sp.clone()).await.unwrap();
    s.upsert(&sp.name, pts(0..5)).await.unwrap();
    let (r, t) = s
        .query_with_trace(&sp.name, Query::new(vec![2.0, 1.0, -0.5], 2))
        .await
        .unwrap();
    assert_eq!(r[0].id, PointId::from_u128(2));
    assert_eq!((t.allowed, t.n_slots), (5, 5));
    assert!(matches!(t.path, PlanPath::Exact(_)));
    assert!(matches!(
        s.query_with_trace(&sp.name, Query::new(vec![1.0], 1)).await,
        Err(NuqtaError::DimensionMismatch { .. })
    ));
    assert!(matches!(
        s.count(
            &sp.name,
            Some(&Filter {
                min_should: Some(1),
                ..Filter::default()
            })
        )
        .await,
        Err(NuqtaError::InvalidFilter(_))
    ));
    let _ = Quantization::F32;
}

mod hooks;
mod slow;
