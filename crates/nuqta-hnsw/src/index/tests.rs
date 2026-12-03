//! Index-level tests: heuristic selection, ACORN order, planner routing, fallbacks, tombstone navigation, entry
//! resets, determinism, snapshots, capacity and the recall smoke of spec 02 §22.

use nuqta_core::rng::SplitMix64;
use nuqta_core::{
    CollectionName, Condition, HnswParams, KeyIndex, KeyIndexKind, Metric, PayloadValue, PointOp,
    Scalar, validate,
};

use super::*;
use crate::config::PlannerConfig;
use crate::graph::{acorn_neighbours, select};
use crate::snapshot;

fn spec(dim: u32, metric: Metric, index: IndexKind, quantization: Quantization) -> CollectionSpec {
    CollectionSpec {
        quantization,
        indexed_keys: vec![KeyIndex {
            key: "b".into(),
            kind: KeyIndexKind::Integer,
        }],
        ..CollectionSpec::new(CollectionName::parse("t").unwrap(), dim, metric, index)
    }
}

fn hnsw(m: u16, ef: u16) -> IndexKind {
    IndexKind::Hnsw(HnswParams {
        m,
        ef_construction: ef,
        seed: 42,
        max_level: 16,
    })
}

fn pt(n: u128, v: Vec<f32>, bucket: i64) -> Point {
    let payload: Payload = [("b".to_owned(), PayloadValue::Int(bucket))]
        .into_iter()
        .collect();
    Point {
        id: PointId::from_u128(n),
        vector: Vector(v),
        payload,
    }
}

/// Applies upserts (stored form computed for Cosine) with consecutive lsns.
fn apply_all(ix: &mut CollectionIndex, pts: Vec<Point>) {
    let pts = validate::points(&ix.spec.clone(), pts, 4096).unwrap();
    for p in pts {
        let lsn = Lsn(ix.applied_lsn.0 + 1);
        ix.apply(lsn, &PointOp::Upsert(p)).unwrap();
    }
}

fn delete(ix: &mut CollectionIndex, n: u128) -> bool {
    let lsn = Lsn(ix.applied_lsn.0 + 1);
    ix.apply(lsn, &PointOp::Delete(PointId::from_u128(n)))
        .unwrap()
}

fn random_points(seed: u64, n: u128, dim: usize) -> Vec<Point> {
    let mut g = SplitMix64::new(seed);
    (0..n)
        .map(|i| {
            let v = (0..dim).map(|_| g.next_f32() * 2.0 - 1.0).collect();
            pt(i, v, i64::try_from(i % 100).unwrap_or(0))
        })
        .collect()
}

fn graph_cfg() -> HnswStoreConfig {
    HnswStoreConfig {
        planner: PlannerConfig {
            exact_max_allowed: 0,
            exact_max_ratio: 0.0,
            ..PlannerConfig::default()
        },
        ..HnswStoreConfig::default()
    }
}

fn query(
    ix: &CollectionIndex,
    v: Vec<f32>,
    k: u32,
    filter: Option<Filter>,
    cfg: &HnswStoreConfig,
) -> (Vec<ScoredPoint>, PlanTrace) {
    let q = validate::query(
        &ix.spec,
        Query {
            filter,
            ..Query::new(v, k)
        },
    )
    .unwrap();
    ix.query(&q, cfg)
}

fn exact(ix: &CollectionIndex, v: Vec<f32>, k: u32, filter: Option<Filter>) -> Vec<ScoredPoint> {
    let cfg = HnswStoreConfig {
        planner: PlannerConfig {
            mode: PlannerMode::ForceExact,
            ..PlannerConfig::default()
        },
        ..HnswStoreConfig::default()
    };
    query(ix, v, k, filter, &cfg).0
}

fn ids(r: &[ScoredPoint]) -> Vec<u128> {
    r.iter().map(|p| p.id.as_u128()).collect()
}

fn bucket_below(n: i64) -> Filter {
    Filter {
        must: vec![Condition::RangeI64 {
            key: "b".into(),
            gt: None,
            gte: None,
            lt: Some(n),
            lte: None,
        }],
        ..Filter::default()
    }
}

