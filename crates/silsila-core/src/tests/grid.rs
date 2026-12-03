//! The full-grid oracle property test (spec 03 fast item 6), reload determinism (item 7) and the redaction
//! property test (item 18).
//!
//! Item 6: random op sequences run against the engine and against a naive oracle that keeps, per revision, a cell
//! map `(subject, predicate, t) → set of objects`. After every batch the current index (`facts(s, p, Current,
//! All)`) must cover exactly the oracle's cells. At the end of the sequence, `facts(s, p, AsOfRev(r), At(t))` must
//! equal the oracle of revision r for every revision `r ∈ 0..=head` and every cell (every revision before the head
//! is served by the time-travel path, the head by the current index). The answers recorded
//! right after each revision must equal the answers at `AsOfRev(r)` at the end (SIL-6), `AsOfTime(m)` answers must
//! equal those at `AsOfRev(rev_at_time(m))` for every millisecond of the clock range, and each batch may change
//! only what SIL-1 allows in every row kind (versions, nodes, predicates, revisions).
//!
//! The fast tier runs 256 cases as 256 tests of one case each (every test with its own fixed seed), so each test
//! stays inside the 100 ms budget; the slow tier runs 10,000 cases on the bigger domain of spec 03 slow item 1.
//!
//! Retract ops pick their ids from the engine's current versions when the batch is built and run first in their
//! batch, so the oracle can tell from the batch start whether each id is still current.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::Arc;

use proptest::prelude::*;
use proptest::test_runner::{Config, RngSeed, TestCaseError, TestRunner};

use super::support::{T0, kind, nkey, ns_name, pn};
use crate::Clock;
use crate::store::{check_redacted_body, check_redacted_node};
use crate::testkit::{SeqIdGen, SimulatedClock};
use crate::{
    Cardinality, Confidence, Direction, EdgePage, EpochMs, Expand, FactObject, FactObjectRef,
    FactPage, FactQuery, FactVersion, FactVersionId, Graph, GraphStore, Interval, Literal,
    MemGraphStore, NeighbourQuery, NewValue, NodeId, NodeRecord, NodeRef, ObjectSelector, Op,
    PprRequest, PredicateDef, PredicateName, Provenance, RedactFields, RedactRequest, RedactTicket,
    Rev, RevisionInfo, RevisionKind, SilsilaConfig, Space, TemporalView, TxView, ValidView,
    ValueType, WriteBatch,
};

/// Domain of one property run.
#[derive(Debug, Clone, Copy)]
struct Domain {
    /// Valid cells `0..cells`.
    cells: i64,
    /// Subjects.
    subjects: usize,
    /// Batches per sequence, at most.
    max_batches: usize,
}

const FAST: Domain = Domain {
    cells: 16,
    subjects: 3,
    max_batches: 40,
};

/// Generated interval shapes.
#[derive(Debug, Clone)]
enum GIv {
    /// `[a, a + len)`.
    Range(i64, i64),
    /// `[a, +inf)`.
    From(i64),
    /// Starts before every current version of (s, p); bounded by `len` or open.
    Retro(i64, Option<i64>),
    /// Starts after every current version of (s, p).
    Future(i64, Option<i64>),
}

/// Generated ops. Object and source indexes are reduced modulo the pools of the predicate.
#[derive(Debug, Clone)]
enum GOp {
    Assert {
        s: u8,
        p: u8,
        o: u8,
        iv: GIv,
        src: u8,
        conf: bool,
    },
    Correct {
        s: u8,
        p: u8,
        sel: Option<u8>,
        with: Option<(u8, u8)>,
        iv: GIv,
    },
    End {
        s: u8,
        p: u8,
        sel: Option<u8>,
        at: u8,
    },
    Retract {
        picks: Vec<u16>,
    },
    RetractMatching {
        s: u8,
        p: u8,
        sel: Option<u8>,
    },
    Dup(u16),
}

fn giv(cells: i64) -> impl Strategy<Value = GIv> {
    prop_oneof![
        8 => (0..cells, 1..=cells).prop_map(|(a, l)| GIv::Range(a, l)),
        5 => (0..cells).prop_map(GIv::From),
        3 => (0i64..4, proptest::option::of(1i64..8)).prop_map(|(k, l)| GIv::Retro(k, l)),
        3 => (0i64..4, proptest::option::of(1i64..8)).prop_map(|(k, l)| GIv::Future(k, l)),
    ]
}

fn gop(cells: i64, preds: u8) -> impl Strategy<Value = GOp> {
    let at = u8::try_from(cells).unwrap_or(u8::MAX);
    prop_oneof![
        6 => (any::<u8>(), 0..preds, any::<u8>(), giv(cells), any::<u8>(), any::<bool>())
            .prop_map(|(s, p, o, iv, src, conf)| GOp::Assert { s, p, o, iv, src, conf }),
        3 => (any::<u8>(), 0..preds, proptest::option::of(any::<u8>()),
              proptest::option::of((any::<u8>(), any::<u8>())), giv(cells))
            .prop_map(|(s, p, sel, with, iv)| GOp::Correct { s, p, sel, with, iv }),
        2 => (any::<u8>(), 0..preds, proptest::option::of(any::<u8>()), 0..at)
            .prop_map(|(s, p, sel, at)| GOp::End { s, p, sel, at }),
        2 => proptest::collection::vec(any::<u16>(), 1..3).prop_map(|picks| GOp::Retract { picks }),
        1 => (any::<u8>(), 0..preds, proptest::option::of(any::<u8>()))
            .prop_map(|(s, p, sel)| GOp::RetractMatching { s, p, sel }),
        4 => any::<u16>().prop_map(GOp::Dup),
    ]
}

/// (clock advance in ms, ops) per batch.
type Seq = Vec<(u8, Vec<GOp>)>;

fn seq(d: Domain, preds: u8) -> impl Strategy<Value = Seq> {
    proptest::collection::vec(
        (
            0u8..=3,
            proptest::collection::vec(gop(d.cells, preds), 1..=4),
        ),
        1..=d.max_batches,
    )
}

/// The value kind of a predicate of the harness.
#[derive(Debug, Clone, Copy, PartialEq)]
enum PKind {
    Node,
    Int,
    Text,
}

/// (name, cardinality, kind) of the harness predicates; the text one only in the redaction test.
const PREDS: [(&str, Cardinality, PKind); 4] = [
    ("f_node", Cardinality::Functional, PKind::Node),
    ("f_int", Cardinality::Functional, PKind::Int),
    ("m_node", Cardinality::Multi, PKind::Node),
    ("m_text", Cardinality::Multi, PKind::Text),
];

const CANARY: &str = "zz-canary-zz";
const PREFIX_TEXTS: [&str; 3] = ["alpha", "beta", "zz-canary-zz"];
const PREFIX_SOURCES: [&str; 3] = ["e1", "e2", "src-zz-canary-zz"];
const LATER_TEXTS: [&str; 2] = ["gamma", "delta"];
const LATER_SOURCES: [&str; 2] = ["c1", "c2"];

/// An op as the oracle sees it: indexes into subjects, predicates and the predicate's object pool.
#[derive(Debug, Clone)]
enum OOp {
    Assert {
        s: usize,
        p: usize,
        o: usize,
        iv: Interval,
    },
    Correct {
        s: usize,
        p: usize,
        sel: Option<usize>,
        with: Option<usize>,
        iv: Interval,
    },
    End {
        s: usize,
        p: usize,
        sel: Option<usize>,
        at: i64,
    },
    Retract(Vec<FactVersionId>),
    RetractMatching {
        s: usize,
        p: usize,
        sel: Option<usize>,
    },
}

