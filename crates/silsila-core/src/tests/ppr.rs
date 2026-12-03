//! PPR mass and bounds against the power-iteration reference on random graphs (spec 03 fast item 11), PPR
//! behaviour (item 12, including as-of reproducibility, D-03-26), and the slow-tier fixture runs (slow items 2–4).

use std::collections::{BTreeMap, BTreeSet};

use super::support::*;
use crate::Clock;
use crate::arena::Arena;
use crate::testkit::SplitMix64;
use crate::{
    Cardinality, Confidence, Direction, EpochMs, FactObject, FactVersionBody, FactVersionId,
    Interval, NamespaceId, NamespaceRecord, NodeId, NodeKey, NodeRecord, ObjectSelector,
    PprRequest, PredicateDef, Provenance, Recency, Rev, RevisionBatch, RevisionInfo, RevisionKind,
    SilsilaError, TemporalView, TxView, ValidView, ValueType, VersionCause,
};

const PREDS: [&str; 3] = ["a", "b", "c"];

/// A random graph built directly in an arena: rev 1 defines three Multi node predicates and the nodes (the last
/// one never gets an edge), rev 2 inserts edges (self-loops included), rev 3 closes about a fifth of them and adds
/// new ones.
struct RandomGraph {
    arena: Arena,
    nodes: Vec<NodeId>,
}

fn uid(tag: u128, n: usize) -> uuid::Uuid {
    uuid::Uuid::from_u128(tag << 64 | n as u128)
}

fn info(rev: u64) -> RevisionInfo {
    RevisionInfo {
        rev: Rev(rev),
        committed_at_ms: EpochMs(T0 + i64::try_from(rev).unwrap()),
        kind: RevisionKind::Write,
        source_id: "rg".into(),
        idempotency_key: None,
        attributes: BTreeMap::new(),
    }
}

fn random_graph(seed: u64) -> RandomGraph {
    let mut rng = SplitMix64::new(seed);
    let ns = NamespaceId(uid(9, 0));
    let mut arena = Arena::new(NamespaceRecord {
        id: ns,
        name: ns_name("rg"),
        created_at_ms: EpochMs(T0),
        attributes: BTreeMap::new(),
    });
    let n = 2 + rng.index(199);
    let nodes: Vec<NodeId> = (0..n).map(|i| NodeId(uid(1, i))).collect();
    let mut b1 = RevisionBatch::empty(ns, info(1));
    b1.predicates = PREDS
        .iter()
        .map(|p| PredicateDef {
            name: pn(p),
            cardinality: Cardinality::Multi,
            value_type: ValueType::Node { kind: None },
            description: String::new(),
            defined_rev: Rev(1),
        })
        .collect();
    b1.nodes = nodes
        .iter()
        .enumerate()
        .map(|(i, id)| NodeRecord {
            id: *id,
            kind: kind(),
            key: NodeKey::new(format!("k{i}")).unwrap(),
            created_rev: Rev(1),
            redacted_rev: None,
        })
        .collect();
    arena.apply(b1.clone()).unwrap();
    let linked = n - 1; // the last node stays isolated
    let mut next_id = 0usize;
    let mut edge = |rng: &mut SplitMix64, rev: u64, seen: &mut BTreeSet<(usize, usize, usize)>| {
        let s = rng.index(linked.max(1));
        let o = if rng.chance(0.05) {
            s
        } else {
            rng.index(linked.max(1))
        };
        let p = rng.index(3);
        if !seen.insert((s, p, o)) {
            return None;
        }
        next_id += 1;
        let valid = match rng.index(3) {
            0 => Interval::since(EpochMs(0)),
            1 => iv(0, 10),
            _ => Interval::since(EpochMs(5)),
        };
        let confidence = [0.0f32, 0.3, 0.6, 1.0][rng.index(4)];
        Some(FactVersionBody {
            id: FactVersionId(uid(u128::from(rev), next_id)),
            subject: nodes[s],
            predicate: pn(PREDS[p]),
            object: FactObject::Node(nodes[o]),
            valid,
            tx_from: Rev(rev),
            confidence: Confidence::new(confidence).unwrap(),
            evidence_count: 1,
            evidence_at_ms: EpochMs(T0 + i64::try_from(rng.below(1_000)).unwrap()),
            cause: VersionCause::Asserted,
            prior: None,
            provenance: Provenance::new("rg"),
            redaction: None,
        })
    };
    let mut seen = BTreeSet::new();
    let m = rng.index(2 * n + 1);
    let mut b2 = RevisionBatch::empty(ns, info(2));
    b2.inserts = (0..m)
        .filter_map(|_| edge(&mut rng, 2, &mut seen))
        .collect();
    b2.inserts.sort_by_key(|v| v.id);
    arena.apply(b2.clone()).unwrap();
    let mut b3 = RevisionBatch::empty(ns, info(3));
    b3.closes = b2
        .inserts
        .iter()
        .filter(|_| rng.chance(0.2))
        .map(|v| v.id)
        .collect();
    let closed: BTreeSet<FactVersionId> = b3.closes.iter().copied().collect();
    // A closed triple may be inserted again: drop it from `seen` only if it was closed.
    for v in b2.inserts.iter().filter(|v| closed.contains(&v.id)) {
        let s = nodes.iter().position(|x| *x == v.subject).unwrap();
        let o = nodes
            .iter()
            .position(|x| FactObject::Node(*x) == v.object)
            .unwrap();
        let p = PREDS
            .iter()
            .position(|x| *x == v.predicate.as_str())
            .unwrap();
        seen.remove(&(s, p, o));
    }
    b3.inserts = (0..n / 2)
        .filter_map(|_| edge(&mut rng, 3, &mut seen))
        .collect();
    b3.inserts.sort_by_key(|v| v.id);
    arena.apply(b3.clone()).unwrap();
    RandomGraph { arena, nodes }
}

