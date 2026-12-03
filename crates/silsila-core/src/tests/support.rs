//! Shared helpers of the engine tests.

use std::collections::BTreeMap;
use std::sync::Arc;

use crate::testkit::{SeqIdGen, SimulatedClock};
use crate::{
    Cardinality, Confidence, EpochMs, FactObject, FactObjectRef, FactQuery, FactVersion, Graph,
    Interval, Literal, MemGraphStore, NamespaceName, NewValue, NodeId, NodeKey, NodeKind, NodeRef,
    ObjectSelector, Op, PredicateName, Provenance, Rev, SilsilaConfig, Space, TemporalView, TxView,
    ValidView, ValueType, WriteBatch, WriteResult,
};

/// Start of the test clock: 2026-01-01T00:00:00Z.
pub(crate) const T0: i64 = 1_767_225_600_000;

pub(crate) struct Env {
    pub(crate) store: Arc<MemGraphStore>,
    pub(crate) clock: Arc<SimulatedClock>,
    pub(crate) ids: Arc<SeqIdGen>,
    pub(crate) graph: Graph,
    pub(crate) space: Arc<Space>,
}

impl Env {
    pub(crate) async fn new() -> Env {
        Self::with_config(SilsilaConfig::default()).await
    }

    pub(crate) async fn with_config(cfg: SilsilaConfig) -> Env {
        let store = Arc::new(MemGraphStore::new());
        let clock = Arc::new(SimulatedClock::new(T0));
        let ids = Arc::new(SeqIdGen::new());
        let graph = Graph::new(store.clone(), clock.clone(), ids.clone(), cfg);
        let ns = graph
            .create_namespace(&ns_name("test"), BTreeMap::new())
            .await
            .unwrap();
        let space = graph.space(ns).await.unwrap();
        Env {
            store,
            clock,
            ids,
            graph,
            space,
        }
    }

    /// A second `Graph` over the same store (another process, or a reload).
    pub(crate) fn twin_graph(&self) -> Graph {
        Graph::new(
            self.store.clone(),
            self.clock.clone(),
            self.ids.clone(),
            SilsilaConfig::default(),
        )
    }

    pub(crate) async fn write(&self, ops: Vec<Op>) -> WriteResult {
        self.clock.advance_ms(1);
        self.space
            .write(WriteBatch::new("test", ops))
            .await
            .unwrap()
    }

    pub(crate) async fn node(&self, key: &str) -> NodeId {
        let r = self
            .write(vec![Op::EnsureNode {
                kind: kind(),
                key: nkey(key),
            }])
            .await;
        r.ops[0].node.unwrap()
    }

    /// `committed_at_ms` of revision `r` (the `evidence_at_ms` of versions with new evidence at `r`).
    pub(crate) fn time_of(&self, r: u64) -> EpochMs {
        self.space.time_of_rev(Rev(r)).unwrap()
    }

    pub(crate) async fn define(&self, name: &str, card: Cardinality, vt: ValueType) {
        self.write(vec![define(name, card, vt)]).await;
    }

    /// Objects of `facts(s, p, view)` in query order.
    pub(crate) fn objects(&self, s: NodeId, p: &str, view: TemporalView) -> Vec<FactObject> {
        self.facts(s, p, view)
            .into_iter()
            .map(|v| v.body.object.clone())
            .collect()
    }

    pub(crate) fn facts(&self, s: NodeId, p: &str, view: TemporalView) -> Vec<FactVersion> {
        self.space
            .facts(&FactQuery {
                subject: Some(s),
                predicate: Some(pn(p)),
                object: None,
                view,
                limit: 10_000,
            })
            .unwrap()
            .facts
    }
}

pub(crate) fn ns_name(s: &str) -> NamespaceName {
    NamespaceName::new(s).unwrap()
}

pub(crate) fn pn(s: &str) -> PredicateName {
    PredicateName::new(s).unwrap()
}