/// One engine over a fresh `MemGraphStore`, with the harness nodes and predicates.
struct Engine {
    store: Arc<MemGraphStore>,
    clock: Arc<SimulatedClock>,
    ids: Arc<SeqIdGen>,
    space: Arc<Space>,
    subjects: Vec<NodeId>,
    objects: Vec<NodeId>,
    preds: Vec<PredicateName>,
    npred: usize,
}

impl Engine {
    async fn new(d: Domain, npred: usize, canary_key: bool) -> Engine {
        let store = Arc::new(MemGraphStore::new());
        let clock = Arc::new(SimulatedClock::new(T0));
        let ids = Arc::new(SeqIdGen::new());
        let graph = Graph::new(
            store.clone(),
            clock.clone(),
            ids.clone(),
            SilsilaConfig::default(),
        );
        let ns = graph
            .create_namespace(&ns_name("grid"), BTreeMap::new())
            .await
            .unwrap();
        let space = graph.space(ns).await.unwrap();
        let mut ops: Vec<Op> = PREDS[..npred]
            .iter()
            .map(|(n, c, k)| Op::DefinePredicate {
                name: pn(n),
                cardinality: *c,
                value_type: match k {
                    PKind::Node => ValueType::Node { kind: None },
                    PKind::Int => ValueType::Int,
                    PKind::Text => ValueType::Text,
                },
                description: String::new(),
            })
            .collect();
        for i in 0..d.subjects {
            ops.push(Op::EnsureNode {
                kind: kind(),
                key: nkey(&format!("s{i}")),
            });
        }
        for i in 0..3 {
            let key = if canary_key && i == 2 {
                format!("o{i}-{CANARY}")
            } else {
                format!("o{i}")
            };
            ops.push(Op::EnsureNode {
                kind: kind(),
                key: nkey(&key),
            });
        }
        clock.advance_ms(1);
        let r = space.write(WriteBatch::new("grid", ops)).await.unwrap();
        let nodes: Vec<NodeId> = r.ops[npred..].iter().map(|o| o.node.unwrap()).collect();
        Engine {
            store,
            clock,
            ids,
            space,
            subjects: nodes[..d.subjects].to_vec(),
            objects: nodes[d.subjects..].to_vec(),
            preds: PREDS[..npred].iter().map(|(n, _, _)| pn(n)).collect(),
            npred,
        }
    }

    /// A second engine over the same store (reload).
    async fn reload(&self) -> Arc<Space> {
        let g = Graph::new(
            self.store.clone(),
            self.clock.clone(),
            self.ids.clone(),
            SilsilaConfig::default(),
        );
        g.space(self.space.id()).await.unwrap()
    }
}

/// Object pools.
#[derive(Debug, Clone, Copy)]
struct Pools {
    texts: &'static [&'static str],
    sources: &'static [&'static str],
}

fn pool_len(k: PKind, pools: Pools) -> usize {
    match k {
        PKind::Node => 3,
        PKind::Int => 4,
        PKind::Text => pools.texts.len(),
    }
}

fn object_ref(e: &Engine, p: usize, o: usize, pools: Pools) -> FactObjectRef {
    match PREDS[p].2 {
        PKind::Node => FactObjectRef::Node(NodeRef::Id(e.objects[o])),
        PKind::Int => FactObjectRef::Literal(Literal::Int(i64::try_from(o).unwrap())),
        PKind::Text => FactObjectRef::Literal(Literal::Text(pools.texts[o].into())),
    }
}

/// The pool index of a stored object (`None` for redacted placeholders and foreign values).
fn object_index(e: &Engine, p: usize, o: &FactObject) -> Option<usize> {
    match (PREDS[p].2, o) {
        (PKind::Node, FactObject::Node(n)) => e.objects.iter().position(|x| x == n),
        (PKind::Int, FactObject::Literal(Literal::Int(i))) => usize::try_from(*i).ok(),
        _ => None,
    }
}

/// Resolves a generated interval against the engine's current versions of (s, p).
fn resolve_iv(e: &Engine, s: usize, p: usize, g: &GIv) -> Interval {
    let cur: Vec<Interval> = e
        .space
        .facts(&FactQuery {
            subject: Some(e.subjects[s]),
            predicate: Some(e.preds[p].clone()),
            object: None,
            view: TemporalView {
                tx: TxView::Current,
                valid: ValidView::All,
            },
            limit: 10_000,
        })
        .unwrap()
        .facts
        .iter()
        .map(|v| v.body.valid)
        .collect();
    let bounded = |from: i64, len: Option<i64>| Interval {
        from: EpochMs(from),
        to: len.map(|l| EpochMs(from + l)),
    };
    match g {
        GIv::Range(a, l) => bounded(*a, Some(*l)),
        GIv::From(a) => Interval::since(EpochMs(*a)),
        GIv::Retro(k, l) => {
            let min = cur.iter().map(|i| i.from.0).min().unwrap_or(0);
            bounded(min - 1 - k, *l)
        }
        GIv::Future(k, l) => {
            let max = cur
                .iter()
                .map(|i| i.to.map_or(i.from.0 + 1, |t| t.0))
                .max()
                .unwrap_or(0);
            bounded(max + k, *l)
        }
    }
}

/// Builds one batch: engine ops and their oracle form, Retract ops first.
struct Builder<'a> {
    e: &'a Engine,
    pools: Pools,
    history: Vec<(Op, OOp)>,
}