#[test]
fn heuristic_selection_on_a_2d_fixture() {
    let mut a = VectorArena::new(2, Metric::Euclidean, Quantization::F32);
    for v in [[0.0f32, 0.0], [1.0, 0.0], [1.2, 0.1], [0.0, 1.5]] {
        a.push(&v);
    }
    // Candidates of base 0 sorted by squared distance: 1 (1.0), 2 (1.45), 3 (2.25). Slot 2 is closer to slot 1
    // than to the base, so the heuristic skips it and keeps it only to fill up.
    let p0 = a.probe_slot(0);
    let mut c: Vec<Cand> = [1u32, 2, 3]
        .iter()
        .map(|&s| Cand {
            d: a.fine(&p0, s),
            s,
        })
        .collect();
    c.sort();
    assert_eq!(c.iter().map(|x| x.s).collect::<Vec<_>>(), vec![1, 2, 3]);
    assert_eq!(select(&a, &c, 2), vec![1, 3]);
    assert_eq!(select(&a, &c, 3), vec![1, 3, 2]);
    assert_eq!(select(&a, &c, 1), vec![1]);
}

#[test]
fn acorn_neighbour_order_and_cap() {
    let mut g = Graph::new(2, 4);
    for s in 0..6 {
        g.add_slot(s, 0);
    }
    g.set_neighbours(0, 0, &[1, 2, 3]);
    g.set_neighbours(1, 0, &[4, 2]);
    g.set_neighbours(3, 0, &[5, 4]);
    let allowed: RoaringBitmap = [2u32, 4, 5].into_iter().collect();
    assert_eq!(acorn_neighbours(&g, 0, &allowed), vec![2, 4, 5]);
    let mut small = Graph::new(1, 1);
    for s in 0..6 {
        small.add_slot(s, 0);
    }
    small.set_neighbours(0, 0, &[1, 2]);
    small.set_neighbours(1, 0, &[4, 5]);
    assert_eq!(
        acorn_neighbours(&small, 0, &allowed),
        vec![2, 4],
        "capped at m0 = 2"
    );
    assert!(acorn_neighbours(&small, 3, &allowed).is_empty());
}

#[test]
fn planner_routing_table() {
    let mut ix = CollectionIndex::new(
        spec(4, Metric::Euclidean, hnsw(8, 32), Quantization::F32),
        1,
    );
    apply_all(&mut ix, random_points(1, 60, 4));
    let v = vec![0.1, 0.2, 0.3, 0.4];
    let default = HnswStoreConfig::default();
    let path = |cfg: &HnswStoreConfig, k: u32, f: Option<Filter>, exact_q: bool| {
        let q = validate::query(
            &ix.spec,
            Query {
                filter: f,
                exact: exact_q,
                ..Query::new(v.clone(), k)
            },
        )
        .unwrap();
        ix.query(&q, cfg).1
    };
    // Step 1: nothing allowed.
    let none = Filter {
        must: vec![Condition::HasKey { key: "zzz".into() }],
        ..Filter::default()
    };
    assert_eq!(path(&default, 3, Some(none), false).path, PlanPath::Empty);
    // Step 2, each reason.
    assert_eq!(
        path(&default, 3, None, true).path,
        PlanPath::Exact(ExactReason::QueryExact)
    );
    let force = HnswStoreConfig {
        planner: PlannerConfig {
            mode: PlannerMode::ForceExact,
            ..PlannerConfig::default()
        },
        ..default
    };
    assert_eq!(
        path(&force, 3, None, false).path,
        PlanPath::Exact(ExactReason::ForceExact)
    );
    assert_eq!(
        path(&default, 3, None, false).path,
        PlanPath::Exact(ExactReason::SmallAllowed),
        "60 ≤ 1000: exact below the threshold"
    );
    let low = HnswStoreConfig {
        planner: PlannerConfig {
            exact_max_allowed: 0,
            exact_max_ratio: 0.05,
            ..PlannerConfig::default()
        },
        ..default
    };
    // bucket < 2 allows 2 of 60 points (ratio 0.033 < 0.05); k = 1 keeps step 2's size rule out.
    assert_eq!(
        path(&low, 1, Some(bucket_below(2)), false).path,
        PlanPath::Exact(ExactReason::LowRatio)
    );
    // Step 3: graph, navigate or ACORN.
    let g = graph_cfg();
    assert_eq!(
        path(&g, 3, None, false).path,
        PlanPath::Graph(LayerMode::Navigate)
    );
    assert_eq!(
        path(&g, 3, Some(bucket_below(12)), false).path,
        PlanPath::Graph(LayerMode::Acorn),
        "12/60 < 0.30"
    );
    assert_eq!(
        path(&g, 3, Some(bucket_below(40)), false).path,
        PlanPath::Graph(LayerMode::Navigate),
        "40/60 ≥ 0.30"
    );
    let mut exact_ix = CollectionIndex::new(
        spec(4, Metric::Euclidean, IndexKind::Exact, Quantization::F32),
        1,
    );
    apply_all(&mut exact_ix, random_points(1, 10, 4));
    let q = validate::query(&exact_ix.spec, Query::new(v.clone(), 3)).unwrap();
    assert_eq!(
        exact_ix.query(&q, &g).1.path,
        PlanPath::Exact(ExactReason::IndexExact)
    );
    // Results are the same on every route.
    let want = ids(&exact(&ix, v.clone(), 5, Some(bucket_below(40))));
    let (got, _) = query(&ix, v, 5, Some(bucket_below(40)), &g);
    assert_eq!(ids(&got), want);
}

