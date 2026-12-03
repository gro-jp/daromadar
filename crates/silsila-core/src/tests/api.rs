//! The namespace API of `Graph`, store-level checks of `MemGraphStore`, the redaction body checks, and smaller
//! paths of the planner, queries, PPR and testkit that the scenario tests do not reach.

use std::collections::BTreeMap;
use std::sync::Arc;

use super::support::*;
use crate::config::SilsilaConfig;
use crate::plan::{Planned, plan_write};
use crate::store::{check_redacted_body, check_redacted_node};
use crate::testkit::{ContractEnv, FixtureSpec, SeqIdGen, bench};
use crate::{
    AppendOutcome, Cardinality, Confidence, Direction, EpochMs, Expand, FactObject, FactVersion,
    FactVersionBody, FactVersionId, GraphStore, Interval, Literal, MemGraphStore, NamespaceRecord,
    NeighbourQuery, NodeId, NodeRecord, Op, PprRequest, PredicateDef, Provenance, RedactFields,
    RedactRequest, RedactTicket, RedactionMark, Rev, RevisionBatch, RevisionInfo, RevisionKind,
    SilsilaError, StoreError, TemporalView, TxView, ValidView, ValueType, VersionCause, WriteBatch,
    visible,
};

#[tokio::test]
async fn namespaces_are_idempotent_by_name_and_cached() {
    let e = Env::new().await;
    let attrs = BTreeMap::from([("tenant".to_owned(), "a".to_owned())]);
    let a = e
        .graph
        .create_namespace(&ns_name("alpha"), attrs.clone())
        .await
        .unwrap();
    assert_eq!(
        e.graph
            .create_namespace(&ns_name("alpha"), attrs)
            .await
            .unwrap(),
        a
    );
    assert!(matches!(
        e.graph
            .create_namespace(&ns_name("alpha"), BTreeMap::new())
            .await,
        Err(SilsilaError::NamespaceConflict)
    ));
    assert_eq!(
        e.graph.lookup_namespace(&ns_name("alpha")).await.unwrap(),
        Some(a)
    );
    assert_eq!(
        e.graph.lookup_namespace(&ns_name("nope")).await.unwrap(),
        None
    );
    let names: Vec<String> = e
        .graph
        .list_namespaces()
        .await
        .unwrap()
        .into_iter()
        .map(|r| r.name.as_str().to_owned())
        .collect();
    assert_eq!(names, vec!["alpha", "test"]);
    let s1 = e.graph.space(a).await.unwrap();
    let s2 = e.graph.space(a).await.unwrap();
    assert!(Arc::ptr_eq(&s1, &s2), "cached");
    e.graph.evict(a);
    let s3 = e.graph.space(a).await.unwrap();
    assert!(!Arc::ptr_eq(&s1, &s3), "reloaded after evict");
    let ghost = crate::NamespaceId(uuid::Uuid::from_u128(5));
    assert!(matches!(
        e.graph.space(ghost).await,
        Err(SilsilaError::NamespaceNotFound(id)) if id == ghost
    ));
}

/// A store whose `load_namespace` fails with a backend error.
#[derive(Debug, Default)]
struct BrokenLoad(MemGraphStore);

#[async_trait::async_trait]
impl GraphStore for BrokenLoad {
    async fn create_namespace(
        &self,
        ns: &NamespaceRecord,
    ) -> Result<crate::CreateOutcome, StoreError> {
        self.0.create_namespace(ns).await
    }
    async fn namespace_by_name(
        &self,
        name: &crate::NamespaceName,
    ) -> Result<Option<NamespaceRecord>, StoreError> {
        self.0.namespace_by_name(name).await
    }
    async fn list_namespaces(&self) -> Result<Vec<NamespaceRecord>, StoreError> {
        self.0.list_namespaces().await
    }
    async fn head(&self, ns: crate::NamespaceId) -> Result<Rev, StoreError> {
        self.0.head(ns).await
    }
    async fn append_revision(&self, b: &RevisionBatch) -> Result<AppendOutcome, StoreError> {
        self.0.append_revision(b).await
    }
    async fn redact(&self, b: &RevisionBatch) -> Result<AppendOutcome, StoreError> {
        self.0.redact(b).await
    }
    async fn load_namespace(
        &self,
        _ns: crate::NamespaceId,
    ) -> Result<crate::NamespaceSnapshot, StoreError> {
        Err(StoreError::Backend("down".into()))
    }
    async fn revisions_since(
        &self,
        ns: crate::NamespaceId,
        after: Rev,
        limit: u32,
    ) -> Result<Vec<RevisionBatch>, StoreError> {
        self.0.revisions_since(ns, after, limit).await
    }
}