impl Builder<'_> {
    fn batch(&mut self, gops: &[GOp]) -> (Vec<Op>, Vec<OOp>) {
        let mut out: Vec<(Op, OOp)> = Vec::new();
        for g in gops {
            if let Some(r) = self.resolve(g) {
                self.history.push(r.clone());
                out.push(r);
            }
        }
        out.sort_by_key(|(_, o)| !matches!(o, OOp::Retract(_)));
        out.into_iter().unzip()
    }

    fn sp(&self, s: u8, p: u8) -> (usize, usize) {
        (
            usize::from(s) % self.e.subjects.len(),
            usize::from(p) % self.e.npred,
        )
    }

    fn value(&self, p: usize, o: usize, src: u8, conf: bool) -> NewValue {
        let mut prov =
            Provenance::new(self.pools.sources[usize::from(src) % self.pools.sources.len()]);
        if PREDS[p].2 != PKind::Text {
            prov.source_id = ["e1", "e2"][usize::from(src) % 2].into();
        } else {
            prov.attributes
                .insert("note".into(), format!("note-{}", prov.source_id));
        }
        NewValue {
            object: object_ref(self.e, p, o, self.pools),
            confidence: Confidence::new(if conf { 1.0 } else { 0.5 }).unwrap(),
            provenance: prov,
        }
    }

    fn sel(&self, p: usize, sel: Option<u8>) -> (ObjectSelector, Option<usize>) {
        match sel {
            None => (ObjectSelector::Any, None),
            Some(x) => {
                let o = usize::from(x) % pool_len(PREDS[p].2, self.pools);
                (
                    ObjectSelector::Exactly(object_ref(self.e, p, o, self.pools)),
                    Some(o),
                )
            }
        }
    }

    fn resolve(&mut self, g: &GOp) -> Option<(Op, OOp)> {
        let e = self.e;
        Some(match g {
            GOp::Assert {
                s,
                p,
                o,
                iv,
                src,
                conf,
            } => {
                let (s, p) = self.sp(*s, *p);
                let o = usize::from(*o) % pool_len(PREDS[p].2, self.pools);
                let iv = resolve_iv(e, s, p, iv);
                let op = Op::Assert {
                    subject: NodeRef::Id(e.subjects[s]),
                    predicate: e.preds[p].clone(),
                    value: self.value(p, o, *src, *conf),
                    valid: iv,
                };
                (op, OOp::Assert { s, p, o, iv })
            }
            GOp::Correct {
                s,
                p,
                sel,
                with,
                iv,
            } => {
                let (s, p) = self.sp(*s, *p);
                let iv = resolve_iv(e, s, p, iv);
                let functional = PREDS[p].1 == Cardinality::Functional;
                // A functional Correct with a value only allows `Any` (SelectorNotAllowed otherwise).
                let sel = if functional && with.is_some() {
                    None
                } else {
                    *sel
                };
                let (selector, sel) = self.sel(p, sel);
                let with =
                    with.map(|(o, src)| (usize::from(o) % pool_len(PREDS[p].2, self.pools), src));
                let op = Op::Correct {
                    subject: NodeRef::Id(e.subjects[s]),
                    predicate: e.preds[p].clone(),
                    replace: selector,
                    with: with.map(|(o, src)| self.value(p, o, src, true)),
                    valid: iv,
                };
                (
                    op,
                    OOp::Correct {
                        s,
                        p,
                        sel,
                        with: with.map(|w| w.0),
                        iv,
                    },
                )
            }
            GOp::End { s, p, sel, at } => {
                let (s, p) = self.sp(*s, *p);
                let (selector, sel) = self.sel(p, *sel);
                let op = Op::End {
                    subject: NodeRef::Id(e.subjects[s]),
                    predicate: e.preds[p].clone(),
                    object: selector,
                    at: EpochMs(i64::from(*at)),
                };
                (
                    op,
                    OOp::End {
                        s,
                        p,
                        sel,
                        at: i64::from(*at),
                    },
                )
            }
            GOp::Retract { picks } => {
                let current: Vec<FactVersionId> = e
                    .space
                    .scan_versions(None, 10_000)
                    .into_iter()
                    .filter(|v| v.tx_to.is_none())
                    .map(|v| v.body.id)
                    .collect();
                let ids: Vec<FactVersionId> = if current.is_empty() {
                    Vec::new()
                } else {
                    picks
                        .iter()
                        .map(|i| current[usize::from(*i) % current.len()])
                        .collect()
                };
                (
                    Op::Retract {
                        versions: ids.clone(),
                    },
                    OOp::Retract(ids),
                )
            }
            GOp::RetractMatching { s, p, sel } => {
                let (s, p) = self.sp(*s, *p);
                let (selector, sel) = self.sel(p, *sel);
                let op = Op::RetractMatching {
                    subject: NodeRef::Id(e.subjects[s]),
                    predicate: e.preds[p].clone(),
                    object: selector,
                };
                (op, OOp::RetractMatching { s, p, sel })
            }
            GOp::Dup(k) => {
                if self.history.is_empty() {
                    return None;
                }
                let r = self.history[usize::from(*k) % self.history.len()].clone();
                // The duplicate is pushed by `batch` like any op.
                return Some(r);
            }
        })
    }
}

/// The naive oracle: per (subject, predicate) a bitmask of objects per valid cell.
#[derive(Debug, Clone, PartialEq)]
struct Cells {
    cells: i64,
    npred: usize,
    bits: Vec<Vec<u8>>,
}

impl Cells {
    fn new(d: Domain, npred: usize) -> Self {
        Cells {
            cells: d.cells,
            npred,
            bits: vec![vec![0u8; usize::try_from(d.cells).unwrap()]; d.subjects * npred],
        }
    }

    fn row(&mut self, s: usize, p: usize) -> &mut Vec<u8> {
        &mut self.bits[s * self.npred + p]
    }

    fn range(&self, iv: &Interval) -> impl Iterator<Item = usize> + use<> {
        let iv = *iv;
        (0..self.cells)
            .filter(move |t| iv.contains(EpochMs(*t)))
            .map(|t| usize::try_from(t).unwrap())
    }

    /// Applies one op. `versions` gives, for Retract, (s, p, o, interval, current at batch start).
    fn apply(
        &mut self,
        op: &OOp,
        versions: &HashMap<FactVersionId, (usize, usize, usize, Interval, bool)>,
        retracted: &mut HashSet<FactVersionId>,
    ) {
        let bit = |o: usize| 1u8 << o;
        match op {
            OOp::Assert { s, p, o, iv } => {
                let functional = PREDS[*p].1 == Cardinality::Functional;
                for t in self.range(iv) {
                    let c = &mut self.row(*s, *p)[t];
                    *c = if functional { bit(*o) } else { *c | bit(*o) };
                }
            }
            OOp::Correct {
                s,
                p,
                sel,
                with,
                iv,
            } => {
                for t in self.range(iv) {
                    let c = &mut self.row(*s, *p)[t];
                    match sel {
                        None => *c = 0,
                        Some(x) if Some(*x) != *with => *c &= !bit(*x),
                        Some(_) => {}
                    }
                    if let Some(n) = with {
                        *c |= bit(*n);
                    }
                }
            }
            OOp::End { s, p, sel, at } => {
                let Ok(start) = usize::try_from(*at) else {
                    return;
                };
                let row = self.row(*s, *p);
                let present = row.get(start).copied().unwrap_or(0);
                for o in 0..8 {
                    if present & bit(o) != 0 && sel.is_none_or(|x| x == o) {
                        let mut t = start;
                        while t < row.len() && row[t] & bit(o) != 0 {
                            row[t] &= !bit(o);
                            t += 1;
                        }
                    }
                }
            }
            OOp::Retract(ids) => {
                for id in ids {
                    if let Some((s, p, o, iv, true)) = versions.get(id).copied()
                        && retracted.insert(*id)
                    {
                        for t in self.range(&iv) {
                            self.row(s, p)[t] &= !bit(o);
                        }
                    }
                }
            }
            OOp::RetractMatching { s, p, sel } => {
                for c in self.row(*s, *p).iter_mut() {
                    *c = match sel {
                        None => 0,
                        Some(x) => *c & !bit(*x),
                    };
                }
            }
        }
    }
}

/// Answers recorded right after a revision and compared later (SIL-6) and after a reload (SIL-8).
#[derive(Debug, Clone, PartialEq)]
struct Answers {
    timelines: Vec<Vec<FactVersion>>,
    facts: Vec<FactPage>,
    edges: Vec<EdgePage>,
    induced: FactPage,
}

fn answers(space: &Space, e: &Engine, tx: TxView) -> Answers {
    let view = TemporalView {
        tx,
        valid: ValidView::All,
    };
    let mut all_nodes = e.subjects.clone();
    all_nodes.extend(&e.objects);
    Answers {
        timelines: e
            .subjects
            .iter()
            .map(|s| space.timeline(*s, tx, None).unwrap())
            .collect(),
        facts: e
            .subjects
            .iter()
            .map(|s| {
                let q = FactQuery {
                    subject: Some(*s),
                    predicate: None,
                    object: None,
                    view,
                    limit: 10_000,
                };
                space.facts(&q).unwrap()
            })
            .collect(),
        edges: e
            .objects
            .iter()
            .map(|n| {
                let q = NeighbourQuery {
                    node: *n,
                    direction: Direction::Both,
                    predicates: None,
                    view,
                    limit: 10_000,
                };
                space.neighbours(&q).unwrap()
            })
            .collect(),
        induced: space.induced_facts(&all_nodes, view, 10_000).unwrap(),
    }
}

/// Every row of the namespace, for the SIL-1 diff: versions and nodes in their scan order, predicates by name and
/// revision rows by rev.
#[derive(Debug)]
struct Rows {
    versions: Vec<FactVersion>,
    nodes: Vec<NodeRecord>,
    predicates: Vec<PredicateDef>,
    revisions: Vec<RevisionInfo>,
}