#[test]
fn visited_budget_fallback() {
    let mut ix = CollectionIndex::new(
        spec(4, Metric::Euclidean, hnsw(8, 32), Quantization::F32),
        1,
    );
    apply_all(&mut ix, random_points(2, 200, 4));
    // 4 allowed points (bucket < 2), navigate forced: the budget of |allowed| + 1 = 5 evaluations runs out.
    let cfg = HnswStoreConfig {
        planner: PlannerConfig {
            exact_max_allowed: 0,
            exact_max_ratio: 0.0,
            acorn_below_ratio: 0.0,
            ..PlannerConfig::default()
        },
        ..HnswStoreConfig::default()
    };
    let v = vec![0.5, -0.5, 0.25, 0.0];
    let (got, trace) = query(&ix, v.clone(), 3, Some(bucket_below(2)), &cfg);
    assert_eq!(trace.path, PlanPath::Graph(LayerMode::Navigate));
    assert_eq!(trace.fallback, Some(Fallback::Budget));
    assert_eq!(trace.allowed, 4);
    assert_eq!(ids(&got), ids(&exact(&ix, v, 3, Some(bucket_below(2)))));
}

#[test]
fn fewer_than_k_fallback() {
    let mut ix = CollectionIndex::new(
        spec(4, Metric::Euclidean, hnsw(8, 32), Quantization::F32),
        1,
    );
    apply_all(&mut ix, random_points(3, 60, 4));
    // Cut every edge of the entry point: the graph search returns only the entry.
    let g = ix.graph.as_mut().unwrap();
    let entry = g.entry.unwrap();
    for lc in 0..=g.top_level {
        g.set_neighbours(entry, lc, &[]);
    }
    let v = vec![0.0, 0.0, 0.0, 0.0];
    let (got, trace) = query(&ix, v.clone(), 5, None, &graph_cfg());
    assert_eq!(trace.path, PlanPath::Graph(LayerMode::Navigate));
    assert_eq!(trace.fallback, Some(Fallback::FewerThanK));
    assert_eq!(ids(&got), ids(&exact(&ix, v.clone(), 5, None)));
    // ForceGraph has no fallback: it returns what the graph found.
    let forced = HnswStoreConfig {
        planner: PlannerConfig {
            mode: PlannerMode::ForceGraph,
            ..PlannerConfig::default()
        },
        ..HnswStoreConfig::default()
    };
    let (got, trace) = query(&ix, v, 5, None, &forced);
    assert_eq!((got.len(), trace.fallback), (1, None));
}

/// The point with the single highest level of a fresh graph, if exactly one point has it.
fn single_top(ix: &CollectionIndex) -> Option<u128> {
    let g = ix.graph.as_ref()?;
    let tops: Vec<&SlotMeta> = ix.slots.iter().filter(|m| m.level == g.top_level).collect();
    (tops.len() == 1 && g.top_level > 0).then(|| tops[0].id.as_u128())
}

#[test]
fn tombstoned_points_are_never_returned_and_entry_deletion_navigates() {
    for quant in [
        Quantization::F32,
        Quantization::F16,
        Quantization::Int8 {
            rescore: true,
            oversampling: 2.0,
        },
        Quantization::Int8 {
            rescore: false,
            oversampling: 2.0,
        },
    ] {
        let mut ix = CollectionIndex::new(spec(4, Metric::Cosine, hnsw(4, 16), quant), 1);
        apply_all(&mut ix, random_points(4, 80, 4));
        let entry_id = ix.slots[idx(ix.graph.as_ref().unwrap().entry.unwrap())]
            .id
            .as_u128();
        let mut dead = vec![entry_id];
        dead.extend((0..80).filter(|i| i % 3 == 0));
        for d in &dead {
            delete(&mut ix, *d);
        }
        assert!(
            ix.graph
                .as_ref()
                .unwrap()
                .entry
                .is_some_and(|e| !ix.live.contains(e)),
            "entry stays, tombstoned"
        );
        for (n, cfg) in [graph_cfg(), HnswStoreConfig::default()].iter().enumerate() {
            for t in 0..5 {
                let v = vec![f32::from(u8::try_from(t).unwrap()) - 2.0, 1.0, 0.5, -1.0];
                let (got, trace) = query(&ix, v.clone(), 10, None, cfg);
                assert!(
                    got.iter().all(|p| !dead.contains(&p.id.as_u128())),
                    "{quant:?}: tombstone returned"
                );
                if n == 0 {
                    assert_eq!(trace.path, PlanPath::Graph(LayerMode::Navigate));
                }
                let filtered = query(&ix, v, 10, Some(bucket_below(50)), cfg).0;
                assert!(filtered.iter().all(|p| !dead.contains(&p.id.as_u128())));
            }
        }
        assert_eq!(
            ix.count(None),
            80 - u64::try_from(dead.iter().collect::<std::collections::BTreeSet<_>>().len())
                .unwrap()
        );
    }
}

