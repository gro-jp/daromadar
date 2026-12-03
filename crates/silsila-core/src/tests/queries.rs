//! Queries (spec 03 fast item 13) and loader validation (item 14).

use super::support::*;
use crate::arena::Arena;
use crate::{
    Cardinality, Direction, EpochMs, FactObject, FactQuery, FactVersion, GraphStore, Interval,
    Literal, NeighbourQuery, NodeCursor, NodeLookup, NodeRef, ObjectSelector, Op, Rev,
    SilsilaError, TemporalView, TxView, ValidView, ValueType, VersionCursor, WriteBatch,
};

/// Rev 1: predicates `knows` (Multi, node), `likes` (Multi, node), `age` (Functional, int); rev 2: nodes a..d.
async fn people() -> (Env, [crate::NodeId; 4]) {
    let e = Env::new().await;
    e.write(vec![
        define("knows", Cardinality::Multi, node_type()),
        define("likes", Cardinality::Multi, node_type()),
        define("age", Cardinality::Functional, ValueType::Int),
    ])
    .await;
    let r = e
        .write(
            ["a", "b", "c", "d"]
                .iter()
                .map(|k| Op::EnsureNode {
                    kind: kind(),
                    key: nkey(k),
                })
                .collect(),
        )
        .await;
    let n = |i: usize| r.ops[i].node.unwrap();
    (e, [n(0), n(1), n(2), n(3)])
}

fn q(subject: Option<crate::NodeId>, object: Option<FactObject>, view: TemporalView) -> FactQuery {
    FactQuery {
        subject,
        predicate: None,
        object,
        view,
        limit: 10_000,
    }
}

fn current_all() -> TemporalView {
    all_at(TxView::Current)
}

fn order_key(v: &FactVersion) -> (String, EpochMs, FactObject, crate::FactVersionId) {
    let b = &v.body;
    (
        b.predicate.as_str().to_owned(),
        b.valid.from,
        b.object.clone(),
        b.id,
    )
}

fn is_sorted<T: Ord>(v: &[T]) -> bool {
    v.windows(2).all(|w| w[0] <= w[1])
}