fn random_request(rng: &mut SplitMix64, g: &RandomGraph) -> PprRequest {
    let n = g.nodes.len();
    let mut seeds: Vec<(NodeId, f64)> = (0..1 + rng.index(3))
        .map(|_| (g.nodes[rng.index(n)], 0.5 + rng.unit()))
        .collect();
    if rng.chance(0.3) {
        seeds.push((g.nodes[n - 1], 1.0)); // the isolated node
    }
    if rng.chance(0.2) {
        seeds.push((NodeId(uid(7, 7)), 1.0)); // unknown
    }
    let view = match rng.index(5) {
        0 => TemporalView::valid_at(EpochMs(i64::try_from(rng.below(13)).unwrap())),
        1 => TemporalView::as_of_rev(Rev(2), ValidView::All),
        2 => TemporalView::as_of_rev(Rev(3), ValidView::Overlapping(iv(3, 8))),
        3 => TemporalView {
            tx: TxView::Current,
            valid: ValidView::All,
        },
        _ => TemporalView::as_of_time(EpochMs(T0 + 2), ValidView::At(EpochMs(6))),
    };
    let mut req = PprRequest::new(seeds, view);
    req.alpha = [0.2, 0.3, 0.5, 0.7, 0.85][rng.index(5)];
    req.epsilon = [1e-3, 1e-4, 1e-6][rng.index(3)];
    req.work_cap = if rng.chance(0.3) { 40 } else { 10_000 };
    req.direction = [Direction::Out, Direction::In, Direction::Both][rng.index(3)];
    req.use_confidence = rng.chance(0.5);
    if rng.chance(0.4) {
        req.predicate_weights
            .insert(pn("b"), [0.0, 2.5][rng.index(2)]);
    }
    if rng.chance(0.4) {
        req.recency = Some(Recency {
            now_ms: EpochMs(T0 + 1_000),
            half_life_ms: 300,
            min_factor: [0.0, 0.1, 1.0][rng.index(3)],
        });
    }
    req.max_results = 10_000;
    req
}