/// The three entry-point sequences of spec 02 §Tests; each returns the finished index.
fn seq_top_deleted() -> CollectionIndex {
    let mut ix = CollectionIndex::new(
        spec(3, Metric::Euclidean, hnsw(4, 16), Quantization::F32),
        1,
    );
    let pts = random_points(5, 40, 3);
    apply_all(&mut ix, pts);
    let top = single_top(&ix).expect("fixture has a single top-layer node");
    delete(&mut ix, top);
    apply_all(&mut ix, vec![pt(1000, vec![9.0, 9.0, 9.0], 1)]);
    ix
}

fn seq_overwrite_only() -> CollectionIndex {
    let mut ix = CollectionIndex::new(
        spec(3, Metric::Euclidean, hnsw(4, 16), Quantization::F32),
        1,
    );
    apply_all(&mut ix, vec![pt(1, vec![1.0, 0.0, 0.0], 1)]);
    apply_all(&mut ix, vec![pt(1, vec![0.0, 1.0, 0.0], 1)]);
    apply_all(&mut ix, vec![pt(2, vec![0.0, 1.0, 1.0], 1)]);
    ix
}

fn seq_delete_all_then_insert() -> CollectionIndex {
    let mut ix = CollectionIndex::new(
        spec(3, Metric::Euclidean, hnsw(4, 16), Quantization::F32),
        1,
    );
    apply_all(&mut ix, random_points(6, 20, 3));
    for i in 0..20 {
        delete(&mut ix, i);
    }
    apply_all(
        &mut ix,
        vec![
            pt(500, vec![0.5, 0.5, 0.5], 1),
            pt(501, vec![0.6, 0.5, 0.5], 1),
        ],
    );
    ix
}

#[test]
fn insert_after_single_top_node_deleted_is_reachable() {
    let ix = seq_top_deleted();
    let (got, trace) = query(&ix, vec![9.0, 9.0, 9.0], 1, None, &graph_cfg());
    assert_eq!(ids(&got), vec![1000]);
    assert_eq!(
        (trace.path, trace.fallback),
        (PlanPath::Graph(LayerMode::Navigate), None)
    );
}

#[test]
fn overwrite_of_the_only_point_becomes_the_entry() {
    let ix = seq_overwrite_only();
    let g = ix.graph.as_ref().unwrap();
    assert_eq!(ix.slots.len(), 3);
    assert_eq!(ix.tombstones, 1);
    assert_eq!(
        g.entry,
        Some(1),
        "the new slot of the overwritten point is the entry"
    );
    assert!(
        g.neighbours(2, 0).contains(&1) && g.neighbours(1, 0).contains(&2),
        "the next insert links to it"
    );
    let (got, trace) = query(&ix, vec![0.0, 1.0, 0.0], 2, None, &graph_cfg());
    assert_eq!(ids(&got), vec![1, 2]);
    assert_eq!(trace.fallback, None);
}

#[test]
fn delete_all_then_insert_resets_the_entry() {
    let ix = seq_delete_all_then_insert();
    let g = ix.graph.as_ref().unwrap();
    assert_eq!(
        g.entry,
        Some(20),
        "entry reset to the first slot inserted into an empty live set"
    );
    // k = 1: with two live points, k = 2 would take the exact route (|allowed| ≤ k_eff).
    let (got, trace) = query(&ix, vec![0.6, 0.5, 0.5], 1, None, &graph_cfg());
    assert_eq!(ids(&got), vec![501]);
    assert_eq!(
        (trace.path, trace.fallback),
        (PlanPath::Graph(LayerMode::Navigate), None)
    );
}

#[test]
fn entry_sequences_are_deterministic() {
    for build in [
        seq_top_deleted as fn() -> CollectionIndex,
        seq_overwrite_only,
        seq_delete_all_then_insert,
    ] {
        assert_eq!(snapshot::encode(&build()), snapshot::encode(&build()));
    }
}

