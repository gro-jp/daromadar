//! Redaction rules (spec 03 fast item 16), semantics (item 17) and `MemGraphStore` faults on `redact` (item 19).

use std::collections::BTreeSet;

use super::support::*;
use crate::arena::Arena;
use crate::redact::{PlannedRedaction, plan_redaction};
use crate::store::Fault;
use crate::{
    AttrSelector, Cardinality, DEFAULT_MARKER, EpochMs, Expand, F64, FactObject, FactObjectRef,
    FactQuery, FactVersion, FactVersionId, Literal, NewValue, NodeId, NodeLookup, ObjectSelector,
    Op, OpError, PprRequest, Provenance, RedactFields, RedactRequest, RedactResult, RedactTicket,
    Rev, RevisionKind, SilsilaError, StoreError, TemporalView, TxView, ValidView, ValueType,
    VersionCause, WriteBatch,
};

fn ticket() -> RedactTicket {
    RedactTicket {
        id: "T-1".into(),
        reason: "leaked value".into(),
        marker: DEFAULT_MARKER.into(),
    }
}

fn req(versions: Vec<FactVersionId>, expand: Expand, fields: RedactFields) -> RedactRequest {
    RedactRequest {
        ticket: ticket(),
        source_id: "purge".into(),
        idempotency_key: None,
        versions,
        expand,
        fields,
        nodes: Vec::new(),
    }
}

fn prov(src: &str, attrs: &[(&str, &str)]) -> Provenance {
    let mut p = Provenance::new(src);
    for (k, v) in attrs {
        p.attributes.insert((*k).into(), (*v).into());
    }
    p
}

fn with_prov(o: FactObjectRef, p: Provenance) -> NewValue {
    NewValue::new(o, p)
}

/// A space with predicates of every value type and nodes s, s2, b.
async fn env() -> (Env, NodeId, NodeId, NodeId) {
    let e = Env::new().await;
    e.write(vec![
        define("name", Cardinality::Functional, ValueType::Text),
        define("tags", Cardinality::Multi, ValueType::Text),
        define("n_int", Cardinality::Functional, ValueType::Int),
        define("n_float", Cardinality::Functional, ValueType::Float),
        define("n_bool", Cardinality::Functional, ValueType::Bool),
        define("n_time", Cardinality::Functional, ValueType::Time),
        define("knows", Cardinality::Multi, node_type()),
    ])
    .await;
    let (s, s2, b) = (e.node("s").await, e.node("s2").await, e.node("b").await);
    (e, s, s2, b)
}

/// The stored version with this id.
fn stored(e: &Env, id: FactVersionId) -> FactVersion {
    e.space
        .scan_versions(None, 10_000)
        .into_iter()
        .find(|v| v.body.id == id)
        .unwrap()
}

/// The single version a one-op write inserted.
async fn insert(e: &Env, op: Op) -> FactVersionId {
    let r = e.write(vec![op]).await;
    assert_eq!(r.ops[0].inserted.len(), 1, "{r:?}");
    r.ops[0].inserted[0]
}