fn all_rows(space: &Space) -> Rows {
    let rows = Rows {
        versions: space.scan_versions(None, 10_000),
        nodes: space.scan_nodes(None, 10_000),
        predicates: space.predicates(),
        revisions: (1..=space.head().0)
            .map(|r| space.revision(Rev(r)).unwrap())
            .collect(),
    };
    // The scans above are not paginated; the harness domains stay far below the limit.
    assert!(rows.versions.len() < 10_000 && rows.nodes.len() < 10_000);
    rows
}

/// The SIL-1 diff of one revision over every row kind: old rows unchanged except `tx_to None → Some(rev)` on a
/// version (and, for a redaction revision, the content of redacted versions and node keys); new versions, nodes and
/// predicates are created at `rev`; exactly one revision row, `rev` of the expected kind, is added.
fn check_sil1(before: &Rows, after: &Rows, rev: Rev, redaction: bool) -> Result<(), TestCaseError> {
    let (b, a) = (&before.versions, &after.versions);
    prop_assert!(a.len() >= b.len());
    for (old, new) in b.iter().zip(a) {
        let body_ok = old.body == new.body
            || (redaction && check_redacted_body(&old.body, &new.body, rev).is_ok());
        prop_assert!(body_ok, "SIL-1: body of {} changed", old.body.id);
        prop_assert!(
            old.tx_to == new.tx_to || (old.tx_to.is_none() && new.tx_to == Some(rev)),
            "SIL-1: tx_to of {} changed from {:?} to {:?}",
            old.body.id,
            old.tx_to,
            new.tx_to
        );
    }
    for new in &a[b.len()..] {
        prop_assert!(new.body.tx_from == rev && new.tx_to.is_none());
    }
    // Nodes: (created_rev, id) order, so new nodes come last.
    let (b, a) = (&before.nodes, &after.nodes);
    prop_assert!(a.len() >= b.len());
    for (old, new) in b.iter().zip(a) {
        let ok = old == new || (redaction && check_redacted_node(old, new, rev).is_ok());
        prop_assert!(ok, "SIL-1: node {:?} changed", old.id);
    }
    for new in &a[b.len()..] {
        prop_assert!(new.created_rev == rev && new.redacted_rev.is_none());
    }
    // Predicates: sorted by name, so a new one may sit anywhere; an old one never changes.
    for old in &before.predicates {
        prop_assert!(
            after.predicates.contains(old),
            "SIL-1: predicate {} changed",
            old.name
        );
    }
    for new in &after.predicates {
        prop_assert!(before.predicates.contains(new) || new.defined_rev == rev);
    }
    prop_assert_eq!(
        after.predicates.len(),
        before.predicates.len()
            + after
                .predicates
                .iter()
                .filter(|p| p.defined_rev == rev)
                .count()
    );
    // Revisions: the old rows unchanged, one new row.
    let (b, a) = (&before.revisions, &after.revisions);
    prop_assert_eq!(a.len(), b.len() + 1);
    prop_assert_eq!(&a[..b.len()], &b[..]);
    let last = &a[b.len()];
    prop_assert_eq!(last.rev, rev);
    prop_assert_eq!(
        matches!(last.kind, RevisionKind::Redaction { .. }),
        redaction
    );
    Ok(())
}

/// Fast item 6's grid assertion at one revision: for every subject, predicate and valid cell `t`, the objects of
/// `facts(s, p, AsOfRev(rev), At(t))` on `space` (the engine's, or one reloaded from its store) equal the oracle's
/// cell, each object at most once.
fn check_cells(
    e: &Engine,
    space: &Space,
    d: Domain,
    cells: &Cells,
    rev: Rev,
) -> Result<(), TestCaseError> {
    for (si, s) in e.subjects.iter().enumerate() {
        for (pi, p) in e.preds.iter().enumerate() {
            let mut q = FactQuery {
                subject: Some(*s),
                predicate: Some(p.clone()),
                object: None,
                view: TemporalView::as_of_rev(rev, ValidView::All),
                limit: 10_000,
            };
            for t in 0..d.cells {
                q.view.valid = ValidView::At(EpochMs(t));
                let page = space.facts(&q).unwrap();
                prop_assert_eq!(page.rev, rev);
                let mut got = 0u8;
                for v in page.facts {
                    let o = object_index(e, pi, &v.body.object).unwrap();
                    prop_assert!(got & (1 << o) == 0, "duplicate object at s{si} {p} t={t}");
                    got |= 1 << o;
                }
                let want = cells.bits[si * e.npred + pi][usize::try_from(t).unwrap()];
                prop_assert_eq!(got, want, "rev {} s{} {} t={}", rev.0, si, p, t);
            }
        }
    }
    Ok(())
}

/// The current index right after a write: the cells covered by the valid intervals of `facts(s, p, Current, All)`
/// equal the oracle's, each object at most once per cell. One query per (subject, predicate) instead of one per
/// cell keeps a case inside the fast-tier budget; [`check_cells`] queries every cell of every revision at the end.
fn check_head_cells(e: &Engine, d: Domain, cells: &Cells) -> Result<(), TestCaseError> {
    for (si, s) in e.subjects.iter().enumerate() {
        for (pi, p) in e.preds.iter().enumerate() {
            let q = FactQuery {
                subject: Some(*s),
                predicate: Some(p.clone()),
                object: None,
                view: TemporalView {
                    tx: TxView::Current,
                    valid: ValidView::All,
                },
                limit: 10_000,
            };
            let mut got = vec![0u8; usize::try_from(d.cells).unwrap()];
            for v in e.space.facts(&q).unwrap().facts {
                let o = object_index(e, pi, &v.body.object).unwrap();
                for t in cells.range(&v.body.valid) {
                    prop_assert!(
                        got[t] & (1 << o) == 0,
                        "duplicate object at s{si} {p} t={t}"
                    );
                    got[t] |= 1 << o;
                }
            }
            prop_assert_eq!(&got, &cells.bits[si * e.npred + pi], "head s{} {}", si, p);
        }
    }
    Ok(())
}

fn block_on<F: std::future::Future>(f: F) -> F::Output {
    tokio::runtime::Builder::new_current_thread()
        .build()
        .unwrap()
        .block_on(f)
}

fn runner(cases: u32, seed: u64) -> TestRunner {
    TestRunner::new(Config {
        cases,
        rng_seed: RngSeed::Fixed(seed),
        failure_persistence: None,
        ..Config::default()
    })
}