#[test]
fn same_seed_and_order_give_identical_graphs() {
    let build = |seed: u64| {
        let params = HnswParams {
            m: 6,
            ef_construction: 24,
            seed,
            max_level: 16,
        };
        let mut ix = CollectionIndex::new(
            spec(8, Metric::Dot, IndexKind::Hnsw(params), Quantization::F32),
            1,
        );
        apply_all(&mut ix, random_points(7, 150, 8));
        for i in (0..150).step_by(7) {
            delete(&mut ix, i);
        }
        apply_all(&mut ix, random_points(8, 20, 8));
        ix
    };
    let (a, b) = (build(42), build(42));
    assert_eq!(snapshot::encode(&a), snapshot::encode(&b));
    assert_eq!(
        a.graph.as_ref().unwrap().layer0,
        b.graph.as_ref().unwrap().layer0
    );
    // A different seed changes the levels.
    let c = build(43);
    assert_ne!(
        a.slots.iter().map(|m| m.level).collect::<Vec<_>>(),
        c.slots.iter().map(|m| m.level).collect::<Vec<_>>()
    );
}

#[test]
fn payload_only_update_keeps_slot_and_overwrite_tombstones() {
    let mut ix = CollectionIndex::new(spec(2, Metric::Dot, hnsw(4, 8), Quantization::F32), 1);
    apply_all(&mut ix, vec![pt(1, vec![1.0, 2.0], 5)]);
    apply_all(&mut ix, vec![pt(1, vec![1.0, 2.0], 6)]);
    assert_eq!((ix.slots.len(), ix.tombstones), (1, 0));
    assert_eq!(ix.slots[0].lsn, Lsn(2));
    assert_eq!(ix.count(Some(&bucket_below(6))), 0, "old posting removed");
    apply_all(&mut ix, vec![pt(1, vec![2.0, 1.0], 6)]);
    assert_eq!((ix.slots.len(), ix.tombstones), (2, 1));
    assert!(!ix.live.contains(0) && ix.live.contains(1));
    assert_eq!(ix.slots[0].payload, None);
    assert!(
        !delete(&mut ix, 99),
        "deleting a non-live id changes nothing"
    );
    assert_eq!(ix.applied_lsn, Lsn(4));
    // An op at or below applied_lsn is skipped.
    assert!(
        !ix.apply(Lsn(2), &PointOp::Delete(PointId::from_u128(1)))
            .unwrap()
    );
    assert_eq!(ix.count(None), 1);
}

#[test]
fn capacity_limit() {
    let mut ix = CollectionIndex::new(spec(2, Metric::Dot, IndexKind::Exact, Quantization::F32), 1);
    ix.slot_limit = 2;
    apply_all(
        &mut ix,
        vec![pt(1, vec![1.0, 0.0], 1), pt(2, vec![0.0, 1.0], 1)],
    );
    let p = validate::points(&ix.spec.clone(), vec![pt(3, vec![1.0, 1.0], 1)], 10)
        .unwrap()
        .remove(0);
    assert!(matches!(
        ix.apply(Lsn(3), &PointOp::Upsert(p)),
        Err(NuqtaError::CapacityExceeded("slots"))
    ));
    let p1 = validate::points(&ix.spec.clone(), vec![pt(1, vec![2.0, 2.0], 1)], 10)
        .unwrap()
        .remove(0);
    assert!(matches!(
        ix.apply(Lsn(3), &PointOp::Upsert(p1)),
        Err(NuqtaError::CapacityExceeded("slots"))
    ));
    assert!(matches!(
        ix.check_capacity(1),
        Err(NuqtaError::CapacityExceeded("slots"))
    ));
    assert!(ix.check_capacity(0).is_ok());
    assert_eq!(ix.applied_lsn, Lsn(2));
}

#[test]
fn k_eff_follows_oversampling() {
    assert_eq!(k_eff(10, Quantization::F32), 10);
    assert_eq!(
        k_eff(
            10,
            Quantization::Int8 {
                rescore: false,
                oversampling: 2.0
            }
        ),
        10
    );
    assert_eq!(
        k_eff(
            10,
            Quantization::Int8 {
                rescore: true,
                oversampling: 2.0
            }
        ),
        20
    );
    assert_eq!(
        k_eff(
            3,
            Quantization::Int8 {
                rescore: true,
                oversampling: 1.5
            }
        ),
        5
    );
    assert_eq!(
        k_eff(
            1000,
            Quantization::Int8 {
                rescore: true,
                oversampling: 8.0
            }
        ),
        8000
    );
}