#[tokio::test]
async fn replacement_table() {
    let (e, s, _, b) = env().await;
    let p = || prov("src-secret", &[("a", "attr-secret"), ("b", "keep")]);
    let text = insert(
        &e,
        assert_op(s, "name", with_prov(text_ref("secret"), p()), since(0)),
    )
    .await;
    let int = insert(
        &e,
        assert_op(s, "n_int", with_prov(lit(Literal::Int(42)), p()), since(0)),
    )
    .await;
    let float = insert(
        &e,
        assert_op(
            s,
            "n_float",
            with_prov(lit(Literal::Float(F64::new(2.5).unwrap())), p()),
            since(0),
        ),
    )
    .await;
    let boolean = insert(
        &e,
        assert_op(
            s,
            "n_bool",
            with_prov(lit(Literal::Bool(true)), p()),
            since(0),
        ),
    )
    .await;
    let time = insert(
        &e,
        assert_op(
            s,
            "n_time",
            with_prov(lit(Literal::Time(EpochMs(99))), p()),
            since(0),
        ),
    )
    .await;
    let node = insert(
        &e,
        assert_op(s, "knows", with_prov(node_obj(b), p()), since(0)),
    )
    .await;
    let fields = RedactFields {
        object: true,
        source_id: true,
        attributes: AttrSelector::Only(BTreeSet::from(["a".to_owned()])),
    };
    let all = vec![text, int, float, boolean, time, node];
    let r = e
        .space
        .redact(req(all.clone(), Expand::Exact, fields))
        .await
        .unwrap();
    let mut sorted = all.clone();
    sorted.sort();
    assert_eq!(r.redacted_versions, sorted);
    assert!(r.changed && !r.deduplicated && r.already_redacted.is_empty());
    assert_eq!(r.rev, e.space.head());
    assert_eq!(
        e.space.revision(r.rev).unwrap().kind,
        RevisionKind::Redaction {
            ticket_id: "T-1".into(),
            reason: "leaked value".into()
        }
    );
    let expect = [
        (
            text,
            FactObject::Literal(Literal::Text(DEFAULT_MARKER.into())),
            true,
        ),
        (int, FactObject::Literal(Literal::Int(0)), true),
        (
            float,
            FactObject::Literal(Literal::Float(F64::new(0.0).unwrap())),
            true,
        ),
        (boolean, FactObject::Literal(Literal::Bool(false)), true),
        (time, FactObject::Literal(Literal::Time(EpochMs(0))), true),
        (node, FactObject::Node(b), false),
    ];
    for (id, object, object_marked) in expect {
        let v = stored(&e, id);
        assert_eq!(v.body.object, object);
        assert_eq!(v.body.provenance.source_id, DEFAULT_MARKER);
        assert_eq!(v.body.provenance.attributes["a"], DEFAULT_MARKER);
        assert_eq!(v.body.provenance.attributes["b"], "keep");
        let m = v.body.redaction.clone().unwrap();
        assert_eq!(
            (m.rev, m.object, m.source_id, m.attribute_keys),
            (r.rev, object_marked, true, vec!["a".to_owned()])
        );
        // Identity, interval, tx and evidence unchanged; still visible.
        assert_eq!(v.tx_to, None);
        assert_eq!(v.body.valid, since(0));
        assert_eq!(v.body.cause, VersionCause::Asserted);
    }
    assert_eq!(e.space.stats().current_versions, 6);
    let rc = e.space.revision_changes(r.rev).unwrap();
    assert_eq!(rc.redacted.len(), 6);
    assert!(rc.inserted.is_empty() && rc.closed.is_empty());
}

#[tokio::test]
async fn attribute_selectors_and_skipped_targets() {
    let (e, s, _, b) = env().await;
    let attrs = [("a", "1"), ("b", "2"), ("c", "3")];
    let mut ids = Vec::new();
    for (i, o) in ["w", "x", "y", "z"].iter().enumerate() {
        let iv = iv(i as i64 * 10, i as i64 * 10 + 5);
        ids.push(
            insert(
                &e,
                assert_op(s, "tags", with_prov(text_ref(o), prov("src", &attrs)), iv),
            )
            .await,
        );
    }
    let selectors = [
        (AttrSelector::None, vec![]),
        (AttrSelector::All, vec!["a", "b", "c"]),
        (
            AttrSelector::Only(BTreeSet::from(["b".to_owned(), "zz".to_owned()])),
            vec!["b"],
        ),
        (
            AttrSelector::AllExcept(BTreeSet::from(["a".to_owned()])),
            vec!["b", "c"],
        ),
    ];
    for (id, (sel, keys)) in ids.iter().zip(selectors) {
        let fields = RedactFields {
            object: false,
            source_id: keys.is_empty(),
            attributes: sel,
        };
        let r = e
            .space
            .redact(req(vec![*id], Expand::Exact, fields))
            .await
            .unwrap();
        assert_eq!(r.redacted_versions, vec![*id]);
        let v = stored(&e, *id);
        let m = v.body.redaction.clone().unwrap();
        assert_eq!(m.attribute_keys, keys);
        assert!(!m.object, "object not selected");
        for (k, val) in &attrs {
            let want = if keys.contains(k) {
                DEFAULT_MARKER
            } else {
                val
            };
            assert_eq!(v.body.provenance.attributes[*k], want);
        }
    }
    // A node-object version with nothing selected that would change is skipped.
    let edge = insert(
        &e,
        assert_op(s, "knows", value(node_obj(b), "src"), since(0)),
    )
    .await;
    let head = e.space.head();
    let nothing = RedactFields {
        object: true,
        source_id: false,
        attributes: AttrSelector::All,
    };
    let r = e
        .space
        .redact(req(vec![edge], Expand::Exact, nothing))
        .await
        .unwrap();
    assert!(!r.changed && r.redacted_versions.is_empty() && r.already_redacted.is_empty());
    assert_eq!((r.rev, e.space.head()), (head, head));
    assert!(stored(&e, edge).body.redaction.is_none());
}