/// Fast item 6 + item 7 for one generated sequence.
async fn grid_case(d: Domain, s: Seq) -> Result<(), TestCaseError> {
    let npred = 3;
    let e = Engine::new(d, npred, false).await;
    let pools = Pools {
        texts: &PREFIX_TEXTS,
        sources: &PREFIX_SOURCES,
    };
    let mut b = Builder {
        e: &e,
        pools,
        history: Vec::new(),
    };
    let mut oracle = vec![Cells::new(d, npred); 2]; // revisions 0 and 1 (setup) are empty
    let mut times = vec![EpochMs(T0), e.space.time_of_rev(Rev(1)).unwrap()];
    let mut recorded = vec![
        answers(&e.space, &e, TxView::AsOfRev(Rev(0))),
        answers(&e.space, &e, TxView::AsOfRev(Rev(1))),
    ];
    // The rows after one batch are the rows before the next: building a batch only reads.
    let mut before = all_rows(&e.space);
    for (adv, gops) in &s {
        let (ops, oops) = b.batch(gops);
        let versions: HashMap<FactVersionId, (usize, usize, usize, Interval, bool)> = before
            .versions
            .iter()
            .filter_map(|v| {
                let s = e.subjects.iter().position(|x| *x == v.body.subject)?;
                let p = e.preds.iter().position(|x| *x == v.body.predicate)?;
                let o = object_index(&e, p, &v.body.object)?;
                Some((v.body.id, (s, p, o, v.body.valid, v.tx_to.is_none())))
            })
            .collect();
        let mut next = oracle.last().unwrap().clone();
        let mut retracted = HashSet::new();
        for o in &oops {
            next.apply(o, &versions, &mut retracted);
        }
        e.clock.advance_ms(i64::from(*adv));
        let now = EpochMs(e.clock.now_ms());
        let head = e.space.head();
        let r = e.space.write(WriteBatch::new("grid", ops)).await.unwrap();
        let cells_changed = next != *oracle.last().unwrap();
        prop_assert!(
            !cells_changed || r.changed,
            "oracle cells changed but changed = false"
        );
        if !r.changed {
            prop_assert_eq!(r.rev, head);
            prop_assert_eq!(e.space.head(), head);
            continue;
        }
        prop_assert_eq!(r.rev, head.next());
        times.push(now.max(*times.last().unwrap()));
        prop_assert_eq!(e.space.time_of_rev(r.rev), times.last().copied());
        let after = all_rows(&e.space);
        check_sil1(&before, &after, r.rev, false)?;
        before = after;
        // The new head, served from the current index.
        check_head_cells(&e, d, &next)?;
        recorded.push(answers(&e.space, &e, TxView::AsOfRev(r.rev)));
        oracle.push(next);
    }
    let head = e.space.head();
    prop_assert_eq!(usize::try_from(head.0).unwrap() + 1, recorded.len());
    prop_assert_eq!(oracle.len(), recorded.len());
    // The grid at every revision r ∈ 0..=head and every cell, after all later writes: every r < head is served
    // by the time-travel path (`by_subject` and the tx-visibility check), not by the current index.
    for (r, cells) in oracle.iter().enumerate() {
        check_cells(&e, &e.space, d, cells, Rev(r as u64))?;
    }
    // SIL-6: every answer recorded right after its revision is unchanged at the end.
    for (r, rec) in recorded.iter().enumerate() {
        prop_assert_eq!(
            &answers(&e.space, &e, TxView::AsOfRev(Rev(r as u64))),
            rec,
            "SIL-6 at rev {}",
            r
        );
    }
    // rev_at_time, and AsOfTime(m) answers equal the AsOfRev(rev_at_time(m)) answers (equal to `recorded` by the
    // SIL-6 check above) for every millisecond of the clock range.
    let last = times.last().unwrap().0;
    for m in (T0 - 1)..=(last + 1) {
        let want = times[1..].iter().filter(|t| t.0 <= m).count();
        prop_assert_eq!(e.space.rev_at_time(EpochMs(m)), Rev(want as u64));
        prop_assert_eq!(
            &answers(&e.space, &e, TxView::AsOfTime(EpochMs(m))),
            &recorded[want],
            "AsOfTime({})",
            m
        );
    }
    e.space
        .verify_history()
        .map_err(|x| TestCaseError::fail(x.to_string()))?;
    // Item 7: a second Graph over the same store answers bit-identically. The answers above read the subject and
    // object indexes; the grid at the head also reads the reloaded current index.
    let again = e.reload().await;
    check_cells(&e, &again, d, oracle.last().unwrap(), head)?;
    for (r, rec) in recorded.iter().enumerate() {
        prop_assert_eq!(
            &answers(&again, &e, TxView::AsOfRev(Rev(r as u64))),
            rec,
            "reload at rev {}",
            r
        );
    }
    for s in &e.subjects {
        prop_assert_eq!(
            again.history(*s, None).unwrap(),
            e.space.history(*s, None).unwrap()
        );
    }
    prop_assert_eq!(
        again.scan_versions(None, 10_000),
        e.space.scan_versions(None, 10_000)
    );
    prop_assert_eq!(
        again.scan_nodes(None, 10_000),
        e.space.scan_nodes(None, 10_000)
    );
    prop_assert_eq!(again.stats(), e.space.stats());
    for tx in [TxView::Current, TxView::AsOfRev(Rev(head.0 / 2))] {
        let req = PprRequest::new(
            vec![(e.subjects[0], 1.0), (e.objects[1], 0.5)],
            TemporalView {
                tx,
                valid: ValidView::At(EpochMs(5)),
            },
        );
        let (a, b) = (e.space.ppr(&req).unwrap(), again.ppr(&req).unwrap());
        prop_assert_eq!(format!("{a:?}"), format!("{b:?}"));
    }
    Ok(())
}

fn run_grid(d: Domain, cases: u32, seed: u64) {
    let mut r = runner(cases, seed);
    let result = r.run(&seq(d, 3), |s| block_on(grid_case(d, s)));
    if let Err(e) = result {
        panic!("{e}");
    }
}

/// True when the body's text object or provenance holds the canary.
fn holds_canary(b: &crate::FactVersionBody) -> bool {
    matches!(&b.object, FactObject::Literal(Literal::Text(t)) if t.contains(CANARY))
        || b.provenance.source_id.contains(CANARY)
        || b.provenance.attributes.values().any(|x| x.contains(CANARY))
}

/// Bodies equal, or `new` is `old` redacted in place.
fn same_modulo_redaction(old: &FactVersion, new: &FactVersion) -> bool {
    old.tx_to == new.tx_to
        && (old.body == new.body
            || new
                .body
                .redaction
                .as_ref()
                .is_some_and(|m| check_redacted_body(&old.body, &new.body, m.rev).is_ok()))
}

/// Element-wise after sorting by id: the query order depends on the object, which a redaction replaces.
fn versions_match(old: &[FactVersion], new: &[FactVersion]) -> bool {
    let sorted = |v: &[FactVersion]| {
        let mut v = v.to_vec();
        v.sort_by_key(|x| x.body.id);
        v
    };
    let (old, new) = (sorted(old), sorted(new));
    old.len() == new.len()
        && old
            .iter()
            .zip(&new)
            .all(|(a, b)| same_modulo_redaction(a, b))
}

/// SIL-6 with SIL-9: answers equal up to redaction markers.
fn answers_match(old: &Answers, new: &Answers) -> bool {
    let pages = |a: &FactPage, b: &FactPage| {
        a.rev == b.rev && a.truncated == b.truncated && versions_match(&a.facts, &b.facts)
    };
    old.timelines.len() == new.timelines.len()
        && old
            .timelines
            .iter()
            .zip(&new.timelines)
            .all(|(a, b)| versions_match(a, b))
        && old.facts.len() == new.facts.len()
        && old.facts.iter().zip(&new.facts).all(|(a, b)| pages(a, b))
        && pages(&old.induced, &new.induced)
        && old.edges.len() == new.edges.len()
        && old.edges.iter().zip(&new.edges).all(|(a, b)| {
            let key = |p: &EdgePage| {
                let mut v: Vec<_> = p
                    .edges
                    .iter()
                    .map(|x| (x.direction, x.fact.body.id, x.other, x.fact.clone()))
                    .collect();
                v.sort_by_key(|x| (x.0, x.1));
                v
            };
            let (ka, kb) = (key(a), key(b));
            a.rev == b.rev
                && ka.len() == kb.len()
                && ka
                    .iter()
                    .zip(&kb)
                    .all(|(x, y)| x.0 == y.0 && x.2 == y.2 && same_modulo_redaction(&x.3, &y.3))
        })
}