#[tokio::test]
async fn query_orders_follow_the_contract() {
    let (e, [a, b, c, d]) = people().await;
    e.write(vec![
        assert_op(a, "likes", value(node_obj(d), "e"), iv(5, 9)),
        assert_op(a, "knows", value(node_obj(c), "e"), since(3)),
        assert_op(a, "knows", value(node_obj(b), "e"), since(3)),
        assert_op(a, "knows", value(node_obj(d), "e"), since(1)),
        assert_op(a, "age", value(lit(Literal::Int(30)), "e"), since(0)),
        assert_op(b, "knows", value(node_obj(a), "e"), since(0)),
        assert_op(a, "knows", value(node_obj(a), "e"), since(0)),
    ])
    .await;
    e.write(vec![assert_op(
        a,
        "age",
        value(lit(Literal::Int(31)), "e"),
        since(4),
    )])
    .await;
    let facts = e.space.facts(&q(Some(a), None, current_all())).unwrap();
    let keys: Vec<_> = facts.facts.iter().map(order_key).collect();
    assert!(is_sorted(&keys), "{keys:?}");
    assert_eq!(facts.facts.len(), 7);
    assert!(facts.facts.iter().all(|f| f.tx_to.is_none()));
    let tl = e.space.timeline(a, TxView::Current, None).unwrap();
    assert_eq!(tl, facts.facts);
    // history: (tx_from, id), stored tx_to.
    let h = e.space.history(a, None).unwrap();
    let hk: Vec<_> = h.iter().map(|v| (v.body.tx_from, v.body.id)).collect();
    assert!(is_sorted(&hk));
    assert!(h.iter().any(|v| v.tx_to.is_some()));
    assert_eq!(
        e.space.history(a, Some(&pn("likes"))).unwrap().len(),
        1,
        "predicate filter"
    );
    // neighbours: Out before In, then predicate, other, id.
    let nq = NeighbourQuery {
        node: a,
        direction: Direction::Both,
        predicates: None,
        view: current_all(),
        limit: 100,
    };
    let page = e.space.neighbours(&nq).unwrap();
    let nk: Vec<_> = page
        .edges
        .iter()
        .map(|x| {
            (
                x.direction,
                x.fact.body.predicate.clone(),
                x.other,
                x.fact.body.id,
            )
        })
        .collect();
    assert!(is_sorted(&nk), "{nk:?}");
    // Out: knows→a (self loop), b, c, d; likes→d. In: knows from a (self loop) and from b.
    assert_eq!(page.edges.len(), 7);
    assert_eq!(
        page.edges
            .iter()
            .filter(|x| x.direction == Direction::In)
            .count(),
        2
    );
    let only_in = e
        .space
        .neighbours(&NeighbourQuery {
            direction: Direction::In,
            predicates: Some(vec![pn("knows")]),
            ..nq.clone()
        })
        .unwrap();
    assert!(
        only_in
            .edges
            .iter()
            .all(|x| x.direction == Direction::In && x.fact.body.object == FactObject::Node(a))
    );
    let truncated = e
        .space
        .neighbours(&NeighbourQuery { limit: 2, ..nq })
        .unwrap();
    assert!(truncated.truncated && truncated.edges.len() == 2);
    assert_eq!(truncated.edges[..], page.edges[..2]);
    // facts by node object only.
    let into_a = e
        .space
        .facts(&q(None, Some(FactObject::Node(a)), current_all()))
        .unwrap();
    assert_eq!(into_a.facts.len(), 2);
    let limited = e
        .space
        .facts(&FactQuery {
            limit: 3,
            ..q(Some(a), None, current_all())
        })
        .unwrap();
    assert!(limited.truncated);
    assert_eq!(limited.facts[..], facts.facts[..3]);
    // Unknown ids: empty, not an error.
    let ghost = crate::NodeId(uuid::Uuid::from_u128(77));
    assert!(
        e.space
            .facts(&q(Some(ghost), None, current_all()))
            .unwrap()
            .facts
            .is_empty()
    );
    assert!(
        e.space
            .facts(&q(None, Some(FactObject::Node(ghost)), current_all()))
            .unwrap()
            .facts
            .is_empty()
    );
    assert!(e.space.history(ghost, None).unwrap().is_empty());
    assert!(
        e.space
            .timeline(ghost, TxView::Current, None)
            .unwrap()
            .is_empty()
    );
    let empty = e
        .space
        .neighbours(&NeighbourQuery {
            node: ghost,
            direction: Direction::Out,
            predicates: None,
            view: current_all(),
            limit: 10,
        })
        .unwrap();
    assert!(empty.edges.is_empty() && !empty.truncated);
    // The current (subject, predicate) index and the full scan agree.
    let sp = |view| {
        e.space
            .facts(&FactQuery {
                subject: Some(a),
                predicate: Some(pn("knows")),
                object: None,
                view,
                limit: 100,
            })
            .unwrap()
            .facts
    };
    let head = e.space.head();
    assert_eq!(
        sp(current_all()),
        sp(TemporalView::as_of_rev(head, ValidView::All))
    );
    assert_eq!(
        e.space
            .facts(&FactQuery {
                subject: Some(a),
                predicate: Some(pn("nope")),
                object: None,
                view: current_all(),
                limit: 10,
            })
            .unwrap()
            .facts,
        vec![]
    );
}