#[test]
fn quantized_graph_queries_rescore_exactly() {
    for quant in [
        Quantization::F16,
        Quantization::Int8 {
            rescore: true,
            oversampling: 2.0,
        },
        Quantization::Int8 {
            rescore: false,
            oversampling: 1.0,
        },
    ] {
        for metric in [Metric::Cosine, Metric::Dot, Metric::Euclidean] {
            let mut ix = CollectionIndex::new(spec(6, metric, hnsw(6, 24), quant), 1);
            apply_all(&mut ix, random_points(9, 120, 6));
            let v = vec![0.3, -0.1, 0.8, 0.2, -0.5, 0.1];
            let (got, trace) = query(&ix, v.clone(), 5, None, &graph_cfg());
            assert_eq!(trace.path, PlanPath::Graph(LayerMode::Navigate));
            assert_eq!(got.len(), 5);
            assert!(got.iter().all(|p| p.score.is_finite()));
            assert!(got.windows(2).all(|w| w[0].score >= w[1].score));
            let want = exact(&ix, v, 5, None);
            if matches!(quant, Quantization::Int8 { rescore: true, .. }) {
                // Rescored candidates carry exact f32 scores.
                for p in &got {
                    if let Some(w) = want.iter().find(|w| w.id == p.id) {
                        assert_eq!(p.score.to_bits(), w.score.to_bits(), "{metric:?}");
                    }
                }
            }
            let overlap = got
                .iter()
                .filter(|p| want.iter().any(|w| w.id == p.id))
                .count();
            assert!(overlap >= 4, "{quant:?} {metric:?}: overlap {overlap}");
        }
    }
}

#[test]
fn snapshot_roundtrip_is_bit_identical() {
    for quant in [
        Quantization::F32,
        Quantization::F16,
        Quantization::Int8 {
            rescore: true,
            oversampling: 2.0,
        },
        Quantization::Int8 {
            rescore: false,
            oversampling: 2.0,
        },
    ] {
        for index in [hnsw(5, 20), IndexKind::Exact] {
            let mut ix = CollectionIndex::new(spec(5, Metric::Euclidean, index, quant), 9);
            apply_all(&mut ix, random_points(10, 60, 5));
            for i in (0..60).step_by(4) {
                delete(&mut ix, i);
            }
            let blob = snapshot::encode(&ix);
            let back = snapshot::decode(&blob, &ix.spec, ix.applied_lsn, 9).unwrap();
            assert_eq!(snapshot::encode(&back), blob);
            assert_eq!(
                (back.applied_lsn, back.tombstones, back.incarnation),
                (ix.applied_lsn, ix.tombstones, 9)
            );
            for t in 0..4 {
                let v = vec![
                    f32::from(u8::try_from(t).unwrap()) * 0.3,
                    0.1,
                    -0.2,
                    0.5,
                    0.0,
                ];
                for cfg in [graph_cfg(), HnswStoreConfig::default()] {
                    let a = query(&ix, v.clone(), 7, Some(bucket_below(80)), &cfg).0;
                    let b = query(&back, v.clone(), 7, Some(bucket_below(80)), &cfg).0;
                    assert_eq!(a, b);
                    assert_eq!(
                        a.iter().map(|p| p.score.to_bits()).collect::<Vec<_>>(),
                        b.iter().map(|p| p.score.to_bits()).collect::<Vec<_>>()
                    );
                }
            }
        }
    }
}

fn resign(mut body: Vec<u8>) -> Vec<u8> {
    use sha2::{Digest, Sha256};
    body.truncate(body.len() - 32);
    let d: [u8; 32] = Sha256::digest(&body).into();
    body.extend_from_slice(&d);
    body
}

