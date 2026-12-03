//! Slow tier (spec 02 §Tests): a 5,000-op random differential of `HnswStore` against `ExactStore` with compaction,
//! snapshots and reopen interleaved, and crash-point fuzzing with `MemPointLog`'s fault hook at every append.

use std::collections::BTreeSet;

use nuqta_core::rng::SplitMix64;
use nuqta_core::{Condition, Filter, KeyIndex, KeyIndexKind, Scalar};

use super::*;

/// The ids the random ops draw from, per collection.
const IDS: u64 = 160;
const DIM: usize = 8;

fn coll(metric: Metric, quantization: Quantization) -> CollectionSpec {
    let p = HnswParams {
        m: 8,
        ef_construction: 32,
        seed: 11,
        max_level: 16,
    };
    let tag = match (metric, quantization) {
        (Metric::Cosine, _) => "cos",
        (Metric::Dot, _) => "dot",
        (Metric::Euclidean, Quantization::F32) => "l2",
        (Metric::Euclidean, _) => "l2-int8",
    };
    CollectionSpec {
        quantization,
        indexed_keys: vec![KeyIndex {
            key: "g".into(),
            kind: KeyIndexKind::Integer,
        }],
        ..CollectionSpec::new(name(&format!("diff-{tag}")), 8, metric, IndexKind::Hnsw(p))
    }
}

/// One random op: an upsert of 1–8 distinct ids or a delete of 1–4 ids.
fn random_op(g: &mut SplitMix64) -> Result<Vec<Point>, Vec<PointId>> {
    if g.below(10) < 7 {
        let mut used = BTreeSet::new();
        let mut out = Vec::new();
        for _ in 0..1 + g.below(8) {
            let id = u128::from(g.below(IDS));
            if !used.insert(id) {
                continue;
            }
            let v: Vec<f32> = (0..DIM).map(|_| g.next_f32() * 2.0 - 1.0 + 0.01).collect();
            let payload: Payload = [(
                "g".to_owned(),
                PayloadValue::Int(i64::try_from(g.below(4)).unwrap()),
            )]
            .into_iter()
            .collect();
            out.push(Point {
                id: PointId::from_u128(id),
                vector: Vector(v),
                payload,
            });
        }
        Ok(out)
    } else {
        Err((0..1 + g.below(4))
            .map(|_| PointId::from_u128(u128::from(g.below(IDS))))
            .collect())
    }
}

async fn apply(s: &dyn VectorStore, c: &CollectionName, op: Result<Vec<Point>, Vec<PointId>>) {
    match op {
        Ok(points) => s.upsert(c, points).await.unwrap(),
        Err(ids) => {
            s.delete(c, &ids).await.unwrap();
        }
    }
}

/// get, count and scroll equal; exact queries equal in ids and within 1e-5 in score; graph queries return live
/// points only, each with its exact score (rescored or f32 storage).
async fn assert_same(
    s: &HnswStore<MemPointLog>,
    oracle: &ExactStore,
    c: &CollectionName,
    at: usize,
) {
    let every: Vec<PointId> = (0..u128::from(IDS)).map(PointId::from_u128).collect();
    assert_eq!(
        s.get(c, &every, ReadOptions::ALL).await.unwrap(),
        oracle.get(c, &every, ReadOptions::ALL).await.unwrap(),
        "get after op {at}"
    );
    let f = Filter {
        must: vec![Condition::Eq {
            key: "g".into(),
            value: Scalar::Int(1),
        }],
        ..Filter::default()
    };
    for filter in [None, Some(f)] {
        assert_eq!(
            s.count(c, filter.as_ref()).await.unwrap(),
            oracle.count(c, filter.as_ref()).await.unwrap(),
            "count after op {at}"
        );
        assert_eq!(
            s.scroll(c, filter.as_ref(), None, 1000, ReadOptions::ALL)
                .await
                .unwrap(),
            oracle
                .scroll(c, filter.as_ref(), None, 1000, ReadOptions::ALL)
                .await
                .unwrap(),
            "scroll after op {at}"
        );
        let v: Vec<f32> = (0..DIM)
            .map(|i| if i % 2 == 0 { 0.4 } else { -0.3 })
            .collect();
        let exact = Query {
            filter: filter.clone(),
            exact: true,
            ..Query::new(v.clone(), 10)
        };
        let a = s.query(c, exact.clone()).await.unwrap();
        let b = oracle.query(c, exact).await.unwrap();
        assert_eq!(
            a.iter().map(|p| p.id).collect::<Vec<_>>(),
            b.iter().map(|p| p.id).collect::<Vec<_>>(),
            "exact query ids after op {at}"
        );
        assert!(
            a.iter()
                .zip(&b)
                .all(|(x, y)| (x.score - y.score).abs() <= 1e-5),
            "exact query scores after op {at}"
        );
        let all = oracle
            .query(
                c,
                Query {
                    filter: filter.clone(),
                    ..Query::new(v.clone(), 1000)
                },
            )
            .await
            .unwrap();
        let graph = s
            .query(
                c,
                Query {
                    filter,
                    ..Query::new(v, 10)
                },
            )
            .await
            .unwrap();
        for p in &graph {
            let want = all.iter().find(|t| t.id == p.id);
            assert!(
                want.is_some_and(|t| (t.score - p.score).abs() <= 1e-5),
                "graph result {:?} after op {at} is live with its exact score",
                p.id
            );
        }
    }
}