#[tokio::test]
async fn query_errors_and_views() {
    let (e, [a, b, ..]) = people().await;
    e.write(vec![assert_op(
        a,
        "age",
        value(lit(Literal::Int(1)), "e"),
        since(0),
    )])
    .await;
    assert!(matches!(
        e.space.facts(&q(None, None, current_all())),
        Err(SilsilaError::QueryTooBroad)
    ));
    assert!(matches!(
        e.space.facts(&q(
            None,
            Some(FactObject::Literal(Literal::Int(1))),
            current_all()
        )),
        Err(SilsilaError::QueryTooBroad)
    ));
    let future = e.space.head().next();
    let fut = TemporalView::as_of_rev(future, ValidView::All);
    assert!(matches!(
        e.space.facts(&q(Some(a), None, fut)),
        Err(SilsilaError::RevisionInFuture(r)) if r == future
    ));
    assert!(e.space.timeline(a, fut.tx, None).is_err());
    assert!(
        e.space
            .neighbours(&NeighbourQuery {
                node: a,
                direction: Direction::Both,
                predicates: None,
                view: fut,
                limit: 1
            })
            .is_err()
    );
    assert!(e.space.induced_facts(&[a], fut, 10).is_err());
    assert!(e.space.node(&NodeLookup::Id(a), fut.tx).is_err());
    assert!(matches!(
        e.space.revision_changes(future),
        Err(SilsilaError::RevisionInFuture(_))
    ));
    assert!(e.space.revision_changes(Rev(0)).is_err());
    assert!(e.space.revision(Rev(0)).is_none());
    assert!(e.space.revision(future).is_none());
    assert_eq!(e.space.time_of_rev(future), None);
    assert_eq!(e.space.time_of_rev(Rev(0)), Some(EpochMs(T0)));
    // The literal object filter uses `same_object`.
    let page = e
        .space
        .facts(&q(
            Some(a),
            Some(FactObject::Literal(Literal::Int(1))),
            current_all(),
        ))
        .unwrap();
    assert_eq!(page.facts.len(), 1);
    // AsOfTime resolves through rev_at_time; nodes are visible from their creation revision.
    let t2 = e.space.revision(Rev(2)).unwrap().committed_at_ms;
    assert_eq!(e.space.rev_at_time(t2), Rev(2));
    assert_eq!(e.space.rev_at_time(EpochMs(T0 - 1)), Rev(0));
    let lookup = NodeLookup::Key {
        kind: kind(),
        key: nkey("b"),
    };
    assert_eq!(
        e.space
            .node(&lookup, TxView::AsOfTime(t2))
            .unwrap()
            .map(|n| n.id),
        Some(b)
    );
    assert_eq!(
        e.space.node(&lookup, TxView::AsOfRev(Rev(1))).unwrap(),
        None
    );
    assert_eq!(
        e.space
            .node(&NodeLookup::Id(b), TxView::Current)
            .unwrap()
            .map(|n| n.created_rev),
        Some(Rev(2))
    );
    // Predicates and the record.
    assert_eq!(e.space.predicates().len(), 3);
    assert!(
        e.space
            .predicates()
            .windows(2)
            .all(|w| w[0].name < w[1].name)
    );
    assert_eq!(
        e.space.predicate(&pn("age")).map(|p| p.defined_rev),
        Some(Rev(1))
    );
    assert!(e.space.predicate(&pn("nope")).is_none());
    assert_eq!(e.space.record().id, e.space.id());
    assert!(format!("{:?}", e.space).contains("head"));
    assert!(format!("{:?}", e.graph).contains("Graph"));
}

#[tokio::test]
async fn timeline_window_and_induced_facts() {
    let (e, [a, b, c, d]) = people().await;
    e.write(vec![
        assert_op(a, "knows", value(node_obj(b), "e"), iv(0, 5)),
        assert_op(a, "knows", value(node_obj(c), "e"), iv(10, 20)),
        assert_op(b, "knows", value(node_obj(c), "e"), since(0)),
        assert_op(c, "knows", value(node_obj(d), "e"), since(0)),
        assert_op(a, "age", value(lit(Literal::Int(5)), "e"), since(0)),
    ])
    .await;
    let window = Some(iv(6, 12));
    let tl = e.space.timeline(a, TxView::Current, window).unwrap();
    let objs: Vec<_> = tl.iter().map(|v| v.body.object.clone()).collect();
    assert_eq!(
        objs,
        vec![FactObject::Literal(Literal::Int(5)), FactObject::Node(c)]
    );
    // Induced: node-object facts with both ends in the set; literal facts and edges leaving the set excluded.
    let page = e
        .space
        .induced_facts(&[a, b, c, a], current_all(), 100)
        .unwrap();
    let pairs: Vec<_> = page
        .facts
        .iter()
        .map(|v| (v.body.subject, v.body.object.clone()))
        .collect();
    assert_eq!(pairs.len(), 3);
    assert!(!pairs.contains(&(c, FactObject::Node(d))));
    let keys: Vec<_> = page.facts.iter().map(order_key).collect();
    assert!(is_sorted(&keys));
    let at7 = e
        .space
        .induced_facts(&[a, b, c], TemporalView::valid_at(EpochMs(7)), 100)
        .unwrap();
    assert_eq!(at7.facts.len(), 1);
    let limited = e.space.induced_facts(&[a, b, c], current_all(), 1).unwrap();
    assert!(limited.truncated && limited.facts.len() == 1);
    let old = e
        .space
        .induced_facts(
            &[a, b, c],
            TemporalView::as_of_rev(Rev(2), ValidView::All),
            100,
        )
        .unwrap();
    assert!(old.facts.is_empty() && old.rev == Rev(2));
}