pub(crate) fn kind() -> NodeKind {
    NodeKind::new("Thing").unwrap()
}

pub(crate) fn nkey(s: &str) -> NodeKey {
    NodeKey::new(s).unwrap()
}

pub(crate) fn iv(from: i64, to: i64) -> Interval {
    Interval::new(EpochMs(from), Some(EpochMs(to))).unwrap()
}

pub(crate) fn since(from: i64) -> Interval {
    Interval::since(EpochMs(from))
}

pub(crate) fn at(t: i64) -> TemporalView {
    TemporalView::valid_at(EpochMs(t))
}

pub(crate) fn as_of(r: u64, t: i64) -> TemporalView {
    TemporalView::as_of_rev(Rev(r), ValidView::At(EpochMs(t)))
}

pub(crate) fn all_at(tx: TxView) -> TemporalView {
    TemporalView {
        tx,
        valid: ValidView::All,
    }
}

pub(crate) fn text(s: &str) -> FactObject {
    FactObject::Literal(Literal::Text(s.into()))
}

pub(crate) fn node_obj(n: NodeId) -> FactObjectRef {
    FactObjectRef::Node(NodeRef::Id(n))
}

pub(crate) fn lit(l: Literal) -> FactObjectRef {
    FactObjectRef::Literal(l)
}

pub(crate) fn text_ref(s: &str) -> FactObjectRef {
    FactObjectRef::Literal(Literal::Text(s.into()))
}

pub(crate) fn value(o: FactObjectRef, src: &str) -> NewValue {
    NewValue::new(o, Provenance::new(src))
}

pub(crate) fn value_conf(o: FactObjectRef, src: &str, c: f32) -> NewValue {
    NewValue {
        object: o,
        confidence: Confidence::new(c).unwrap(),
        provenance: Provenance::new(src),
    }
}

pub(crate) fn define(name: &str, card: Cardinality, vt: ValueType) -> Op {
    Op::DefinePredicate {
        name: pn(name),
        cardinality: card,
        value_type: vt,
        description: String::new(),
    }
}

pub(crate) fn node_type() -> ValueType {
    ValueType::Node { kind: None }
}

pub(crate) fn assert_op(s: NodeId, p: &str, v: NewValue, valid: Interval) -> Op {
    Op::Assert {
        subject: NodeRef::Id(s),
        predicate: pn(p),
        value: v,
        valid,
    }
}

pub(crate) fn correct(
    s: NodeId,
    p: &str,
    replace: ObjectSelector,
    with: Option<NewValue>,
    valid: Interval,
) -> Op {
    Op::Correct {
        subject: NodeRef::Id(s),
        predicate: pn(p),
        replace,
        with,
        valid,
    }
}

pub(crate) fn end(s: NodeId, p: &str, object: ObjectSelector, t: i64) -> Op {
    Op::End {
        subject: NodeRef::Id(s),
        predicate: pn(p),
        object,
        at: EpochMs(t),
    }
}

pub(crate) fn retract_matching(s: NodeId, p: &str, object: ObjectSelector) -> Op {
    Op::RetractMatching {
        subject: NodeRef::Id(s),
        predicate: pn(p),
        object,
    }
}

/// One row of a version table (spec 03 fast item 3): (object, valid, tx_from, tx_to, cause, prior,
/// evidence_count, evidence_at_ms).
pub(crate) type Row = (
    FactObject,
    Interval,
    u64,
    Option<u64>,
    crate::VersionCause,
    Option<crate::FactVersionId>,
    u32,
    EpochMs,
);

pub(crate) fn rows(h: &[FactVersion]) -> Vec<Row> {
    h.iter()
        .map(|v| {
            let b = &v.body;
            (
                b.object.clone(),
                b.valid,
                b.tx_from.0,
                v.tx_to.map(|r| r.0),
                b.cause,
                b.prior,
                b.evidence_count,
                b.evidence_at_ms,
            )
        })
        .collect()
}