#[tokio::test]
async fn node_keys_are_replaced_and_the_old_key_is_free() {
    let (e, s, _, b) = env().await;
    e.write(vec![assert_op(
        s,
        "knows",
        value(node_obj(b), "e"),
        since(0),
    )])
    .await;
    let mut r = req(vec![], Expand::Exact, RedactFields::ALL);
    r.nodes = vec![b, b];
    let out = e.space.redact(r.clone()).await.unwrap();
    assert_eq!(out.redacted_nodes, vec![b]);
    let rec = e
        .space
        .node(&NodeLookup::Id(b), TxView::Current)
        .unwrap()
        .unwrap();
    assert_eq!(rec.key.as_str(), format!("{DEFAULT_MARKER}:{b}"));
    assert_eq!(rec.redacted_rev, Some(out.rev));
    let old = NodeLookup::Key {
        kind: kind(),
        key: nkey("b"),
    };
    for tx in [TxView::Current, TxView::AsOfRev(Rev(2))] {
        assert_eq!(e.space.node(&old, tx).unwrap(), None);
    }
    // The edge to b is unchanged; a later Ensure with the old key creates a new node.
    assert_eq!(e.objects(s, "knows", at(0)), vec![FactObject::Node(b)]);
    let fresh = e.node("b").await;
    assert_ne!(fresh, b);
    // A second redaction of the node is reported, not repeated.
    let again = e.space.redact(r).await.unwrap();
    assert_eq!(again.already_redacted_nodes, vec![b]);
    assert!(!again.changed);
    let rc = e.space.revision_changes(out.rev).unwrap();
    assert_eq!(rc.redacted_nodes.len(), 1);
}