#[tokio::test]
async fn revision_changes_equal_the_appended_batches() {
    let (e, [a, b, c, _]) = people().await;
    e.write(vec![assert_op(
        a,
        "knows",
        value(node_obj(b), "e"),
        since(0),
    )])
    .await;
    e.write(vec![
        correct(
            a,
            "knows",
            ObjectSelector::Any,
            Some(value(node_obj(c), "f")),
            iv(2, 4),
        ),
        Op::EnsureNode {
            kind: kind(),
            key: nkey("late"),
        },
    ])
    .await;
    e.space
        .write(WriteBatch::new("t", vec![]).with_key("empty"))
        .await
        .unwrap();
    let head = e.space.head();
    let batches = e
        .store
        .revisions_since(e.space.id(), Rev(0), 100)
        .await
        .unwrap();
    assert_eq!(batches.len() as u64, head.0);
    for b in &batches {
        let ch = e.space.revision_changes(b.info.rev).unwrap();
        assert_eq!(ch.info, b.info);
        assert_eq!(ch.nodes, b.nodes);
        assert_eq!(ch.predicates, b.predicates);
        assert_eq!(ch.closed, b.closes);
        let bodies: Vec<_> = ch.inserted.iter().map(|v| (*v.body).clone()).collect();
        assert_eq!(bodies, b.inserts);
        assert!(ch.redacted.is_empty() && ch.redacted_nodes.is_empty());
    }
    let r4 = e.space.revision_changes(Rev(4)).unwrap();
    assert_eq!(r4.closed.len(), 1);
    assert_eq!(r4.inserted.len(), 3);
    assert_eq!(
        e.space.revision(Rev(5)).unwrap().idempotency_key.as_deref(),
        Some("empty")
    );
}

#[tokio::test]
async fn scans_paginate_over_every_row_once() {
    let (e, [a, b, c, d]) = people().await;
    for (i, o) in [b, c, d, a, b].iter().enumerate() {
        e.write(vec![
            assert_op(a, "knows", value(node_obj(*o), "e"), since(i as i64)),
            assert_op(b, "age", value(lit(Literal::Int(i as i64)), "e"), since(0)),
        ])
        .await;
    }
    let all = e.space.scan_versions(None, 10_000);
    let mut seen = Vec::new();
    let mut after: Option<VersionCursor> = None;
    loop {
        let page = e.space.scan_versions(after, 3);
        if page.is_empty() {
            break;
        }
        let last = page.last().unwrap();
        after = Some(VersionCursor {
            tx_from: last.body.tx_from,
            id: last.body.id,
        });
        seen.extend(page);
    }
    assert_eq!(seen, all);
    assert_eq!(all.len() as u64, e.space.stats().versions);
    let keys: Vec<_> = all.iter().map(|v| (v.body.tx_from, v.body.id)).collect();
    assert!(is_sorted(&keys));
    let nodes = e.space.scan_nodes(None, 10_000);
    let mut seen = Vec::new();
    let mut after: Option<NodeCursor> = None;
    loop {
        let page = e.space.scan_nodes(after, 3);
        if page.is_empty() {
            break;
        }
        let last = page.last().unwrap();
        after = Some(NodeCursor {
            created_rev: last.created_rev,
            id: last.id,
        });
        seen.extend(page);
    }
    assert_eq!(seen, nodes);
    assert_eq!(nodes.len(), 4);
    let st = e.space.stats();
    assert_eq!((st.nodes, st.predicates), (4, 3));
    assert_eq!(
        st.current_versions,
        all.iter().filter(|v| v.tx_to.is_none()).count() as u64
    );
}