#[test]
fn corrupt_snapshots_are_rejected_with_reasons() {
    let mut ix = CollectionIndex::new(spec(3, Metric::Dot, hnsw(4, 8), Quantization::F32), 1);
    apply_all(&mut ix, random_points(11, 30, 3));
    let good = snapshot::encode(&ix);
    let head = ix.applied_lsn;
    let s = ix.spec.clone();
    let reason = |b: &[u8]| snapshot::decode(b, &s, head, 1).err();
    assert_eq!(reason(&good), None);
    assert_eq!(reason(&good[..20]), Some("too short"));
    let mut flipped = good.clone();
    flipped[100] ^= 1;
    assert_eq!(reason(&flipped), Some("digest"));
    assert_eq!(reason(&good[..good.len() - 1]), Some("digest"));
    let mut magic = good.clone();
    magic[0] = b'X';
    assert_eq!(reason(&magic), Some("magic"));
    let mut future = good.clone();
    future[8] = 2;
    assert_eq!(reason(&future), Some("format"));
    let other = CollectionSpec {
        metric: Metric::Euclidean,
        ..s.clone()
    };
    assert_eq!(snapshot::decode(&good, &other, head, 1).err(), Some("spec"));
    assert_eq!(
        snapshot::decode(&good, &s, Lsn(head.0 - 1), 1).err(),
        Some("lsn above head")
    );
    // Re-signed bodies with inconsistent contents.
    let mut trailing = good.clone();
    trailing.insert(good.len() - 32, 0);
    assert_eq!(reason(&resign(trailing)), Some("counts"));
    let mut short = good.clone();
    short.remove(good.len() - 33);
    assert!(reason(&resign(short)).is_some());
    // A neighbour slot out of range: the first layer-0 list starts right after the slots and the f32 vectors.
    let n = ix.slots.len();
    let header_len = usize::try_from(u32::from_le_bytes(good[10..14].try_into().unwrap())).unwrap();
    // The header ends with kernel_flags: bit 0 = this build's simd-wide (§15).
    assert_eq!(
        good[14 + header_len - 1],
        u8::from(nuqta_core::kernels::SIMD_WIDE)
    );
    let graph_at = 14 + header_len + n * 26 + n * 3 * 4;
    let len0 = u16::from_le_bytes([good[graph_at], good[graph_at + 1]]);
    assert!(len0 > 0);
    let mut bad_nb = good.clone();
    bad_nb[graph_at + 2..graph_at + 6].copy_from_slice(&9999u32.to_le_bytes());
    assert_eq!(reason(&resign(bad_nb)), Some("neighbour"));
    // A slot flag other than 0/1.
    let mut bad_flag = good.clone();
    bad_flag[14 + header_len + 25] = 7;
    assert_eq!(reason(&resign(bad_flag)), Some("counts"));
}

#[test]
fn graph_path_cuts_boundary_ties_by_id() {
    // Six identical vectors at the query, inserted in descending id order (so slot order is the reverse of id
    // order), among 20 distant points. k = 3 on the graph path must return the three smallest ids (§6.4).
    let mut ix = CollectionIndex::new(
        spec(2, Metric::Euclidean, hnsw(4, 16), Quantization::F32),
        1,
    );
    let mut pts: Vec<Point> = (0..20u128)
        .map(|i| {
            let x = 10.0 + f32::from(u16::try_from(i).unwrap());
            pt(100 + i, vec![x, -x], 1)
        })
        .collect();
    pts.extend((0..6u128).rev().map(|i| pt(i, vec![0.5, 0.5], 1)));
    apply_all(&mut ix, pts);
    let forced = HnswStoreConfig {
        planner: PlannerConfig {
            mode: PlannerMode::ForceGraph,
            ..PlannerConfig::default()
        },
        ..HnswStoreConfig::default()
    };
    let (got, trace) = query(&ix, vec![0.5, 0.5], 3, None, &forced);
    assert!(matches!(trace.path, PlanPath::Graph(_)));
    assert_eq!(ids(&got), vec![0, 1, 2]);
}