/// Fast item 18 for one generated sequence: run `prefix` (canary allowed), redact every canary, then run `later`
/// with fresh literals and sources, so that nothing reintroduces the canary and no later op can tell a redacted
/// version from its original: a later op that named a prefix literal would merge with the twin's original but not
/// with the redacted copy (`same_object`, spec 03 §4.3), and the twin comparison of SIL-9 would no longer hold.
/// SIL-9 scopes that comparison to writes that name no redacted content (D-03-27); `tests/redaction.rs` covers
/// the writes that do (fast items 16 and 17).
async fn redaction_case(d: Domain, prefix: Seq, later: Seq) -> Result<(), TestCaseError> {
    let npred = 4;
    let red = Engine::new(d, npred, true).await;
    let twin = Engine::new(d, npred, true).await;
    let prefix_pools = Pools {
        texts: &PREFIX_TEXTS,
        sources: &PREFIX_SOURCES,
    };
    let later_pools = Pools {
        texts: &LATER_TEXTS,
        sources: &LATER_SOURCES,
    };
    let mut bred = Builder {
        e: &red,
        pools: prefix_pools,
        history: Vec::new(),
    };
    let mut btwin = Builder {
        e: &twin,
        pools: prefix_pools,
        history: Vec::new(),
    };
    let mut recorded = vec![
        answers(&red.space, &red, TxView::AsOfRev(Rev(0))),
        answers(&red.space, &red, TxView::AsOfRev(Rev(1))),
    ];
    let run = |e: &'_ Engine, b: &mut Builder<'_>, adv: u8, gops: &[GOp]| {
        let (ops, _) = b.batch(gops);
        e.clock.advance_ms(i64::from(adv));
        (all_rows(&e.space), WriteBatch::new("grid", ops))
    };
    for (adv, gops) in &prefix {
        for (e, b) in [(&red, &mut bred), (&twin, &mut btwin)] {
            let (before, batch) = run(e, b, *adv, gops);
            let r = e.space.write(batch).await.unwrap();
            if r.changed {
                check_sil1(&before, &all_rows(&e.space), r.rev, false)?;
            }
        }
        if usize::try_from(red.space.head().0).unwrap() >= recorded.len() {
            recorded.push(answers(&red.space, &red, TxView::AsOfRev(red.space.head())));
        }
    }
    // The redaction: every version whose text or provenance holds the canary and every node whose key holds it,
    // found by scanning (the engine never receives the value).
    let versions: Vec<FactVersionId> = red
        .space
        .scan_versions(None, 10_000)
        .into_iter()
        .filter(|v| holds_canary(&v.body))
        .map(|v| v.body.id)
        .collect();
    let nodes: Vec<NodeId> = red
        .space
        .scan_nodes(None, 10_000)
        .into_iter()
        .filter(|n| n.key.as_str().contains(CANARY))
        .map(|n| n.id)
        .collect();
    let before = all_rows(&red.space);
    red.clock.advance_ms(1);
    twin.clock.advance_ms(1);
    let rr = red
        .space
        .redact(RedactRequest {
            ticket: RedactTicket {
                id: "T-1".into(),
                reason: "leak".into(),
                marker: crate::DEFAULT_MARKER.into(),
            },
            source_id: "purge".into(),
            idempotency_key: Some("purge-1".into()),
            versions,
            expand: Expand::SameObject,
            fields: RedactFields::ALL,
            nodes,
        })
        .await
        .unwrap();
    let k = rr.rev;
    prop_assert!(rr.changed && k == red.space.head());
    prop_assert!(rr.already_redacted.is_empty());
    check_sil1(&before, &all_rows(&red.space), k, true)?;
    recorded.push(answers(&red.space, &red, TxView::AsOfRev(k)));
    bred.pools = later_pools;
    btwin.pools = later_pools;
    bred.history.clear();
    btwin.history.clear();
    for (adv, gops) in &later {
        for (e, b) in [(&red, &mut bred), (&twin, &mut btwin)] {
            let (before, batch) = run(e, b, *adv, gops);
            let r = e.space.write(batch).await.unwrap();
            if r.changed {
                check_sil1(&before, &all_rows(&e.space), r.rev, false)?;
            }
        }
        if usize::try_from(red.space.head().0).unwrap() >= recorded.len() {
            recorded.push(answers(&red.space, &red, TxView::AsOfRev(red.space.head())));
        }
    }
    let head = red.space.head().0;
    prop_assert_eq!(recorded.len() as u64, head + 1);
    let map = |r: u64| if r < k.0 { r } else { r - 1 };
    // (a) SIL-9: the visible version ids (with their intervals) and node ids equal the twin's at every revision.
    let ids = |sp: &Space, s: NodeId, rev: u64| -> Vec<(FactVersionId, Interval)> {
        // A set: the query order depends on the object, which the redaction replaced.
        let mut v: Vec<(FactVersionId, Interval)> = sp
            .timeline(s, TxView::AsOfRev(Rev(rev)), None)
            .unwrap()
            .iter()
            .map(|v| (v.body.id, v.body.valid))
            .collect();
        v.sort_by_key(|x| x.0);
        v
    };
    for r in 0..=head {
        for (s_red, s_twin) in red.subjects.iter().zip(&twin.subjects) {
            prop_assert_eq!(
                ids(&red.space, *s_red, r),
                ids(&twin.space, *s_twin, map(r)),
                "rev {}",
                r
            );
        }
    }
    let twin_nodes: Vec<(NodeId, Rev)> = twin
        .space
        .scan_nodes(None, 10_000)
        .iter()
        .map(|n| (n.id, n.created_rev))
        .collect();
    let red_nodes: Vec<(NodeId, Rev)> = red
        .space
        .scan_nodes(None, 10_000)
        .iter()
        .map(|n| (n.id, Rev(map(n.created_rev.0))))
        .collect();
    prop_assert_eq!(red_nodes, twin_nodes);
    // SIL-6 with redaction markers as the only allowed difference.
    for (r, rec) in recorded.iter().enumerate() {
        let now = answers(&red.space, &red, TxView::AsOfRev(Rev(r as u64)));
        prop_assert!(answers_match(rec, &now), "SIL-6 at rev {}", r);
    }
    // (b) no read API at any revision, no revisions_since batch and no load_namespace snapshot holds the canary.
    let leaks = |v: &FactVersion| holds_canary(&v.body);
    for r in 0..=head {
        let a = answers(&red.space, &red, TxView::AsOfRev(Rev(r)));
        let in_answers = a.timelines.iter().flatten().any(leaks)
            || a.facts.iter().flat_map(|p| &p.facts).any(leaks)
            || a.induced.facts.iter().any(leaks)
            || a.edges
                .iter()
                .flat_map(|p| &p.edges)
                .any(|x| leaks(&x.fact));
        prop_assert!(!in_answers, "the canary is readable at rev {}", r);
        if r > 0 {
            let c = red.space.revision_changes(Rev(r)).unwrap();
            let in_changes = c.inserted.iter().chain(&c.redacted).any(leaks)
                || c.nodes
                    .iter()
                    .chain(&c.redacted_nodes)
                    .any(|n| n.key.as_str().contains(CANARY));
            prop_assert!(!in_changes, "the canary is in revision_changes({})", r);
        }
    }
    for s in &red.subjects {
        prop_assert!(!red.space.history(*s, None).unwrap().iter().any(leaks));
    }
    prop_assert!(!red.space.scan_versions(None, 10_000).iter().any(leaks));
    prop_assert!(
        !red.space
            .scan_nodes(None, 10_000)
            .iter()
            .any(|n| n.key.as_str().contains(CANARY))
    );
    let mut dump = format!(
        "{:?}",
        red.store
            .revisions_since(red.space.id(), Rev(0), 10_000)
            .await
            .unwrap()
    );
    dump.push_str(&format!(
        "{:?}",
        red.store.load_namespace(red.space.id()).await.unwrap()
    ));
    prop_assert!(!dump.contains(CANARY), "the store still returns the canary");
    // (c) reload determinism and (d) verify_history.
    let again = red.reload().await;
    for r in 0..=head {
        prop_assert_eq!(
            answers(&again, &red, TxView::AsOfRev(Rev(r))),
            answers(&red.space, &red, TxView::AsOfRev(Rev(r)))
        );
    }
    prop_assert_eq!(
        again.scan_versions(None, 10_000),
        red.space.scan_versions(None, 10_000)
    );
    red.space
        .verify_history()
        .map_err(|x| TestCaseError::fail(x.to_string()))?;
    Ok(())
}