#[tokio::test]
async fn as_of_projection_hides_later_close() {
    let (e, [a, b, ..]) = people().await;
    // Rev 3 inserts V.
    let r = e
        .write(vec![assert_op(
            a,
            "knows",
            value(node_obj(b), "e"),
            since(0),
        )])
        .await;
    assert_eq!(r.rev, Rev(3));
    let v = r.ops[0].inserted[0];
    let view = TemporalView::as_of_rev(Rev(3), ValidView::All);
    let record = |e: &Env| {
        (
            e.space.facts(&q(Some(a), None, view)).unwrap(),
            e.space.timeline(a, view.tx, None).unwrap(),
            e.space
                .neighbours(&NeighbourQuery {
                    node: a,
                    direction: Direction::Both,
                    predicates: None,
                    view,
                    limit: 10,
                })
                .unwrap(),
            e.space.induced_facts(&[a, b], view, 10).unwrap(),
        )
    };
    let before = record(&e);
    assert!(before.0.facts.iter().all(|f| f.tx_to.is_none()));
    // Rev 4 closes V.
    e.write(vec![Op::Retract { versions: vec![v] }]).await;
    assert_eq!(record(&e), before);
    let h = e.space.history(a, None).unwrap();
    assert_eq!(h[0].body.id, v);
    assert_eq!(h[0].tx_to, Some(Rev(4)));
    assert!(
        e.space
            .facts(&q(Some(a), None, current_all()))
            .unwrap()
            .facts
            .is_empty()
    );
}

#[tokio::test]
async fn node_refs_by_key_and_kinds() {
    let (e, [a, ..]) = people().await;
    e.write(vec![define(
        "employer",
        Cardinality::Functional,
        ValueType::Node {
            kind: Some(crate::NodeKind::new("Org").unwrap()),
        },
    )])
    .await;
    let org = crate::NodeKind::new("Org").unwrap();
    let r = e
        .write(vec![Op::Assert {
            subject: NodeRef::Key {
                kind: kind(),
                key: nkey("a"),
            },
            predicate: pn("employer"),
            value: value(
                crate::FactObjectRef::Node(NodeRef::Ensure {
                    kind: org.clone(),
                    key: nkey("acme"),
                }),
                "e",
            ),
            valid: since(0),
        }])
        .await;
    assert_eq!(r.ops[0].node, Some(a));
    let acme = e
        .space
        .node(
            &NodeLookup::Key {
                kind: org,
                key: nkey("acme"),
            },
            TxView::Current,
        )
        .unwrap()
        .unwrap();
    assert_eq!(
        e.objects(a, "employer", at(1)),
        vec![FactObject::Node(acme.id)]
    );
}

/// A valid snapshot of a namespace with history: two predicates, nodes, closes, a functional (s, p).
async fn snapshot() -> (Env, crate::NamespaceSnapshot) {
    let (e, [a, b, c, _]) = people().await;
    e.write(vec![
        assert_op(a, "knows", value(node_obj(b), "e"), since(0)),
        assert_op(a, "age", value(lit(Literal::Int(1)), "e"), since(0)),
    ])
    .await;
    e.write(vec![
        assert_op(a, "age", value(lit(Literal::Int(2)), "e"), since(5)),
        assert_op(a, "knows", value(node_obj(c), "e"), since(0)),
    ])
    .await;
    let snap = e.store.load_namespace(e.space.id()).await.unwrap();
    (e, snap)
}

fn corrupt(snap: crate::NamespaceSnapshot) -> String {
    match Arena::load(snap) {
        Err(SilsilaError::Corrupt { detail, .. }) => detail,
        Err(other) => panic!("expected Corrupt, got {other:?}"),
        Ok(_) => panic!("a corrupted snapshot loaded"),
    }
}