#[tokio::test]
async fn same_object_expansion_covers_copies_in_any_tx_state() {
    let (e, s, s2, _) = env().await;
    let x = || text_ref("x");
    let v1 = insert(&e, assert_op(s, "name", value(x(), "e1"), since(0))).await;
    // Trimmed remainders [0,5) and [10,∞) of x around y.
    e.write(vec![assert_op(
        s,
        "name",
        value(text_ref("y"), "e1"),
        iv(5, 10),
    )])
    .await;
    // Ended: x [10,∞) ends at 20.
    e.write(vec![end(s, "name", ObjectSelector::Exactly(x()), 20)])
        .await;
    // Reaffirmed: x [0,5) from another source.
    e.write(vec![assert_op(s, "name", value(x(), "e2"), iv(1, 2))])
        .await;
    // Merged: x over [-5, 1) touches the reaffirmed [0, 5).
    e.write(vec![assert_op(s, "name", value(x(), "e3"), iv(-5, 1))])
        .await;
    // The same object under another predicate and another subject is not covered.
    let other_p = insert(&e, assert_op(s, "tags", value(x(), "e1"), since(0))).await;
    let other_s = insert(&e, assert_op(s2, "name", value(x(), "e1"), since(0))).await;
    let history = e.space.history(s, Some(&pn("name"))).unwrap();
    let causes: BTreeSet<_> = history
        .iter()
        .filter(|v| v.body.object == text("x"))
        .map(|v| format!("{:?}", v.body.cause))
        .collect();
    assert_eq!(
        causes,
        BTreeSet::from(["Asserted", "Trimmed", "Ended", "Reaffirmed", "Merged"].map(String::from))
    );
    let mut want: Vec<FactVersionId> = history
        .iter()
        .filter(|v| v.body.object == text("x"))
        .map(|v| v.body.id)
        .collect();
    want.sort();
    // Exact covers only the listed id.
    let exact = e
        .space
        .redact(req(vec![v1], Expand::Exact, RedactFields::ALL))
        .await
        .unwrap();
    assert_eq!(exact.redacted_versions, vec![v1]);
    // SameObject from an already redacted version adds nothing; from an unredacted copy it covers the rest.
    let from_redacted = e
        .space
        .redact(req(vec![v1], Expand::SameObject, RedactFields::ALL))
        .await
        .unwrap();
    assert_eq!(from_redacted.already_redacted, vec![v1]);
    assert!(!from_redacted.changed);
    let copy = *want.iter().find(|id| **id != v1).unwrap();
    let r = e
        .space
        .redact(req(vec![copy], Expand::SameObject, RedactFields::ALL))
        .await
        .unwrap();
    let rest: Vec<FactVersionId> = want.iter().copied().filter(|id| *id != v1).collect();
    assert_eq!(r.redacted_versions, rest);
    assert!(stored(&e, other_p).body.redaction.is_none());
    assert!(stored(&e, other_s).body.redaction.is_none());
    for id in &want {
        assert_eq!(stored(&e, *id).body.object, text(DEFAULT_MARKER));
    }
    e.space.verify_history().unwrap();
}