#[tokio::test]
async fn store_errors_on_load_surface_as_store_errors() {
    let store = Arc::new(BrokenLoad::default());
    let g = crate::Graph::new(
        store.clone(),
        Arc::new(crate::testkit::SimulatedClock::new(T0)),
        Arc::new(SeqIdGen::new()),
        SilsilaConfig::default(),
    );
    let ns = g
        .create_namespace(&ns_name("x"), BTreeMap::new())
        .await
        .unwrap();
    assert_eq!(store.head(ns).await.unwrap(), Rev(0));
    assert!(matches!(
        g.space(ns).await,
        Err(SilsilaError::Store(StoreError::Backend(_)))
    ));
}

#[tokio::test]
async fn a_foreign_redaction_with_the_same_key_is_a_duplicate() {
    let e = Env::new().await;
    e.define("t", Cardinality::Multi, ValueType::Text).await;
    let s = e.node("s").await;
    let r = e
        .write(vec![assert_op(s, "t", value(text_ref("x"), "e"), since(0))])
        .await;
    let v = r.ops[0].inserted[0];
    let foreign = e.twin_graph().space(e.space.id()).await.unwrap();
    let ticket = RedactTicket {
        id: "T-9".into(),
        reason: "leak".into(),
        marker: "[x]".into(),
    };
    let req = RedactRequest {
        ticket: ticket.clone(),
        source_id: "purge".into(),
        idempotency_key: Some("same".into()),
        versions: vec![v],
        expand: Expand::Exact,
        fields: RedactFields::ALL,
        nodes: vec![],
    };
    let first = foreign.redact(req.clone()).await.unwrap();
    assert!(first.changed);
    let dup = e.space.redact(req).await.unwrap();
    assert!(dup.deduplicated && dup.rev == first.rev);
    assert_eq!(
        e.space.scan_versions(None, 10),
        foreign.scan_versions(None, 10)
    );
}

#[tokio::test]
async fn planner_corner_cases() {
    let e = Env::new().await;
    e.define("p", Cardinality::Functional, ValueType::Int).await;
    let s = e.node("s").await;
    // The same key ensured twice in one batch is one node.
    let r = e
        .write(vec![
            Op::EnsureNode {
                kind: kind(),
                key: nkey("twice"),
            },
            Op::EnsureNode {
                kind: kind(),
                key: nkey("twice"),
            },
        ])
        .await;
    assert_eq!(r.ops[0].node, r.ops[1].node);
    assert!(!r.ops[0].no_op && r.ops[1].no_op);
    // A Retract of a version inserted earlier in the same batch removes the insert (ids are predictable with a
    // fresh SeqIdGen).
    let arena = e.space.arena();
    let ids = SeqIdGen::new();
    let first = FactVersionId(SeqIdGen::id(1));
    let batch = WriteBatch::new(
        "t",
        vec![
            assert_op(s, "p", value(lit(Literal::Int(1)), "e"), since(0)),
            Op::Retract {
                versions: vec![first, first],
            },
        ],
    );
    match plan_write(&arena, &batch, T0 + 100, &ids, &SilsilaConfig::default()).unwrap() {
        Planned::NoChange(r) => {
            assert!(r.ops[0].inserted.is_empty() && r.ops[1].closed.is_empty());
        }
        other => panic!("expected no change, got {other:?}"),
    }
}

#[tokio::test]
async fn neighbours_at_an_older_revision_skip_literals() {
    let e = Env::new().await;
    e.define("k", Cardinality::Multi, node_type()).await;
    e.define("t", Cardinality::Multi, ValueType::Text).await;
    let (a, b) = (e.node("a").await, e.node("b").await);
    e.write(vec![
        assert_op(a, "k", value(node_obj(b), "e"), since(0)),
        assert_op(a, "t", value(text_ref("lit"), "e"), since(0)),
    ])
    .await;
    let r = e.space.head();
    e.write(vec![assert_op(b, "t", value(text_ref("x"), "e"), since(0))])
        .await;
    let page = e
        .space
        .neighbours(&NeighbourQuery {
            node: a,
            direction: Direction::Both,
            predicates: None,
            view: TemporalView::as_of_rev(r, ValidView::All),
            limit: 10,
        })
        .unwrap();
    assert_eq!(page.edges.len(), 1);
    assert_eq!(page.edges[0].other, b);
    // A seed far below its push threshold is popped and skipped.
    let mut req = PprRequest::new(
        vec![(a, 1.0), (b, 1e-12)],
        TemporalView::valid_at(EpochMs(1)),
    );
    req.epsilon = 1e-3;
    let res = e.space.ppr(&req).unwrap();
    assert!((res.mass_settled + res.residual_total - 1.0).abs() < 1e-12);
}