#[tokio::test]
async fn loader_rejects_corrupted_snapshots() {
    let (_e, snap) = snapshot().await;
    assert!(Arena::load(snap.clone()).is_ok());
    // A gap in the revisions.
    let mut s = snap.clone();
    s.revisions.retain(|r| r.rev != Rev(2));
    corrupt(s);
    let mut s = snap.clone();
    s.head = Rev(9);
    corrupt(s);
    // Timestamps going back.
    let mut s = snap.clone();
    let last = s.revisions.iter_mut().max_by_key(|r| r.rev).unwrap();
    last.committed_at_ms = EpochMs(0);
    corrupt(s);
    // tx_to <= tx_from, and tx_to after the head.
    let mut s = snap.clone();
    let (body, to) = s.versions.iter_mut().find(|(_, t)| t.is_some()).unwrap();
    *to = Some(body.tx_from);
    corrupt(s);
    let mut s = snap.clone();
    let (_, to) = s.versions.iter_mut().find(|(_, t)| t.is_some()).unwrap();
    *to = Some(Rev(99));
    corrupt(s);
    // Two overlapping current functional versions.
    let mut s = snap.clone();
    for (_, to) in s.versions.iter_mut() {
        *to = None;
    }
    let detail = corrupt(s);
    assert!(
        detail.contains("SIL-4") || detail.contains("not current"),
        "{detail}"
    );
    let mut s = snap.clone();
    let (body, to) = s
        .versions
        .iter()
        .find(|(b, t)| b.predicate.as_str() == "age" && t.is_none())
        .cloned()
        .unwrap();
    let mut twin = body.clone();
    twin.id = crate::FactVersionId(uuid::Uuid::from_u128(4242));
    twin.object = FactObject::Literal(Literal::Int(77));
    s.versions.push((twin, to));
    assert!(corrupt(s).contains("SIL-4"));
    // A dangling subject.
    let mut s = snap.clone();
    s.versions[0].0.subject = crate::NodeId(uuid::Uuid::from_u128(4243));
    corrupt(s);
    // A node or predicate naming a revision outside 1..=head.
    let mut s = snap.clone();
    s.nodes[0].created_rev = Rev(0);
    corrupt(s);
    let mut s = snap.clone();
    s.predicates[0].defined_rev = Rev(40);
    corrupt(s);
    // Redaction marks that do not fit.
    let mark = |rev| crate::RedactionMark {
        rev: Rev(rev),
        object: false,
        source_id: true,
        attribute_keys: vec![],
    };
    let mut s = snap.clone();
    let tx_from = s.versions[0].0.tx_from.0;
    s.versions[0].0.redaction = Some(mark(tx_from));
    assert!(corrupt(s).contains("own revision"));
    let mut s = snap.clone();
    let i = s
        .versions
        .iter()
        .position(|(b, _)| matches!(b.object, FactObject::Node(_)) && b.tx_from < s.head)
        .unwrap();
    s.versions[i].0.redaction = Some(crate::RedactionMark {
        object: true,
        ..mark(s.head.0)
    });
    assert!(corrupt(s).contains("node object"));
    let mut s = snap.clone();
    let i = s
        .versions
        .iter()
        .position(|(b, _)| b.tx_from < s.head)
        .unwrap();
    s.versions[i].0.redaction = Some(mark(s.head.0));
    corrupt(s);
    let mut s = snap.clone();
    s.nodes[0].redacted_rev = Some(s.head);
    corrupt(s);
    let mut s = snap;
    s.nodes[0].redacted_rev = Some(Rev(1));
    corrupt(s);
}