#[tokio::test]
async fn request_validation_dedupe_and_errors() {
    let (e, s, _, b) = env().await;
    let v = insert(
        &e,
        assert_op(s, "name", value(text_ref("x"), "e"), since(0)),
    )
    .await;
    let bad_ticket = |f: fn(&mut RedactTicket)| {
        let mut r = req(vec![v], Expand::Exact, RedactFields::ALL);
        f(&mut r.ticket);
        r
    };
    let cases: Vec<(RedactRequest, &str)> = vec![
        (bad_ticket(|t| t.id = String::new()), "ticket"),
        (bad_ticket(|t| t.id = "has space".into()), "ticket"),
        (bad_ticket(|t| t.id = "x".repeat(129)), "ticket"),
        (bad_ticket(|t| t.reason = String::new()), "reason"),
        (bad_ticket(|t| t.reason = "line\nbreak".into()), "reason"),
        (bad_ticket(|t| t.marker = String::new()), "marker"),
        (bad_ticket(|t| t.marker = "m".repeat(65)), "marker"),
        (
            RedactRequest {
                source_id: String::new(),
                ..req(vec![v], Expand::Exact, RedactFields::ALL)
            },
            "source_id",
        ),
        (
            RedactRequest {
                idempotency_key: Some("k".repeat(257)),
                ..req(vec![v], Expand::Exact, RedactFields::ALL)
            },
            "idempotency_key",
        ),
        (
            req(vec![v; 1_025], Expand::Exact, RedactFields::ALL),
            "limits",
        ),
        (
            RedactRequest {
                nodes: vec![b; 1_025],
                ..req(vec![], Expand::Exact, RedactFields::ALL)
            },
            "limits",
        ),
    ];
    for (r, want) in cases {
        match e.space.redact(r).await {
            Err(SilsilaError::InvalidRedaction { field }) => assert_eq!(field, want),
            other => panic!("{want}: {other:?}"),
        }
    }
    // Unknown or foreign ids: the index counts versions first, then nodes.
    let ghost = FactVersionId(uuid::Uuid::from_u128(4040));
    let r = e
        .space
        .redact(req(vec![v, ghost], Expand::Exact, RedactFields::ALL))
        .await;
    assert!(matches!(
        r,
        Err(SilsilaError::Op { index: 1, error: OpError::UnknownVersion(id) }) if id == ghost
    ));
    let mut r = req(vec![v], Expand::Exact, RedactFields::ALL);
    r.nodes = vec![b, NodeId(uuid::Uuid::from_u128(4041))];
    assert!(matches!(
        e.space.redact(r).await,
        Err(SilsilaError::Op {
            index: 2,
            error: OpError::UnknownNode
        })
    ));
    // A marker that collides with an existing key of the same kind.
    let collide = format!("{DEFAULT_MARKER}:{b}");
    e.write(vec![Op::EnsureNode {
        kind: kind(),
        key: nkey(&collide),
    }])
    .await;
    let mut r = req(vec![], Expand::Exact, RedactFields::ALL);
    r.nodes = vec![b];
    assert!(matches!(
        e.space.redact(r).await,
        Err(SilsilaError::InvalidRedaction { field: "marker" })
    ));
    // Nothing to change without a key: no revision; with a key: an empty Redaction revision, then dedupe.
    let head = e.space.head();
    let none = e
        .space
        .redact(req(vec![], Expand::Exact, RedactFields::ALL))
        .await
        .unwrap();
    assert_eq!((none.rev, none.changed), (head, false));
    let mut keyed = req(vec![], Expand::Exact, RedactFields::ALL);
    keyed.idempotency_key = Some("purge-1".into());
    let first = e.space.redact(keyed.clone()).await.unwrap();
    assert_eq!((first.rev, first.changed), (head.next(), false));
    assert!(matches!(
        e.space.revision(first.rev).unwrap().kind,
        RevisionKind::Redaction { .. }
    ));
    let again = e.space.redact(keyed).await.unwrap();
    assert_eq!(again, RedactResult::dedup(first.rev));
    // The redaction revision's key also dedupes a write batch, and the reverse.
    let w = e
        .space
        .write(WriteBatch::new("t", vec![]).with_key("purge-1"))
        .await
        .unwrap();
    assert!(w.deduplicated && w.rev == first.rev);
}

#[test]
fn expansion_over_the_limit_is_batch_too_large() {
    // 10,001 versions of one (subject, predicate, object), applied directly to an arena in one revision: one
    // listed version expands to more than 10,000 targets.
    let ns = crate::NamespaceId(uuid::Uuid::from_u128(1));
    let mut arena = Arena::new(crate::NamespaceRecord {
        id: ns,
        name: ns_name("bulk"),
        created_at_ms: EpochMs(T0),
        attributes: Default::default(),
    });
    let s = NodeId(uuid::Uuid::from_u128(2));
    let info = crate::RevisionInfo {
        rev: Rev(1),
        committed_at_ms: EpochMs(T0 + 100),
        kind: RevisionKind::Write,
        source_id: "bulk".into(),
        idempotency_key: None,
        attributes: Default::default(),
    };
    let mut batch = crate::RevisionBatch::empty(ns, info);
    batch.predicates = vec![crate::PredicateDef {
        name: pn("tags"),
        cardinality: Cardinality::Multi,
        value_type: ValueType::Text,
        description: String::new(),
        defined_rev: Rev(1),
    }];
    batch.nodes = vec![crate::NodeRecord {
        id: s,
        kind: kind(),
        key: nkey("s"),
        created_rev: Rev(1),
        redacted_rev: None,
    }];
    let (tags, x, src) = (pn("tags"), text("x"), Provenance::new("e"));
    batch.inserts = (0..10_001i64)
        .map(|i| crate::FactVersionBody {
            id: FactVersionId(uuid::Uuid::from_u128(1 << 64 | u128::try_from(i).unwrap())),
            subject: s,
            predicate: tags.clone(),
            object: x.clone(),
            valid: iv(2 * i, 2 * i + 1),
            tx_from: Rev(1),
            confidence: crate::Confidence::ONE,
            evidence_count: 1,
            evidence_at_ms: EpochMs(T0),
            cause: VersionCause::Asserted,
            prior: None,
            provenance: src.clone(),
            redaction: None,
        })
        .collect();
    let first = batch.inserts[0].id;
    arena.apply(batch).unwrap();
    let r = plan_redaction(
        &arena,
        &req(vec![first], Expand::SameObject, RedactFields::ALL),
        T0 + 200,
    );
    assert!(
        matches!(r, Err(SilsilaError::BatchTooLarge(10_001))),
        "{r:?}"
    );
    let exact = plan_redaction(
        &arena,
        &req(vec![first], Expand::Exact, RedactFields::ALL),
        T0 + 200,
    )
    .unwrap();
    assert!(matches!(exact, PlannedRedaction::Batch(..)));
}