fn body(id: u128, object: FactObject) -> FactVersionBody {
    FactVersionBody {
        id: FactVersionId(uuid::Uuid::from_u128(id)),
        subject: NodeId(uuid::Uuid::from_u128(1)),
        predicate: pn("p"),
        object,
        valid: Interval::since(EpochMs(0)),
        tx_from: Rev(1),
        confidence: Confidence::ONE,
        evidence_count: 1,
        evidence_at_ms: EpochMs(0),
        cause: VersionCause::Asserted,
        prior: None,
        provenance: Provenance {
            source_id: "src".into(),
            attributes: BTreeMap::from([
                ("a".to_owned(), "1".to_owned()),
                ("b".to_owned(), "2".to_owned()),
            ]),
        },
        redaction: None,
    }
}

#[test]
fn redacted_body_checks() {
    let text = FactObject::Literal(Literal::Text("x".into()));
    let old = body(9, text.clone());
    let mark = |object, source_id, keys: &[&str]| RedactionMark {
        rev: Rev(3),
        object,
        source_id,
        attribute_keys: keys.iter().map(|k| (*k).to_owned()).collect(),
    };
    let good = FactVersionBody {
        object: FactObject::Literal(Literal::Text("[r]".into())),
        provenance: Provenance {
            source_id: "[r]".into(),
            attributes: BTreeMap::from([
                ("a".to_owned(), "[r]".to_owned()),
                ("b".to_owned(), "2".to_owned()),
            ]),
        },
        redaction: Some(mark(true, true, &["a"])),
        ..old.clone()
    };
    assert_eq!(check_redacted_body(&old, &good, Rev(3)), Ok(()));
    let with = |f: &dyn Fn(&mut FactVersionBody)| {
        let mut b = good.clone();
        f(&mut b);
        check_redacted_body(&old, &b, Rev(3))
    };
    assert_eq!(with(&|b| b.redaction = None), Err("mark missing"));
    assert_eq!(
        check_redacted_body(&old, &good, Rev(4)),
        Err("mark revision")
    );
    assert_eq!(
        check_redacted_body(
            &FactVersionBody {
                tx_from: Rev(3),
                ..old.clone()
            },
            &good,
            Rev(3)
        ),
        Err("tx_from")
    );
    assert_eq!(
        check_redacted_body(&good, &good, Rev(3)),
        Err("already redacted")
    );
    assert_eq!(with(&|b| b.evidence_count = 2), Err("non-content field"));
    assert_eq!(
        with(&|b| b.object = FactObject::Literal(Literal::Int(0))),
        Err("object")
    );
    assert_eq!(
        with(&|b| b.redaction = Some(mark(false, true, &["a"]))),
        Err("object"),
        "object changed without the mark"
    );
    assert_eq!(
        with(&|b| {
            b.object = text.clone();
            b.redaction = Some(mark(false, false, &["a"]));
        }),
        Err("source_id")
    );
    assert_eq!(
        with(&|b| {
            b.provenance.attributes.insert("b".into(), "[r]".into());
        }),
        Err("attributes")
    );
    assert_eq!(
        with(&|b| {
            b.provenance.attributes.insert("c".into(), "3".into());
        }),
        Err("attributes")
    );
    assert_eq!(
        with(&|b| {
            b.provenance.attributes.insert("a".into(), "1".into());
            b.redaction = Some(mark(true, true, &["zz"]));
        }),
        Err("mark")
    );
    let unchanged = FactVersionBody {
        redaction: Some(mark(false, false, &[])),
        ..old.clone()
    };
    assert_eq!(check_redacted_body(&old, &unchanged, Rev(3)), Err("mark"));
    // A node object is never replaced.
    let node = body(9, FactObject::Node(NodeId(uuid::Uuid::from_u128(2))));
    let node_marked = FactVersionBody {
        redaction: Some(mark(true, false, &[])),
        ..node.clone()
    };
    assert_eq!(
        check_redacted_body(&node, &node_marked, Rev(3)),
        Err("object")
    );
    // Nodes.
    let n = NodeRecord {
        id: NodeId(uuid::Uuid::from_u128(2)),
        kind: kind(),
        key: nkey("k"),
        created_rev: Rev(1),
        redacted_rev: None,
    };
    let red = NodeRecord {
        key: nkey("[r]:2"),
        redacted_rev: Some(Rev(3)),
        ..n.clone()
    };
    assert_eq!(check_redacted_node(&n, &red, Rev(3)), Ok(()));
    assert_eq!(
        check_redacted_node(&red, &red, Rev(3)),
        Err("already redacted")
    );
    assert_eq!(check_redacted_node(&n, &red, Rev(4)), Err("redacted_rev"));
    let moved = NodeRecord {
        created_rev: Rev(2),
        ..red
    };
    assert_eq!(
        check_redacted_node(&n, &moved, Rev(3)),
        Err("non-content field")
    );
}