#[tokio::test]
async fn recall_smoke_300_by_32() {
    // Spec 02 §22 fast-tier smoke: N = 300, d = 32, Cosine F32, F0 and F1, recall@10 ≥ 0.90; the truth comes from
    // `ExactStore` (spec 11 §3.5, §22 step 7), with §22's tie tolerance on its exact f32 scores.
    use std::collections::BTreeMap;

    use nuqta_core::{ExactStore, VectorStore};

    let data = nuqta_core::testkit::clustered(0x5EED_0001, 300, 32, 16, 0.15, false);
    let sp = spec(32, Metric::Cosine, hnsw(16, 100), Quantization::F32);
    let mut ix = CollectionIndex::new(sp.clone(), 1);
    let pts: Vec<Point> = data
        .iter()
        .enumerate()
        .map(|(i, (id, v, _))| {
            let payload: Payload = [(
                "b".to_owned(),
                PayloadValue::Int(i64::try_from(i % 100).unwrap()),
            )]
            .into_iter()
            .collect();
            Point {
                id: *id,
                vector: Vector(v.clone()),
                payload,
            }
        })
        .collect();
    let oracle = ExactStore::new();
    oracle.ensure_collection(sp.clone()).await.unwrap();
    oracle.upsert(&sp.name, pts.clone()).await.unwrap();
    apply_all(&mut ix, pts);
    let queries = nuqta_core::testkit::clustered(0x5EED_0002, 20, 32, 16, 0.15, false);
    let forced = HnswStoreConfig {
        planner: PlannerConfig {
            mode: PlannerMode::ForceGraph,
            ..PlannerConfig::default()
        },
        ..HnswStoreConfig::default()
    };
    for filter in [None, Some(bucket_below(50))] {
        let mut hits = 0usize;
        let mut total = 0usize;
        for (_, v, _) in &queries {
            // Every allowed point with its exact score (k = 1000 ≥ 300), best first.
            let all = oracle
                .query(
                    &sp.name,
                    Query {
                        filter: filter.clone(),
                        ..Query::new(v.clone(), 1000)
                    },
                )
                .await
                .unwrap();
            let exact_score: BTreeMap<PointId, f32> = all.iter().map(|p| (p.id, p.score)).collect();
            let truth = &all[..all.len().min(10)];
            let tenth = truth.last().map_or(f32::NEG_INFINITY, |p| p.score);
            let (got, trace) = query(&ix, v.clone(), 10, filter.clone(), &forced);
            assert!(
                matches!(trace.path, PlanPath::Graph(_)) && trace.fallback.is_none(),
                "ForceGraph measures the graph"
            );
            hits += got
                .iter()
                .filter(|p| {
                    truth.iter().any(|t| t.id == p.id)
                        || exact_score.get(&p.id).is_some_and(|s| *s >= tenth - 1e-6)
                })
                .count();
            total += truth.len();
        }
        #[allow(clippy::cast_precision_loss)]
        let recall = hits as f64 / total as f64;
        assert!(recall >= 0.90, "recall {recall} with filter {filter:?}");
    }
}

#[test]
fn scroll_and_count_use_the_live_set() {
    let mut ix = CollectionIndex::new(spec(2, Metric::Dot, IndexKind::Exact, Quantization::F32), 1);
    apply_all(
        &mut ix,
        (0..10)
            .map(|i| pt(i, vec![1.0, 0.0], i64::try_from(i).unwrap()))
            .collect(),
    );
    delete(&mut ix, 3);
    let page = ix.scroll(
        Some(&bucket_below(6)),
        Some(PointId::from_u128(1)),
        2,
        ReadOptions::NONE,
    );
    assert_eq!(
        page.points
            .iter()
            .map(|p| p.id.as_u128())
            .collect::<Vec<_>>(),
        vec![2, 4]
    );
    assert_eq!(page.next, Some(PointId::from_u128(4)));
    let last = ix.scroll(None, Some(PointId::from_u128(8)), 5, ReadOptions::ALL);
    assert_eq!((last.points.len(), last.next), (1, None));
    assert_eq!(ix.count(None), 9);
    assert_eq!(ix.count(Some(&bucket_below(6))), 5);
    let r = ix.get(
        &[PointId::from_u128(3), PointId::from_u128(4)],
        ReadOptions::ALL,
    );
    assert!(
        r[0].is_none()
            && r[1]
                .as_ref()
                .is_some_and(|p| p.vector.is_some() && p.payload.is_some())
    );
    let f = Filter {
        must: vec![Condition::Eq {
            key: "b".into(),
            value: Scalar::Int(4),
        }],
        ..Filter::default()
    };
    assert_eq!(ix.count(Some(&f)), 1);
}

#[test]
fn compaction_copy_keeps_live_points_in_lsn_order() {
    let mut ix = CollectionIndex::new(
        spec(3, Metric::Euclidean, hnsw(4, 16), Quantization::F32),
        1,
    );
    apply_all(&mut ix, random_points(12, 30, 3));
    for i in 0..30 {
        if i % 2 == 0 {
            delete(&mut ix, i);
        }
    }
    apply_all(&mut ix, vec![pt(1, vec![5.0, 5.0, 5.0], 1)]); // overwrite: moves to the end
    let mut copy = ix.live_copy();
    assert_eq!(copy.slots.len(), 15);
    assert_eq!(copy.slots.last().unwrap().id, PointId::from_u128(1));
    assert!(copy.slots.windows(2).all(|w| w[0].lsn < w[1].lsn));
    assert!(
        copy.live.is_empty(),
        "edges and liveness come with build_graph"
    );
    copy.build_graph();
    assert_eq!(copy.live.len(), 15);
    assert_eq!(copy.tombstones, 0);
    let v = vec![0.0, 0.1, 0.2];
    assert_eq!(
        ids(&exact(&copy, v.clone(), 15, None)),
        ids(&exact(&ix, v.clone(), 15, None))
    );
    assert_eq!(
        ids(&query(&copy, v.clone(), 5, None, &graph_cfg()).0),
        ids(&exact(&ix, v, 5, None))
    );
}