/// Two engines with the same id sequence, so ids can be compared across them.
async fn twins() -> ((Env, NodeId), (Env, NodeId)) {
    let mut out = Vec::new();
    for _ in 0..2 {
        let (e, s, _, _) = env().await;
        e.write(vec![assert_op(
            s,
            "name",
            value(text_ref("x"), "e1"),
            since(0),
        )])
        .await;
        e.write(vec![assert_op(
            s,
            "name",
            value(text_ref("y"), "e1"),
            iv(5, 10),
        )])
        .await;
        out.push((e, s));
    }
    let b = out.pop().unwrap();
    let a = out.pop().unwrap();
    (a, b)
}

#[tokio::test]
async fn redact_version_is_the_expanded_redact_call() {
    let ((a, sa), (b, _)) = twins().await;
    let v = a.space.history(sa, None).unwrap()[0].body.id;
    let via_version = a.space.redact_version(v, ticket()).await.unwrap();
    let general = RedactRequest {
        ticket: ticket(),
        source_id: "T-1".into(),
        idempotency_key: Some(format!("redact:T-1:{v}")),
        versions: vec![v],
        expand: Expand::SameObject,
        fields: RedactFields::ALL,
        nodes: Vec::new(),
    };
    let via_request = b.space.redact(general).await.unwrap();
    assert_eq!(via_version, via_request);
    assert_eq!(
        via_version.redacted_versions.len(),
        3,
        "x, and its two remainders"
    );
    assert_eq!(
        a.space.scan_versions(None, 100),
        b.space.scan_versions(None, 100)
    );
    let info = a.space.revision(via_version.rev).unwrap();
    assert_eq!(info.source_id, "T-1");
    assert_eq!(info.idempotency_key, Some(format!("redact:T-1:{v}")));
    // Retrying the host call is deduplicated.
    let again = a.space.redact_version(v, ticket()).await.unwrap();
    assert!(again.deduplicated && again.rev == via_version.rev);
}