/// Spec 03 §7.4 checks of one request on one graph.
fn check_bounds(g: &RandomGraph, req: &PprRequest) {
    let a = &g.arena;
    let res = a.ppr(req).unwrap();
    let reference = a.ppr_reference(req, 1e-14, 20_000).unwrap();
    assert!(reference.converged, "reference did not converge");
    assert_eq!(res.rev, reference.rev);
    if res.scores.is_empty() && res.residual_total == 0.0 {
        assert!(reference.scores.is_empty());
        return;
    }
    assert!(
        (res.mass_settled + res.residual_total - 1.0).abs() <= 1e-9,
        "mass {} + residual {}",
        res.mass_settled,
        res.residual_total
    );
    let pi: BTreeMap<NodeId, f64> = reference.scores.iter().copied().collect();
    let p: BTreeMap<NodeId, f64> = res.scores.iter().copied().collect();
    let support: BTreeSet<NodeId> = pi.keys().chain(p.keys()).copied().collect();
    let get = |m: &BTreeMap<NodeId, f64>, v: &NodeId| m.get(v).copied().unwrap_or(0.0);
    let mut l1 = 0.0;
    for v in &support {
        assert!(get(&p, v) <= get(&pi, v) + 1e-12, "p > pi at {v}");
        l1 += (get(&pi, v) - get(&p, v)).abs();
    }
    assert!(
        (l1 - res.residual_total).abs() <= 1e-9,
        "|pi - p|_1 = {l1}, residual {}",
        res.residual_total
    );
    // Ranking guarantee (with a margin for float rounding).
    let pairs: Vec<(f64, f64)> = support.iter().map(|v| (get(&pi, v), get(&p, v))).collect();
    for (pu, xu) in &pairs {
        for (pw, xw) in &pairs {
            if pu - res.residual_total > pw + 1e-9 {
                assert!(xu > xw, "ranking guarantee");
            }
        }
    }
    let (residuals, truncated) = a.ppr_residuals(req).unwrap();
    assert_eq!(truncated, res.truncated);
    assert!(res.work <= req.work_cap);
    if !truncated {
        for (v, r, thresh) in residuals {
            assert!(r < thresh, "untruncated run left r({v}) = {r} >= {thresh}");
        }
    }
    // With a tiny epsilon and no cap the push converges to the reference.
    if g.nodes.len() <= 80 {
        let mut exact = req.clone();
        exact.epsilon = 1e-12;
        exact.work_cap = u64::MAX;
        let res = a.ppr(&exact).unwrap();
        assert!(!res.truncated);
        let p: BTreeMap<NodeId, f64> = res.scores.iter().copied().collect();
        for v in &support {
            assert!(
                (get(&pi, v) - get(&p, v)).abs() <= 1e-9,
                "exact push at {v}"
            );
        }
    }
}

/// One random graph with two random requests.
fn bounds(seed: u64) {
    let g = random_graph(seed);
    let mut rng = SplitMix64::new(seed ^ 0xabcd);
    for _ in 0..2 {
        let req = random_request(&mut rng, &g);
        check_bounds(&g, &req);
    }
}