fn rinfo(rev: u64, kind: RevisionKind) -> RevisionInfo {
    RevisionInfo {
        rev: Rev(rev),
        committed_at_ms: EpochMs(T0 + 10),
        kind,
        source_id: "t".into(),
        idempotency_key: None,
        attributes: BTreeMap::new(),
    }
}

#[tokio::test]
async fn mem_store_rejects_duplicates_within_a_batch() {
    let store = MemGraphStore::new();
    let rec = NamespaceRecord {
        id: crate::NamespaceId(uuid::Uuid::from_u128(1)),
        name: ns_name("m"),
        created_at_ms: EpochMs(T0),
        attributes: BTreeMap::new(),
    };
    store.create_namespace(&rec).await.unwrap();
    // A second namespace with the same id under another name.
    let clash = NamespaceRecord {
        name: ns_name("m2"),
        ..rec.clone()
    };
    assert!(matches!(
        store.create_namespace(&clash).await,
        Err(StoreError::Integrity(_))
    ));
    let pdef = PredicateDef {
        name: pn("p"),
        cardinality: Cardinality::Multi,
        value_type: ValueType::Text,
        description: String::new(),
        defined_rev: Rev(1),
    };
    let node = |n: u128, key: &str| NodeRecord {
        id: NodeId(uuid::Uuid::from_u128(n)),
        kind: kind(),
        key: nkey(key),
        created_rev: Rev(1),
        redacted_rev: None,
    };
    let base = || {
        let mut b = RevisionBatch::empty(rec.id, rinfo(1, RevisionKind::Write));
        b.predicates = vec![pdef.clone()];
        b.nodes = vec![node(1, "a")];
        b
    };
    let mut twice_pred = base();
    twice_pred.predicates.push(pdef.clone());
    let mut twice_key = base();
    twice_key.nodes.push(node(2, "a"));
    let mut twice_id = base();
    let v = FactVersionBody {
        tx_from: Rev(1),
        ..body(10, FactObject::Literal(Literal::Text("x".into())))
    };
    twice_id.inserts = vec![v.clone(), v.clone()];
    let mut redacted_node = base();
    redacted_node.nodes[0].redacted_rev = Some(Rev(1));
    let mut bad_mark = base();
    bad_mark.inserts = vec![FactVersionBody {
        redaction: Some(RedactionMark {
            rev: Rev(1),
            object: false,
            source_id: true,
            attribute_keys: vec![],
        }),
        ..v.clone()
    }];
    for (what, b) in [
        ("predicate twice", twice_pred),
        ("key twice", twice_key),
        ("version id twice", twice_id),
        ("node born redacted", redacted_node),
        ("mark of a write revision", bad_mark),
    ] {
        assert!(
            matches!(
                store.append_revision(&b).await,
                Err(StoreError::Integrity(_))
            ),
            "{what}"
        );
    }
    let mut ok = base();
    ok.nodes.push(node(2, "b"));
    ok.inserts = vec![v.clone()];
    store.append_revision(&ok).await.unwrap();
    // Redaction batches: a version listed twice, or a node key that another node holds.
    let red = |b: FactVersionBody| FactVersionBody {
        provenance: Provenance {
            source_id: "[r]".into(),
            ..b.provenance.clone()
        },
        redaction: Some(RedactionMark {
            rev: Rev(2),
            object: false,
            source_id: true,
            attribute_keys: vec![],
        }),
        ..b
    };
    let kind_r = RevisionKind::Redaction {
        ticket_id: "T".into(),
        reason: "r".into(),
    };
    let mut twice = RevisionBatch::empty(rec.id, rinfo(2, kind_r.clone()));
    twice.redacted = vec![red(v.clone()), red(v.clone())];
    assert!(matches!(
        store.redact(&twice).await,
        Err(StoreError::Integrity(_))
    ));
    let mut taken = RevisionBatch::empty(rec.id, rinfo(2, kind_r));
    taken.redacted_nodes = vec![NodeRecord {
        key: nkey("b"),
        redacted_rev: Some(Rev(2)),
        ..node(1, "a")
    }];
    assert!(matches!(
        store.redact(&taken).await,
        Err(StoreError::Integrity(_))
    ));
    assert_eq!(store.head(rec.id).await.unwrap(), Rev(1));
    assert_eq!(store.append_count(), 1);
    // revisions_since past the head, and from the middle.
    assert!(
        store
            .revisions_since(rec.id, Rev(5), 10)
            .await
            .unwrap()
            .is_empty()
    );
    assert_eq!(
        store
            .revisions_since(rec.id, Rev(0), 1)
            .await
            .unwrap()
            .len(),
        1
    );
}