#[tokio::test]
async fn redacted_versions_never_match_merge_or_reappear() {
    let (e, s, _, _) = env().await;
    let secret = || text_ref("secret");
    let v = insert(&e, assert_op(s, "tags", value(secret(), "e1"), iv(0, 10))).await;
    let fv = insert(&e, assert_op(s, "name", value(secret(), "e1"), since(0))).await;
    e.space
        .redact(req(vec![v, fv], Expand::Exact, RedactFields::ALL))
        .await
        .unwrap();
    // Exactly(original) and the object filter never match a redacted version.
    let r = e
        .write(vec![end(s, "tags", ObjectSelector::Exactly(secret()), 5)])
        .await;
    assert!(r.ops[0].no_op);
    let q = |object| FactQuery {
        subject: Some(s),
        predicate: None,
        object: Some(object),
        view: all_at(TxView::Current),
        limit: 10,
    };
    assert!(e.space.facts(&q(text("secret"))).unwrap().facts.is_empty());
    assert!(
        e.space
            .facts(&q(text(DEFAULT_MARKER)))
            .unwrap()
            .facts
            .is_empty()
    );
    // A Multi Assert of the original text overlapping the redacted interval creates a separate version.
    let r = e
        .write(vec![assert_op(s, "tags", value(secret(), "e1"), iv(5, 15))])
        .await;
    assert_eq!(r.ops[0].closed, vec![]);
    let tags = e.facts(s, "tags", all_at(TxView::Current));
    assert_eq!(tags.len(), 2);
    assert!(
        tags.iter()
            .any(|f| f.body.redaction.is_some() && f.body.valid == iv(0, 10))
    );
    assert!(
        tags.iter()
            .any(|f| f.body.redaction.is_none() && f.body.valid == iv(5, 15))
    );
    // A functional Assert overlapping the redacted version trims it; the remainders keep the marker and mark.
    let r = e
        .write(vec![assert_op(
            s,
            "name",
            value(text_ref("new"), "e2"),
            iv(3, 6),
        )])
        .await;
    assert_eq!(r.ops[0].closed, vec![fv]);
    let mark = stored(&e, fv).body.redaction.clone();
    let remainders: Vec<_> = e
        .facts(s, "name", all_at(TxView::Current))
        .into_iter()
        .filter(|f| f.body.cause == VersionCause::Trimmed)
        .collect();
    assert_eq!(remainders.len(), 2);
    for f in &remainders {
        assert_eq!(f.body.object, text(DEFAULT_MARKER));
        assert_eq!(f.body.provenance.source_id, DEFAULT_MARKER);
        assert_eq!(f.body.redaction, mark);
        assert_eq!(f.body.prior, Some(fv));
    }
    // An End remainder does too.
    let r = e.write(vec![end(s, "name", ObjectSelector::Any, 8)]).await;
    let ended: Vec<_> = r.ops[0].inserted.iter().map(|id| stored(&e, *id)).collect();
    assert_eq!(ended.len(), 1);
    assert_eq!(ended[0].body.cause, VersionCause::Ended);
    assert_eq!(ended[0].body.redaction, mark);
    // Two redacted versions with the same placeholder never merge: w [20, 30) and u [30, 40) touch and both
    // hold the placeholder after the redaction, and a new version whose text equals the placeholder, touching u,
    // stays separate too.
    let w = insert(
        &e,
        assert_op(s, "tags", value(text_ref("other"), "e1"), iv(20, 30)),
    )
    .await;
    let u = insert(
        &e,
        assert_op(s, "tags", value(text_ref("again"), "e1"), iv(30, 40)),
    )
    .await;
    e.space
        .redact(req(vec![w, u], Expand::Exact, RedactFields::ALL))
        .await
        .unwrap();
    let r = e
        .write(vec![assert_op(
            s,
            "tags",
            value(text_ref(DEFAULT_MARKER), "e1"),
            iv(40, 45),
        )])
        .await;
    assert!(r.changed && r.ops[0].closed.is_empty());
    let tags = e.facts(s, "tags", all_at(TxView::Current));
    let placeholders: Vec<_> = tags
        .iter()
        .filter(|f| f.body.object == text(DEFAULT_MARKER))
        .map(|f| (f.body.valid, f.body.redaction.is_some()))
        .collect();
    assert_eq!(
        placeholders,
        vec![
            (iv(0, 10), true),
            (iv(20, 30), true),
            (iv(30, 40), true),
            (iv(40, 45), false)
        ]
    );
    e.space.verify_history().unwrap();
}