fn run_redaction(d: Domain, cases: u32, seed: u64) {
    let mut r = runner(cases, seed);
    let strategy = (
        seq(d, 4),
        seq(
            Domain {
                max_batches: 10,
                ..d
            },
            4,
        ),
    );
    let result = r.run(&strategy, |(prefix, later)| {
        block_on(redaction_case(d, prefix, later))
    });
    if let Err(e) = result {
        panic!("{e}");
    }
}

/// Fast item 6 (with item 7): 256 cases, one per test with its own fixed seed, so that every test stays well
/// inside the 100 ms budget of the fast tier in a debug build.
macro_rules! grid_tests {
    ($($name:ident $n:literal,)+) => {
        $( #[test] fn $name() { run_grid(FAST, 1, 0x5151_0000 + $n); } )+
    };
}

grid_tests!(
    grid_oracle_000 0, grid_oracle_001 1, grid_oracle_002 2, grid_oracle_003 3, grid_oracle_004 4, grid_oracle_005 5,
    grid_oracle_006 6, grid_oracle_007 7, grid_oracle_008 8, grid_oracle_009 9, grid_oracle_010 10, grid_oracle_011 11,
    grid_oracle_012 12, grid_oracle_013 13, grid_oracle_014 14, grid_oracle_015 15, grid_oracle_016 16, grid_oracle_017 17,
    grid_oracle_018 18, grid_oracle_019 19, grid_oracle_020 20, grid_oracle_021 21, grid_oracle_022 22, grid_oracle_023 23,
    grid_oracle_024 24, grid_oracle_025 25, grid_oracle_026 26, grid_oracle_027 27, grid_oracle_028 28, grid_oracle_029 29,
    grid_oracle_030 30, grid_oracle_031 31, grid_oracle_032 32, grid_oracle_033 33, grid_oracle_034 34, grid_oracle_035 35,
    grid_oracle_036 36, grid_oracle_037 37, grid_oracle_038 38, grid_oracle_039 39, grid_oracle_040 40, grid_oracle_041 41,
    grid_oracle_042 42, grid_oracle_043 43, grid_oracle_044 44, grid_oracle_045 45, grid_oracle_046 46, grid_oracle_047 47,
    grid_oracle_048 48, grid_oracle_049 49, grid_oracle_050 50, grid_oracle_051 51, grid_oracle_052 52, grid_oracle_053 53,
    grid_oracle_054 54, grid_oracle_055 55, grid_oracle_056 56, grid_oracle_057 57, grid_oracle_058 58, grid_oracle_059 59,
    grid_oracle_060 60, grid_oracle_061 61, grid_oracle_062 62, grid_oracle_063 63, grid_oracle_064 64, grid_oracle_065 65,
    grid_oracle_066 66, grid_oracle_067 67, grid_oracle_068 68, grid_oracle_069 69, grid_oracle_070 70, grid_oracle_071 71,
    grid_oracle_072 72, grid_oracle_073 73, grid_oracle_074 74, grid_oracle_075 75, grid_oracle_076 76, grid_oracle_077 77,
    grid_oracle_078 78, grid_oracle_079 79, grid_oracle_080 80, grid_oracle_081 81, grid_oracle_082 82, grid_oracle_083 83,
    grid_oracle_084 84, grid_oracle_085 85, grid_oracle_086 86, grid_oracle_087 87, grid_oracle_088 88, grid_oracle_089 89,
    grid_oracle_090 90, grid_oracle_091 91, grid_oracle_092 92, grid_oracle_093 93, grid_oracle_094 94, grid_oracle_095 95,
    grid_oracle_096 96, grid_oracle_097 97, grid_oracle_098 98, grid_oracle_099 99, grid_oracle_100 100, grid_oracle_101 101,
    grid_oracle_102 102, grid_oracle_103 103, grid_oracle_104 104, grid_oracle_105 105, grid_oracle_106 106, grid_oracle_107 107,
    grid_oracle_108 108, grid_oracle_109 109, grid_oracle_110 110, grid_oracle_111 111, grid_oracle_112 112, grid_oracle_113 113,
    grid_oracle_114 114, grid_oracle_115 115, grid_oracle_116 116, grid_oracle_117 117, grid_oracle_118 118, grid_oracle_119 119,
    grid_oracle_120 120, grid_oracle_121 121, grid_oracle_122 122, grid_oracle_123 123, grid_oracle_124 124, grid_oracle_125 125,
    grid_oracle_126 126, grid_oracle_127 127, grid_oracle_128 128, grid_oracle_129 129, grid_oracle_130 130, grid_oracle_131 131,
    grid_oracle_132 132, grid_oracle_133 133, grid_oracle_134 134, grid_oracle_135 135, grid_oracle_136 136, grid_oracle_137 137,
    grid_oracle_138 138, grid_oracle_139 139, grid_oracle_140 140, grid_oracle_141 141, grid_oracle_142 142, grid_oracle_143 143,
    grid_oracle_144 144, grid_oracle_145 145, grid_oracle_146 146, grid_oracle_147 147, grid_oracle_148 148, grid_oracle_149 149,
    grid_oracle_150 150, grid_oracle_151 151, grid_oracle_152 152, grid_oracle_153 153, grid_oracle_154 154, grid_oracle_155 155,
    grid_oracle_156 156, grid_oracle_157 157, grid_oracle_158 158, grid_oracle_159 159, grid_oracle_160 160, grid_oracle_161 161,
    grid_oracle_162 162, grid_oracle_163 163, grid_oracle_164 164, grid_oracle_165 165, grid_oracle_166 166, grid_oracle_167 167,
    grid_oracle_168 168, grid_oracle_169 169, grid_oracle_170 170, grid_oracle_171 171, grid_oracle_172 172, grid_oracle_173 173,
    grid_oracle_174 174, grid_oracle_175 175, grid_oracle_176 176, grid_oracle_177 177, grid_oracle_178 178, grid_oracle_179 179,
    grid_oracle_180 180, grid_oracle_181 181, grid_oracle_182 182, grid_oracle_183 183, grid_oracle_184 184, grid_oracle_185 185,
    grid_oracle_186 186, grid_oracle_187 187, grid_oracle_188 188, grid_oracle_189 189, grid_oracle_190 190, grid_oracle_191 191,
    grid_oracle_192 192, grid_oracle_193 193, grid_oracle_194 194, grid_oracle_195 195, grid_oracle_196 196, grid_oracle_197 197,
    grid_oracle_198 198, grid_oracle_199 199, grid_oracle_200 200, grid_oracle_201 201, grid_oracle_202 202, grid_oracle_203 203,
    grid_oracle_204 204, grid_oracle_205 205, grid_oracle_206 206, grid_oracle_207 207, grid_oracle_208 208, grid_oracle_209 209,
    grid_oracle_210 210, grid_oracle_211 211, grid_oracle_212 212, grid_oracle_213 213, grid_oracle_214 214, grid_oracle_215 215,
    grid_oracle_216 216, grid_oracle_217 217, grid_oracle_218 218, grid_oracle_219 219, grid_oracle_220 220, grid_oracle_221 221,
    grid_oracle_222 222, grid_oracle_223 223, grid_oracle_224 224, grid_oracle_225 225, grid_oracle_226 226, grid_oracle_227 227,
    grid_oracle_228 228, grid_oracle_229 229, grid_oracle_230 230, grid_oracle_231 231, grid_oracle_232 232, grid_oracle_233 233,
    grid_oracle_234 234, grid_oracle_235 235, grid_oracle_236 236, grid_oracle_237 237, grid_oracle_238 238, grid_oracle_239 239,
    grid_oracle_240 240, grid_oracle_241 241, grid_oracle_242 242, grid_oracle_243 243, grid_oracle_244 244, grid_oracle_245 245,
    grid_oracle_246 246, grid_oracle_247 247, grid_oracle_248 248, grid_oracle_249 249, grid_oracle_250 250, grid_oracle_251 251,
    grid_oracle_252 252, grid_oracle_253 253, grid_oracle_254 254, grid_oracle_255 255,
);

/// Fast item 18: 128 cases, one per test (two engines per case).
macro_rules! redaction_tests {
    ($($name:ident $n:literal,)+) => {
        $( #[test] fn $name() { run_redaction(FAST, 1, 0x7ed0_0000 + $n); } )+
    };
}

redaction_tests!(
    redaction_property_000 0, redaction_property_001 1, redaction_property_002 2, redaction_property_003 3, redaction_property_004 4,
    redaction_property_005 5, redaction_property_006 6, redaction_property_007 7, redaction_property_008 8, redaction_property_009 9,
    redaction_property_010 10, redaction_property_011 11, redaction_property_012 12, redaction_property_013 13, redaction_property_014 14,
    redaction_property_015 15, redaction_property_016 16, redaction_property_017 17, redaction_property_018 18, redaction_property_019 19,
    redaction_property_020 20, redaction_property_021 21, redaction_property_022 22, redaction_property_023 23, redaction_property_024 24,
    redaction_property_025 25, redaction_property_026 26, redaction_property_027 27, redaction_property_028 28, redaction_property_029 29,
    redaction_property_030 30, redaction_property_031 31, redaction_property_032 32, redaction_property_033 33, redaction_property_034 34,
    redaction_property_035 35, redaction_property_036 36, redaction_property_037 37, redaction_property_038 38, redaction_property_039 39,
    redaction_property_040 40, redaction_property_041 41, redaction_property_042 42, redaction_property_043 43, redaction_property_044 44,
    redaction_property_045 45, redaction_property_046 46, redaction_property_047 47, redaction_property_048 48, redaction_property_049 49,
    redaction_property_050 50, redaction_property_051 51, redaction_property_052 52, redaction_property_053 53, redaction_property_054 54,
    redaction_property_055 55, redaction_property_056 56, redaction_property_057 57, redaction_property_058 58, redaction_property_059 59,
    redaction_property_060 60, redaction_property_061 61, redaction_property_062 62, redaction_property_063 63, redaction_property_064 64,
    redaction_property_065 65, redaction_property_066 66, redaction_property_067 67, redaction_property_068 68, redaction_property_069 69,
    redaction_property_070 70, redaction_property_071 71, redaction_property_072 72, redaction_property_073 73, redaction_property_074 74,
    redaction_property_075 75, redaction_property_076 76, redaction_property_077 77, redaction_property_078 78, redaction_property_079 79,
    redaction_property_080 80, redaction_property_081 81, redaction_property_082 82, redaction_property_083 83, redaction_property_084 84,
    redaction_property_085 85, redaction_property_086 86, redaction_property_087 87, redaction_property_088 88, redaction_property_089 89,
    redaction_property_090 90, redaction_property_091 91, redaction_property_092 92, redaction_property_093 93, redaction_property_094 94,
    redaction_property_095 95, redaction_property_096 96, redaction_property_097 97, redaction_property_098 98, redaction_property_099 99,
    redaction_property_100 100, redaction_property_101 101, redaction_property_102 102, redaction_property_103 103, redaction_property_104 104,
    redaction_property_105 105, redaction_property_106 106, redaction_property_107 107, redaction_property_108 108, redaction_property_109 109,
    redaction_property_110 110, redaction_property_111 111, redaction_property_112 112, redaction_property_113 113, redaction_property_114 114,
    redaction_property_115 115, redaction_property_116 116, redaction_property_117 117, redaction_property_118 118, redaction_property_119 119,
    redaction_property_120 120, redaction_property_121 121, redaction_property_122 122, redaction_property_123 123, redaction_property_124 124,
    redaction_property_125 125, redaction_property_126 126, redaction_property_127 127,
);

mod slow {
    use super::*;

    /// Slow item 1: 10,000 cases on the domain 0..64 with 6 subjects and up to 200 batches, as 50 tests of 200
    /// cases: a case costs about 0.85 s of CPU in a debug build (most of it the as-of read of every cell at every
    /// revision), so each test stays inside the slow profile's 600 s limit (spec 11 §5.2) and nextest spreads
    /// them over the cores.
    macro_rules! slow_grid {
        ($($name:ident $n:literal,)+) => {
            $( #[test] fn $name() { run_grid(Domain { cells: 64, subjects: 6, max_batches: 200 }, 200, 0x5151_f000 + $n); } )+
        };
    }

    slow_grid!(
        grid_oracle_full_00 0, grid_oracle_full_01 1, grid_oracle_full_02 2, grid_oracle_full_03 3, grid_oracle_full_04 4,
        grid_oracle_full_05 5, grid_oracle_full_06 6, grid_oracle_full_07 7, grid_oracle_full_08 8, grid_oracle_full_09 9,
        grid_oracle_full_10 10, grid_oracle_full_11 11, grid_oracle_full_12 12, grid_oracle_full_13 13, grid_oracle_full_14 14,
        grid_oracle_full_15 15, grid_oracle_full_16 16, grid_oracle_full_17 17, grid_oracle_full_18 18, grid_oracle_full_19 19,
        grid_oracle_full_20 20, grid_oracle_full_21 21, grid_oracle_full_22 22, grid_oracle_full_23 23, grid_oracle_full_24 24,
        grid_oracle_full_25 25, grid_oracle_full_26 26, grid_oracle_full_27 27, grid_oracle_full_28 28, grid_oracle_full_29 29,
        grid_oracle_full_30 30, grid_oracle_full_31 31, grid_oracle_full_32 32, grid_oracle_full_33 33, grid_oracle_full_34 34,
        grid_oracle_full_35 35, grid_oracle_full_36 36, grid_oracle_full_37 37, grid_oracle_full_38 38, grid_oracle_full_39 39,
        grid_oracle_full_40 40, grid_oracle_full_41 41, grid_oracle_full_42 42, grid_oracle_full_43 43, grid_oracle_full_44 44,
        grid_oracle_full_45 45, grid_oracle_full_46 46, grid_oracle_full_47 47, grid_oracle_full_48 48, grid_oracle_full_49 49,
    );

    /// Slow item 5: the redaction property test with 2,000 cases, in 8 tests of 250.
    macro_rules! slow_redaction {
        ($($name:ident $n:literal,)+) => {
            $( #[test] fn $name() { run_redaction(FAST, 250, 0x7ed0_f000 + $n); } )+
        };
    }

    slow_redaction!(
        redaction_property_full_0 0, redaction_property_full_1 1, redaction_property_full_2 2,
        redaction_property_full_3 3, redaction_property_full_4 4, redaction_property_full_5 5,
        redaction_property_full_6 6, redaction_property_full_7 7,
    );
}