#[tokio::test]
async fn apply_rejects_out_of_order_or_foreign_batches() {
    let (e, snap) = snapshot().await;
    let mut arena = Arena::load(snap.clone()).unwrap();
    let batches = e
        .store
        .revisions_since(e.space.id(), Rev(0), 100)
        .await
        .unwrap();
    // Re-applying an old revision, or a batch of another namespace.
    assert!(matches!(
        arena.apply(batches[0].clone()),
        Err(SilsilaError::Corrupt { .. })
    ));
    let mut foreign = batches[0].clone();
    foreign.namespace = crate::NamespaceId(uuid::Uuid::from_u128(1));
    assert!(arena.apply(foreign.clone()).is_err());
    // A write batch carrying redactions, or a redaction carrying writes.
    let head = arena.head();
    let info = |kind| crate::RevisionInfo {
        rev: head.next(),
        committed_at_ms: EpochMs(T0 + 1_000),
        kind,
        source_id: "t".into(),
        idempotency_key: None,
        attributes: Default::default(),
    };
    let mut w = crate::RevisionBatch::empty(snap.record.id, info(crate::RevisionKind::Write));
    w.redacted_nodes = vec![snap.nodes[0].clone()];
    assert!(arena.apply(w.clone()).is_err());
    let red = crate::RevisionKind::Redaction {
        ticket_id: "T".into(),
        reason: "r".into(),
    };
    let mut r = crate::RevisionBatch::empty(snap.record.id, info(red.clone()));
    r.closes = vec![snap.versions[0].0.id];
    assert!(arena.apply(r.clone()).is_err());
    // Redaction of an unknown version or node, twice in one batch, or with a key already taken.
    let mut r = crate::RevisionBatch::empty(snap.record.id, info(red.clone()));
    let mut ghost = snap.versions[0].0.clone();
    ghost.id = crate::FactVersionId(uuid::Uuid::from_u128(999));
    r.redacted = vec![ghost];
    assert!(arena.apply(r.clone()).is_err());
    let mut r = crate::RevisionBatch::empty(snap.record.id, info(red.clone()));
    let mut gnode = snap.nodes[0].clone();
    gnode.id = crate::NodeId(uuid::Uuid::from_u128(999));
    r.redacted_nodes = vec![gnode];
    assert!(arena.apply(r.clone()).is_err());
    let mut r = crate::RevisionBatch::empty(snap.record.id, info(red.clone()));
    let body = snap.versions[0].0.clone();
    r.redacted = vec![body.clone(), body];
    assert!(arena.apply(r.clone()).is_err());
    let mut r = crate::RevisionBatch::empty(snap.record.id, info(red.clone()));
    let mut taken = snap.nodes[0].clone();
    taken.key = snap.nodes[1].key.clone();
    taken.redacted_rev = Some(head.next());
    r.redacted_nodes = vec![taken];
    assert!(
        arena
            .apply(r.clone())
            .unwrap_err()
            .to_string()
            .contains("not unique")
    );
    let mut r = crate::RevisionBatch::empty(snap.record.id, info(red));
    let mut changed = snap.nodes[0].clone();
    changed.kind = crate::NodeKind::new("Other").unwrap();
    changed.redacted_rev = Some(head.next());
    r.redacted_nodes = vec![changed];
    assert!(arena.apply(r.clone()).is_err());
    // Inserts that break the shape rules.
    let mut bad = crate::RevisionBatch::empty(snap.record.id, info(crate::RevisionKind::Write));
    let mut v = snap.versions[0].0.clone();
    v.id = crate::FactVersionId(uuid::Uuid::from_u128(1000));
    v.tx_from = head.next();
    v.evidence_count = 0;
    bad.inserts = vec![v.clone()];
    assert!(arena.apply(bad.clone()).is_err());
    v.evidence_count = 1;
    v.valid = Interval {
        from: EpochMs(3),
        to: Some(EpochMs(3)),
    };
    bad.inserts = vec![v];
    assert!(arena.apply(bad.clone()).is_err());
    let mut dupn = crate::RevisionBatch::empty(snap.record.id, info(crate::RevisionKind::Write));
    let mut n = snap.nodes[0].clone();
    n.created_rev = head.next();
    dupn.nodes = vec![n];
    assert!(arena.apply(dupn.clone()).is_err());
    let mut dupp = crate::RevisionBatch::empty(snap.record.id, info(crate::RevisionKind::Write));
    let mut p = snap.predicates[0].clone();
    p.defined_rev = head.next();
    dupp.predicates = vec![p];
    assert!(arena.apply(dupp.clone()).is_err());
    // Nothing above changed the arena.
    assert_eq!(arena.head(), head);
    assert_eq!(
        arena.scan_versions(None, usize::MAX),
        Arena::load(snap).unwrap().scan_versions(None, usize::MAX)
    );
}