/// 24 graphs with two requests each, one graph per test so that each stays inside the per-test budget.
macro_rules! bounds_tests {
    ($($name:ident $seed:literal,)+) => {
        $( #[test] fn $name() { bounds($seed); } )+
    };
}

bounds_tests!(
    ppr_mass_and_bounds_00 0, ppr_mass_and_bounds_01 1, ppr_mass_and_bounds_02 2, ppr_mass_and_bounds_03 3, ppr_mass_and_bounds_04 4, ppr_mass_and_bounds_05 5,
    ppr_mass_and_bounds_06 6, ppr_mass_and_bounds_07 7, ppr_mass_and_bounds_08 8, ppr_mass_and_bounds_09 9, ppr_mass_and_bounds_10 10, ppr_mass_and_bounds_11 11,
    ppr_mass_and_bounds_12 12, ppr_mass_and_bounds_13 13, ppr_mass_and_bounds_14 14, ppr_mass_and_bounds_15 15, ppr_mass_and_bounds_16 16, ppr_mass_and_bounds_17 17,
    ppr_mass_and_bounds_18 18, ppr_mass_and_bounds_19 19, ppr_mass_and_bounds_20 20, ppr_mass_and_bounds_21 21, ppr_mass_and_bounds_22 22, ppr_mass_and_bounds_23 23,
);

/// Rev 1: `link` and `other` (Multi, node) and `label` (literal); a directed chain a → b → c plus an isolated i.
async fn chain() -> (Env, [NodeId; 4]) {
    let e = Env::new().await;
    e.write(vec![
        define("link", Cardinality::Multi, node_type()),
        define("other", Cardinality::Multi, node_type()),
        define("label", Cardinality::Multi, ValueType::Text),
    ])
    .await;
    let (a, b, c, i) = (
        e.node("a").await,
        e.node("b").await,
        e.node("c").await,
        e.node("i").await,
    );
    e.write(vec![
        assert_op(a, "link", value(node_obj(b), "e"), since(0)),
        assert_op(b, "link", value(node_obj(c), "e"), since(0)),
        assert_op(a, "label", value(text_ref("shared"), "e"), since(0)),
        assert_op(c, "label", value(text_ref("shared"), "e"), since(0)),
    ])
    .await;
    (e, [a, b, c, i])
}

fn req(seeds: &[NodeId], direction: Direction) -> PprRequest {
    let mut r = PprRequest::new(
        seeds.iter().map(|s| (*s, 1.0)).collect(),
        TemporalView::valid_at(EpochMs(1)),
    );
    r.direction = direction;
    r.epsilon = 1e-9;
    r
}

fn score(res: &crate::PprResult, n: NodeId) -> f64 {
    res.scores.iter().find(|x| x.0 == n).map_or(0.0, |x| x.1)
}

#[tokio::test]
async fn directions_on_a_chain_and_isolated_seeds() {
    let (e, [a, b, c, i]) = chain().await;
    let out = e.space.ppr(&req(&[a], Direction::Out)).unwrap();
    assert!(score(&out, b) > 0.0 && score(&out, c) > 0.0);
    let inn = e.space.ppr(&req(&[a], Direction::In)).unwrap();
    // a has no in-edges: dangling, so the mass returns to a.
    assert_eq!(inn.scores.len(), 1);
    assert_eq!(inn.scores[0].0, a);
    let back = e.space.ppr(&req(&[c], Direction::In)).unwrap();
    assert!(score(&back, a) > 0.0 && score(&back, b) > 0.0);
    let both = e.space.ppr(&req(&[b], Direction::Both)).unwrap();
    assert!(score(&both, a) > 0.0 && score(&both, c) > 0.0);
    // Literal facts are not edges: "shared" does not connect a and c, and no literal becomes a node.
    let lit_only = e.space.ppr(&req(&[a], Direction::Out)).unwrap();
    let ids: BTreeSet<NodeId> = lit_only.scores.iter().map(|x| x.0).collect();
    assert!(ids.is_subset(&BTreeSet::from([a, b, c])));
    // An isolated seed keeps all settled mass.
    let iso = e.space.ppr(&req(&[i], Direction::Both)).unwrap();
    assert_eq!(iso.scores.len(), 1);
    assert_eq!(iso.scores[0].0, i);
    assert!((iso.mass_settled - iso.scores[0].1).abs() < 1e-15);
    assert!((iso.mass_settled + iso.residual_total - 1.0).abs() < 1e-12);
    assert!(iso.residual_total < 1e-8);
    // Determinism: two calls are bit-identical, and so is a reload.
    let r = req(&[a, c], Direction::Both);
    let first = format!("{:?}", e.space.ppr(&r).unwrap());
    assert_eq!(first, format!("{:?}", e.space.ppr(&r).unwrap()));
    let reloaded = e.twin_graph().space(e.space.id()).await.unwrap();
    assert_eq!(first, format!("{:?}", reloaded.ppr(&r).unwrap()));
    // Engine defaults.
    let d = e
        .space
        .ppr_request(vec![(a, 1.0)], TemporalView::current(EpochMs(1)));
    assert_eq!((d.alpha, d.epsilon, d.work_cap), (0.5, 1e-4, 10_000));
    assert_eq!((d.direction, d.max_results), (Direction::Both, 100));
    assert!(d.use_confidence && d.recency.is_none());
}

#[tokio::test]
async fn work_cap_weights_recency_and_views() {
    let (e, [a, b, c, _]) = chain().await;
    // Work cap: stops early, never examines more than the cap.
    let mut capped = req(&[a], Direction::Both);
    capped.work_cap = 1;
    let r = e.space.ppr(&capped).unwrap();
    assert!(r.truncated && r.work <= 1);
    assert!(r.residual_total > 0.0);
    // Predicate weight 0 excludes the predicate.
    let mut w = req(&[a], Direction::Out);
    w.predicate_weights.insert(pn("link"), 0.0);
    let r = e.space.ppr(&w).unwrap();
    assert_eq!(r.scores.len(), 1);
    assert_eq!(score(&r, b), 0.0);
    // Confidence: next to a → b (confidence 1) an edge a → c of confidence 0.1 gets a tenth of b's share. The
    // cap lets only a's push run, so b and c keep their shares as residual.
    e.write(vec![assert_op(
        a,
        "other",
        value_conf(node_obj(c), "e", 0.1),
        since(0),
    )])
    .await;
    let shares = |r: &PprRequest| {
        let (res, truncated) = e.space.arena().ppr_residuals(r).unwrap();
        assert!(truncated);
        let get = |n: NodeId| res.iter().find(|x| x.0 == n).map_or(0.0, |x| x.1);
        (get(b), get(c))
    };
    let mut one_hop = req(&[a], Direction::Out);
    one_hop.work_cap = 2;
    let (rb, rc) = shares(&one_hop);
    assert!((rc / rb - 0.1).abs() < 1e-6, "{rc} / {rb}");
    one_hop.use_confidence = false;
    let (rb, rc) = shares(&one_hop);
    assert!((rc - rb).abs() < 1e-15);
    // Recency: the newer of two otherwise equal edges weighs more; min_factor bounds the decay.
    let x = e.node("x").await;
    e.clock.advance_ms(10_000);
    e.write(vec![assert_op(
        x,
        "other",
        value(node_obj(b), "e"),
        since(0),
    )])
    .await;
    e.clock.advance_ms(10_000);
    e.write(vec![assert_op(
        x,
        "other",
        value(node_obj(c), "e"),
        since(0),
    )])
    .await;
    let now = EpochMs(e.clock.now_ms());
    let mut rec = req(&[x], Direction::Out);
    rec.work_cap = 2;
    rec.recency = Some(Recency::new(now, 5_000));
    let (old, new) = shares(&rec);
    assert!(
        (old / new - 0.25).abs() < 1e-3,
        "two half-lives older: {old} / {new}"
    );
    let mut floor = rec.clone();
    floor.recency = Some(Recency {
        now_ms: EpochMs(now.0 + 1_000),
        half_life_ms: 1,
        min_factor: 0.25,
    });
    let (old_f, new_f) = shares(&floor);
    assert!((old_f - new_f).abs() < 1e-15, "both decayed to the floor");
    // Edges closed at rev r are used at AsOfRev(r - 1) but not at Current.
    let head = e.space.head();
    e.write(vec![retract_matching(a, "link", ObjectSelector::Any)])
        .await;
    let mut before = req(&[a], Direction::Out);
    before.predicate_weights.insert(pn("other"), 0.0);
    before.view = TemporalView::as_of_rev(head, ValidView::At(EpochMs(1)));
    assert!(score(&e.space.ppr(&before).unwrap(), b) > 0.0);
    before.view = TemporalView::valid_at(EpochMs(1));
    assert_eq!(score(&e.space.ppr(&before).unwrap(), b), 0.0);
}

/// SIL-6 for PPR (D-03-26): a push at `AsOfRev(r)` or `AsOfTime` scans and counts only the versions that exist at
/// r, so its scores, residual, pushes and work stay bit-identical after later revisions add edges out of and into
/// the seeds' neighbourhood, close an edge and add a literal fact. With ε = 0.01 the counted degree decides which
/// nodes push, so a degree that grew with later versions changes the scores too, not only `work`.
#[tokio::test]
async fn as_of_ppr_is_unchanged_by_later_writes() {
    let (e, [a, b, c, i]) = chain().await;
    let r = e.space.head();
    let mut requests = Vec::new();
    for view in [
        TemporalView::as_of_rev(r, ValidView::At(EpochMs(1))),
        TemporalView::as_of_rev(r, ValidView::All),
        TemporalView::as_of_time(e.time_of(r.0), ValidView::All),
    ] {
        for (seeds, direction) in [
            (&[a][..], Direction::Out),
            (&[c][..], Direction::In),
            (&[b, i][..], Direction::Both),
        ] {
            let mut q = req(seeds, direction);
            q.view = view;
            q.epsilon = 0.01;
            requests.push(q);
        }
    }
    let run = |qs: &[PprRequest]| -> Vec<String> {
        qs.iter()
            .map(|q| format!("{:?}", e.space.ppr(q).unwrap()))
            .collect()
    };
    let before = run(&requests);
    let first = e.space.ppr(&requests[0]).unwrap();
    assert!(first.pushes > 1 && first.rev == r && !first.truncated);
    let mut ops = Vec::new();
    for k in 0..8 {
        let n = e.node(&format!("n{k}")).await;
        ops.push(assert_op(a, "other", value(node_obj(n), "e"), since(0)));
        ops.push(assert_op(b, "link", value(node_obj(n), "e"), since(0)));
        ops.push(assert_op(n, "link", value(node_obj(c), "e"), since(0)));
        ops.push(assert_op(n, "other", value(node_obj(b), "e"), since(0)));
    }
    e.write(ops).await;
    e.write(vec![
        retract_matching(a, "link", ObjectSelector::Any),
        assert_op(b, "label", value(text_ref("later"), "e"), since(0)),
    ])
    .await;
    assert!(e.space.head().0 > r.0 + 8);
    assert_eq!(run(&requests), before);
    // The later revisions are real: the same request at the head sees them.
    let mut head = requests[0].clone();
    head.view = TemporalView::as_of_rev(e.space.head(), ValidView::At(EpochMs(1)));
    assert_ne!(format!("{:?}", e.space.ppr(&head).unwrap()), before[0]);
}

#[tokio::test]
async fn unknown_seeds_and_invalid_parameters() {
    let (e, [a, ..]) = chain().await;
    let ghost = NodeId(uuid::Uuid::from_u128(99));
    let r = e.space.ppr(&req(&[a, ghost], Direction::Both)).unwrap();
    assert_eq!(r.unknown_seeds, vec![ghost]);
    // A node created after the view's revision is unknown there.
    let late = e.node("late").await;
    let mut old = req(&[late], Direction::Both);
    old.view = TemporalView::as_of_rev(Rev(2), ValidView::All);
    let r = e.space.ppr(&old).unwrap();
    assert_eq!(r.unknown_seeds, vec![late]);
    assert!(r.scores.is_empty() && r.residual_total == 0.0 && r.mass_settled == 0.0);
    // Zero-weight seeds do not survive.
    let r = e
        .space
        .ppr(&PprRequest::new(
            vec![(a, 0.0)],
            TemporalView::valid_at(EpochMs(1)),
        ))
        .unwrap();
    assert!(r.scores.is_empty() && r.unknown_seeds.is_empty());
    let reference = e
        .space
        .ppr_reference(
            &PprRequest::new(vec![], TemporalView::valid_at(EpochMs(1))),
            1e-12,
            10,
        )
        .unwrap();
    assert!(reference.converged && reference.scores.is_empty());
    let base = req(&[a], Direction::Both);
    let bad: Vec<(PprRequest, &str)> = vec![
        (
            PprRequest {
                alpha: 0.0,
                ..base.clone()
            },
            "alpha",
        ),
        (
            PprRequest {
                alpha: 1.0,
                ..base.clone()
            },
            "alpha",
        ),
        (
            PprRequest {
                alpha: f64::NAN,
                ..base.clone()
            },
            "alpha",
        ),
        (
            PprRequest {
                epsilon: 0.0,
                ..base.clone()
            },
            "epsilon",
        ),
        (
            PprRequest {
                epsilon: 1.5,
                ..base.clone()
            },
            "epsilon",
        ),
        (
            PprRequest {
                max_results: 10_001,
                ..base.clone()
            },
            "max_results",
        ),
        (
            PprRequest {
                seeds: vec![(a, -1.0)],
                ..base.clone()
            },
            "seeds",
        ),
        (
            PprRequest {
                seeds: vec![(a, f64::INFINITY)],
                ..base.clone()
            },
            "seeds",
        ),
        (
            PprRequest {
                seeds: vec![(a, 1.0); 1_025],
                ..base.clone()
            },
            "seeds",
        ),
        (
            PprRequest {
                predicate_weights: BTreeMap::from([(pn("link"), -1.0)]),
                ..base.clone()
            },
            "predicate_weights",
        ),
        (
            PprRequest {
                recency: Some(Recency::new(EpochMs(0), 0)),
                ..base.clone()
            },
            "recency",
        ),
        (
            PprRequest {
                recency: Some(Recency {
                    now_ms: EpochMs(0),
                    half_life_ms: 1,
                    min_factor: 1.5,
                }),
                ..base.clone()
            },
            "recency",
        ),
    ];
    for (r, field) in bad {
        match e.space.ppr(&r) {
            Err(SilsilaError::InvalidPprParams { field: f }) => assert_eq!(f, field),
            other => panic!("{field}: {other:?}"),
        }
    }
    for (tol, max_iter, field) in [
        (0.0, 10, "tol"),
        (f64::NAN, 10, "tol"),
        (1e-9, 0, "max_iter"),
    ] {
        assert!(matches!(
            e.space.ppr_reference(&base, tol, max_iter),
            Err(SilsilaError::InvalidPprParams { field: f }) if f == field
        ));
    }
    let future = PprRequest {
        view: TemporalView::as_of_rev(Rev(99), ValidView::All),
        ..base.clone()
    };
    assert!(matches!(
        e.space.ppr(&future),
        Err(SilsilaError::RevisionInFuture(_))
    ));
    // max_results truncates; a reference that cannot converge in one iteration says so.
    let r = e
        .space
        .ppr(&PprRequest {
            max_results: 1,
            ..base.clone()
        })
        .unwrap();
    assert_eq!(r.scores.len(), 1);
    let one = e.space.ppr_reference(&base, 1e-15, 1).unwrap();
    assert!(!one.converged && one.iterations == 1);
}

mod slow {
    use super::*;
    use crate::config::SilsilaConfig;
    use crate::plan::{Planned, plan_write};
    use crate::testkit::fixture::{FIXTURE_SPAN_MS, FIXTURE_T0, Fixture, FixtureSpec, synthetic};
    use crate::testkit::{SeqIdGen, bench};

    /// Plans and applies a fixture straight into an arena (no store: half the memory of a `Graph`).
    fn build_arena(fx: &Fixture) -> Arena {
        let mut arena = Arena::new(NamespaceRecord {
            id: NamespaceId(uuid::Uuid::from_u128(1)),
            name: ns_name("fixture"),
            created_at_ms: EpochMs(FIXTURE_T0),
            attributes: BTreeMap::new(),
        });
        let ids = SeqIdGen::new();
        let cfg = SilsilaConfig::default();
        let mut now = FIXTURE_T0;
        for b in &fx.batches {
            now += 1_000;
            match plan_write(&arena, b, now, &ids, &cfg).unwrap() {
                Planned::Batch(rb, _) => arena.apply(*rb).unwrap(),
                Planned::NoChange(_) => {}
                Planned::Dedup(_) => unreachable!("fixture batches have no keys"),
            }
        }
        arena
    }

    /// Slow items 2 and 3: PPR on the 100k / 500k fixture against the reference, and `verify_history`.
    #[test]
    fn ppr_and_verify_history_on_the_full_fixture() {
        let fx = synthetic(&FixtureSpec::BENCH);
        let arena = build_arena(&fx);
        arena.verify_history().unwrap();
        let st = arena.stats();
        println!(
            "fixture: {} nodes, {} versions ({} current), head {}",
            st.nodes, st.versions, st.current_versions, st.head.0
        );
        let mut rng = SplitMix64::new(42 ^ 0x5eed);
        let seeds: Vec<(NodeId, f64)> = (0..20)
            .map(|_| (arena.nodes[rng.index(arena.nodes.len())].id, 1.0))
            .collect();
        let now = EpochMs(FIXTURE_T0 + FIXTURE_SPAN_MS / 2);
        let mut req = PprRequest::new(seeds, TemporalView::valid_at(now));
        req.max_results = 10_000;
        let res = arena.ppr(&req).unwrap();
        let reference = arena.ppr_reference(&req, 1e-12, 100_000).unwrap();
        assert!(reference.converged);
        assert!((res.mass_settled + res.residual_total - 1.0).abs() <= 1e-9);
        let pi: BTreeMap<NodeId, f64> = reference.scores.iter().copied().collect();
        let get = |m: &BTreeMap<NodeId, f64>, v: &NodeId| m.get(v).copied().unwrap_or(0.0);
        let p: BTreeMap<NodeId, f64> = res.scores.iter().copied().collect();
        for (v, x) in &p {
            assert!(*x <= get(&pi, v) + 1e-12, "p > pi at {v}");
        }
        // Ranking guarantee over the returned top and the reference's top 200.
        let top: Vec<(f64, f64)> = reference
            .scores
            .iter()
            .take(200)
            .map(|x| (x.1, get(&p, &x.0)))
            .collect();
        for (pu, xu) in &top {
            for (pw, xw) in &top {
                if pu - res.residual_total > pw + 1e-9 {
                    assert!(xu > xw, "ranking guarantee");
                }
            }
        }
        println!(
            "ppr_push_current: pushes {}, work {}, truncated {}, residual {:.3e}; top-20 agreement with \
             ppr_reference {:.2}",
            res.pushes,
            res.work,
            res.truncated,
            res.residual_total,
            bench::top_k_overlap(&res.scores, &reference.scores, 20)
        );
    }

    /// Slow item 4: every benchmark of spec 03 §13 runs once at 1 % of the fixture size.
    #[test]
    fn bench_smoke_at_one_percent() {
        let rt = tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap();
        rt.block_on(async {
            let env = bench::setup(&FixtureSpec::BENCH.scaled(1)).await.unwrap();
            assert_eq!(env.nodes.len(), 1_000);
            let cur = bench::ppr_push_current(&env).unwrap();
            assert!(!cur.scores.is_empty());
            assert!((cur.mass_settled + cur.residual_total - 1.0).abs() <= 1e-9);
            let as_of = bench::ppr_push_as_of(&env).unwrap();
            assert_eq!(as_of.rev, env.half_head());
            let reference = bench::ppr_reference(&env).unwrap();
            assert!(reference.converged);
            let overlap = bench::top_k_overlap(&cur.scores, &reference.scores, 20);
            assert!((0.0..=1.0).contains(&overlap));
            let reference_as_of = bench::ppr_reference_as_of(&env).unwrap();
            assert!(reference_as_of.converged);
            let overlap_as_of = bench::top_k_overlap(&as_of.scores, &reference_as_of.scores, 20);
            assert!((0.0..=1.0).contains(&overlap_as_of));
            println!(
                "bench smoke: top-20 agreement {overlap:.2} (current), {overlap_as_of:.2} (as of)"
            );
            bench::facts_current_sp(&env, 3).unwrap();
            bench::facts_as_of(&env, 3).unwrap();
            let w = bench::write_100_asserts(&env, 0).await.unwrap();
            assert!(w.changed);
            assert_eq!(bench::top_k_overlap(&[], &[], 20), 1.0);
        });
    }
}