#[tokio::test]
async fn differential_5000_ops_with_compaction_snapshots_and_reopen() {
    let log = MemPointLog::new();
    // The planner always searches the graph above k (the contract fixtures are small), and snapshots come often.
    let cfg = HnswStoreConfig {
        planner: PlannerConfig {
            exact_max_allowed: 0,
            exact_max_ratio: 0.0,
            ..PlannerConfig::default()
        },
        snapshot: SnapshotConfig {
            every_ops: 300,
            ..SnapshotConfig::default()
        },
        ..HnswStoreConfig::default()
    };
    let specs = [
        coll(Metric::Cosine, Quantization::F32),
        coll(Metric::Dot, Quantization::F32),
        coll(Metric::Euclidean, Quantization::F32),
        coll(
            Metric::Euclidean,
            Quantization::Int8 {
                rescore: true,
                oversampling: 2.0,
            },
        ),
    ];
    let mut s = open_with(log.clone(), cfg).await.0;
    let oracle = ExactStore::new();
    for sp in &specs {
        s.ensure_collection(sp.clone()).await.unwrap();
        oracle.ensure_collection(sp.clone()).await.unwrap();
    }
    let mut g = SplitMix64::new(0x5EED_D1FF);
    for at in 1..=5_000usize {
        let sp = &specs[usize::try_from(g.below(4)).unwrap()];
        let c = &sp.name;
        let op = random_op(&mut g);
        apply(&oracle, c, op.clone()).await;
        apply(&s, c, op).await;
        if s.maintenance_status(c).unwrap().needs_snapshot {
            s.snapshot(c).await.unwrap();
        }
        if at % 700 == 0 {
            // Three-phase compaction with writes between prepare and finish (caught up before the swap).
            let job = s.prepare_compaction(c).unwrap();
            for _ in 0..5 {
                let op = random_op(&mut g);
                apply(&oracle, c, op.clone()).await;
                apply(&s, c, op).await;
            }
            s.finish_compaction(job.build()).await.unwrap();
        }
        if at % 1_250 == 0 {
            drop(s);
            s = open_with(log.clone(), cfg).await.0;
        }
        if at % 250 == 0 {
            for sp in &specs {
                assert_same(&s, &oracle, &sp.name, at).await;
            }
        }
    }
    // A last reopen rebuilds or loads every collection to the same state.
    drop(s);
    let s = open_with(log, cfg).await.0;
    for sp in &specs {
        assert_same(&s, &oracle, &sp.name, 5_000).await;
    }
}

#[tokio::test]
async fn a_failed_append_at_any_point_leaves_the_committed_state() {
    // A seeded sequence of 60 writes; for every position i, the i-th write's append fails. The failed write
    // changes nothing (spec 02 §14.1: durable first), the store keeps serving, and a reopen from the log equals an
    // ExactStore that saw only the committed writes, before and after more writes.
    let sp = coll(Metric::Euclidean, Quantization::F32);
    let c = &sp.name;
    let ops: Vec<_> = {
        let mut g = SplitMix64::new(0xC4A5_0001);
        (0..60).map(|_| random_op(&mut g)).collect()
    };
    let cfg = HnswStoreConfig {
        snapshot: SnapshotConfig {
            every_ops: 16,
            ..SnapshotConfig::default()
        },
        ..HnswStoreConfig::default()
    };
    for crash in 0..ops.len() {
        let log = MemPointLog::new();
        let s = open_with(log.clone(), cfg).await.0;
        let oracle = ExactStore::new();
        s.ensure_collection(sp.clone()).await.unwrap();
        oracle.ensure_collection(sp.clone()).await.unwrap();
        for (i, op) in ops.iter().enumerate() {
            if i == crash {
                log.fail_next(LogOpKind::Append);
                let r = match op.clone() {
                    Ok(points) => s.upsert(c, points).await,
                    Err(ids) => s.delete(c, &ids).await.map(|_| ()),
                };
                assert!(
                    matches!(r, Err(NuqtaError::Storage(_))),
                    "crash {crash}: {r:?}"
                );
                break;
            }
            apply(&oracle, c, op.clone()).await;
            apply(&s, c, op.clone()).await;
            if s.maintenance_status(c).unwrap().needs_snapshot {
                s.snapshot(c).await.unwrap();
            }
        }
        assert_same(&s, &oracle, c, crash).await;
        drop(s);
        let s = open_with(log, cfg).await.0;
        assert_same(&s, &oracle, c, crash).await;
        for op in &ops[..3] {
            apply(&oracle, c, op.clone()).await;
            apply(&s, c, op.clone()).await;
        }
        assert_same(&s, &oracle, c, crash).await;
    }
}