#[test]
fn visibility_predicate() {
    let v = FactVersion {
        body: Arc::new(FactVersionBody {
            tx_from: Rev(2),
            valid: iv(0, 10),
            ..body(1, FactObject::Literal(Literal::Int(1)))
        }),
        tx_to: Some(Rev(4)),
    };
    assert!(!visible(&v, Rev(1), &ValidView::All));
    assert!(visible(&v, Rev(2), &ValidView::At(EpochMs(0))));
    assert!(visible(&v, Rev(3), &ValidView::Overlapping(iv(9, 20))));
    assert!(!visible(&v, Rev(3), &ValidView::At(EpochMs(10))));
    assert!(!visible(&v, Rev(4), &ValidView::All));
    assert_eq!(
        TemporalView::as_of_time(EpochMs(5), ValidView::All).tx,
        TxView::AsOfTime(EpochMs(5))
    );
}

#[tokio::test]
async fn bench_workloads_run_on_a_tiny_fixture() {
    let spec = FixtureSpec {
        nodes: 30,
        node_edges: 60,
        literal_facts: 30,
        batch_ops: 40,
        ..FixtureSpec::BENCH
    };
    let env = bench::setup(&spec).await.unwrap();
    assert_eq!(env.nodes.len(), 30);
    assert_eq!(env.seeds.len(), 20);
    assert!(format!("{env:?}").contains("BenchEnv"));
    let cur = bench::ppr_push_current(&env).unwrap();
    assert!((cur.mass_settled + cur.residual_total - 1.0).abs() <= 1e-9);
    assert_eq!(bench::ppr_push_as_of(&env).unwrap().rev, env.half_head());
    let reference = bench::ppr_reference(&env).unwrap();
    assert!(reference.converged);
    assert_eq!(
        bench::ppr_reference_as_of(&env).unwrap().rev,
        env.half_head()
    );
    let overlap = bench::top_k_overlap(&cur.scores, &reference.scores, 5);
    assert!((0.0..=1.0).contains(&overlap));
    assert_eq!(bench::top_k_overlap(&[], &[], 5), 1.0);
    bench::facts_current_sp(&env, 1).unwrap();
    bench::facts_as_of(&env, 2).unwrap();
    assert!(bench::write_100_asserts(&env, 1).await.unwrap().changed);
    // The contract environment prints without its store, and a skipped case does nothing.
    let ce = ContractEnv {
        store: Arc::new(MemGraphStore::new()),
        nonce: "n1".into(),
    };
    assert!(format!("{ce:?}").contains("n1"));
    crate::testkit::contract::run_case(None, |_env| async { panic!("must not run") }).await;
}

#[test]
fn bench_report_lists_every_timing_against_its_target() {
    use std::time::Duration;
    let ms = Duration::from_millis;
    let timings = vec![
        bench::Timing {
            name: "ppr_push_current",
            target_p95: Some(ms(20)),
            samples: (1..=100).map(ms).collect(),
        },
        bench::Timing {
            name: "write_100_asserts",
            target_p95: Some(ms(5)),
            samples: vec![ms(1)],
        },
        bench::Timing {
            name: "facts_as_of",
            target_p95: None,
            samples: vec![],
        },
    ];
    let run = bench::RunInfo {
        machine: "test box".into(),
        profile: "release",
        percent: 1,
        fixture: "10 nodes".into(),
        notes: vec!["note a".into()],
    };
    let md = bench::report(&run, &timings);
    assert!(md.starts_with(
        "### Run on test box\n\n- build: release; fixture: 1 % of `FixtureSpec::BENCH`, 10 nodes\n- note a\n\n"
    ));
    assert!(md.contains("| `ppr_push_current` | 100 | 50ms | 95ms | ≤ 20ms | no |\n"));
    assert!(md.contains("| `write_100_asserts` | 1 | 1ms | 1ms | ≤ 5ms | yes |\n"));
    assert!(md.contains("| `facts_as_of` | 0 | 0ns | 0ns | report only | - |\n"));
    // Nearest rank: the first sample at p0, the last at p100.
    assert_eq!(timings[0].percentile(0), ms(1));
    assert_eq!(timings[0].percentile(100), ms(100));
}