#[tokio::test]
async fn provenance_only_redaction_keeps_ppr_bit_identical() {
    let (e, s, s2, b) = env().await;
    e.write(vec![
        assert_op(s, "knows", value(node_obj(b), "src-secret"), since(0)),
        assert_op(b, "knows", value(node_obj(s2), "src-secret"), since(0)),
        assert_op(s2, "knows", value(node_obj(s), "e"), since(0)),
    ])
    .await;
    let req_ppr = PprRequest::new(
        vec![(s, 1.0)],
        TemporalView {
            tx: TxView::Current,
            valid: ValidView::At(EpochMs(1)),
        },
    );
    let before = e.space.ppr(&req_ppr).unwrap();
    let ids: Vec<FactVersionId> = e
        .space
        .scan_versions(None, 100)
        .iter()
        .filter(|v| v.body.provenance.source_id == "src-secret")
        .map(|v| v.body.id)
        .collect();
    let fields = RedactFields {
        object: false,
        source_id: true,
        attributes: AttrSelector::All,
    };
    let r = e
        .space
        .redact(req(ids, Expand::Exact, fields))
        .await
        .unwrap();
    assert_eq!(r.redacted_versions.len(), 2);
    // At the head (one revision later) every number is bit-identical; at the old revision the whole result is.
    let after = e.space.ppr(&req_ppr).unwrap();
    assert_eq!(after.rev, before.rev.next());
    assert_eq!(
        format!("{:?}", after.scores),
        format!("{:?}", before.scores)
    );
    assert_eq!(
        (
            after.residual_total.to_bits(),
            after.mass_settled.to_bits(),
            after.pushes,
            after.work,
            after.truncated
        ),
        (
            before.residual_total.to_bits(),
            before.mass_settled.to_bits(),
            before.pushes,
            before.work,
            before.truncated
        )
    );
    let mut old = req_ppr;
    old.view.tx = TxView::AsOfRev(before.rev);
    assert_eq!(
        format!("{:?}", e.space.ppr(&old).unwrap()),
        format!("{before:?}")
    );
}

#[tokio::test]
async fn redact_faults_before_and_after_commit() {
    let (e, s, _, _) = env().await;
    let v = insert(
        &e,
        assert_op(s, "name", value(text_ref("x"), "e"), since(0)),
    )
    .await;
    let snapshot = |e: &Env| (e.space.head(), e.space.scan_versions(None, 100));
    let before = snapshot(&e);
    let mut r = req(vec![v], Expand::Exact, RedactFields::ALL);
    r.idempotency_key = Some("purge".into());
    e.store.inject_once(Fault::FailBeforeCommit);
    assert!(matches!(
        e.space.redact(r.clone()).await,
        Err(SilsilaError::Store(StoreError::Backend(_)))
    ));
    assert_eq!(snapshot(&e), before);
    let ok = e.space.redact(r).await.unwrap();
    assert!(ok.changed);
    // After commit: the retry with the same key is deduplicated and the arena equals the store.
    let w = insert(
        &e,
        assert_op(s, "tags", value(text_ref("y"), "e"), since(0)),
    )
    .await;
    let mut r = req(vec![w], Expand::Exact, RedactFields::ALL);
    r.idempotency_key = Some("purge-2".into());
    e.store.inject_once(Fault::FailAfterCommit);
    assert!(e.space.redact(r.clone()).await.is_err());
    let again = e.space.redact(r).await.unwrap();
    assert!(again.deduplicated);
    let reloaded = e.twin_graph().space(e.space.id()).await.unwrap();
    assert_eq!(
        reloaded.scan_versions(None, 100),
        e.space.scan_versions(None, 100)
    );
    assert_eq!(stored(&e, w).body.object, text(DEFAULT_MARKER));
    // Conflicts on redact are retried like writes.
    let z = insert(
        &e,
        assert_op(s, "n_int", value(lit(Literal::Int(1)), "e"), since(0)),
    )
    .await;
    e.store.inject_once(Fault::Conflict);
    let r = e
        .space
        .redact(req(vec![z], Expand::Exact, RedactFields::ALL))
        .await
        .unwrap();
    assert!(r.changed);
    let y = insert(
        &e,
        assert_op(s, "n_bool", value(lit(Literal::Bool(true)), "e"), since(0)),
    )
    .await;
    for _ in 0..3 {
        e.store.inject_once(Fault::Conflict);
    }
    assert!(matches!(
        e.space
            .redact(req(vec![y], Expand::Exact, RedactFields::ALL))
            .await,
        Err(SilsilaError::Contention)
    ));
}
