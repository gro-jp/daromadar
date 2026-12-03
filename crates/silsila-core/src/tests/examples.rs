//! Worked examples §4.5 A–D (fast item 3), per-op rules (item 4) and batch semantics (item 5).

use super::support::*;
use crate::VersionCause::{Asserted, Corrected, Ended, Merged, Reaffirmed, Trimmed};
use crate::{
    Cardinality, EpochMs, F64, FactObject, Interval, Literal, NewValue, NodeKind, NodeRef,
    ObjectSelector, Op, OpError, Provenance, Rev, SilsilaConfig, SilsilaError, ValueType,
    WriteBatch,
};

/// Rev 1 sets up `p` (Functional, node) plus nodes; returns (env, subject, a, b, c).
async fn functional_env() -> (
    Env,
    crate::NodeId,
    crate::NodeId,
    crate::NodeId,
    crate::NodeId,
) {
    let e = Env::new().await;
    let r = e
        .write(vec![
            define("p", Cardinality::Functional, node_type()),
            Op::EnsureNode {
                kind: kind(),
                key: nkey("s"),
            },
            Op::EnsureNode {
                kind: kind(),
                key: nkey("a"),
            },
            Op::EnsureNode {
                kind: kind(),
                key: nkey("b"),
            },
            Op::EnsureNode {
                kind: kind(),
                key: nkey("c"),
            },
        ])
        .await;
    assert_eq!(r.rev, Rev(1));
    let n = |i: usize| r.ops[i].node.unwrap();
    (e, n(1), n(2), n(3), n(4))
}

fn obj(n: crate::NodeId) -> FactObject {
    FactObject::Node(n)
}

#[tokio::test]
async fn example_a_later_assert_trims_and_keeps_history() {
    let (e, p, a, b, _) = functional_env().await;
    let r2 = e
        .write(vec![assert_op(p, "p", value(node_obj(a), "e1"), since(0))])
        .await;
    let r3 = e
        .write(vec![assert_op(p, "p", value(node_obj(b), "e2"), since(5))])
        .await;
    assert_eq!((r2.rev, r3.rev), (Rev(2), Rev(3)));
    let h = e.space.history(p, Some(&pn("p"))).unwrap();
    let v1 = h[0].body.id;
    let (t2, t3) = (e.time_of(2), e.time_of(3));
    // The Trimmed remainder keeps v1's evidence and evidence time.
    assert_eq!(
        rows(&h),
        vec![
            (obj(a), since(0), 2, Some(3), Asserted, None, 1, t2),
            (obj(a), iv(0, 5), 3, None, Trimmed, Some(v1), 1, t2),
            (obj(b), since(5), 3, None, Asserted, None, 1, t3),
        ]
    );
    assert_eq!(e.objects(p, "p", as_of(2, 8)), vec![obj(a)]);
    assert_eq!(e.objects(p, "p", at(3)), vec![obj(a)]);
    assert_eq!(e.objects(p, "p", at(8)), vec![obj(b)]);
    assert_eq!(r3.ops[0].closed, vec![v1]);
    assert_eq!(r3.ops[0].inserted, vec![h[1].body.id, h[2].body.id]);
}

#[tokio::test]
async fn example_b_bounded_correction() {
    let (e, s, a, b, _) = functional_env().await;
    e.write(vec![assert_op(s, "p", value(node_obj(a), "e1"), since(0))])
        .await;
    e.write(vec![correct(
        s,
        "p",
        ObjectSelector::Any,
        Some(value(node_obj(b), "e2")),
        iv(3, 6),
    )])
    .await;
    let h = e.space.history(s, None).unwrap();
    let v1 = h[0].body.id;
    let (t2, t3) = (e.time_of(2), e.time_of(3));
    assert_eq!(
        rows(&h),
        vec![
            (obj(a), since(0), 2, Some(3), Asserted, None, 1, t2),
            (obj(a), iv(0, 3), 3, None, Trimmed, Some(v1), 1, t2),
            (obj(a), since(6), 3, None, Trimmed, Some(v1), 1, t2),
            (obj(b), iv(3, 6), 3, None, Corrected, None, 1, t3),
        ]
    );
    assert_eq!(e.objects(s, "p", at(4)), vec![obj(b)]);
    assert_eq!(e.objects(s, "p", at(7)), vec![obj(a)]);
    assert_eq!(e.objects(s, "p", as_of(2, 4)), vec![obj(a)]);
}

#[tokio::test]
async fn example_c_end_versus_retract() {
    let (e, s, a, _, _) = functional_env().await;
    e.write(vec![assert_op(s, "p", value(node_obj(a), "e1"), since(0))])
        .await;
    let mut ended = e.space.history(s, None).unwrap();
    let v1 = ended[0].body.id;
    e.write(vec![end(s, "p", ObjectSelector::Exactly(node_obj(a)), 7)])
        .await;
    ended = e.space.history(s, None).unwrap();
    let t2 = e.time_of(2);
    // The Ended remainder keeps v1's evidence and evidence time.
    assert_eq!(
        rows(&ended),
        vec![
            (obj(a), since(0), 2, Some(3), Asserted, None, 1, t2),
            (obj(a), iv(0, 7), 3, None, Ended, Some(v1), 1, t2),
        ]
    );
    assert_eq!(e.objects(s, "p", at(3)), vec![obj(a)]);
    assert!(e.objects(s, "p", at(8)).is_empty());
    // A repeated End is a no-op.
    let again = e.write(vec![end(s, "p", ObjectSelector::Any, 7)]).await;
    assert!(!again.changed && again.ops[0].no_op);

    let (e, s, a, _, _) = functional_env().await;
    e.write(vec![assert_op(s, "p", value(node_obj(a), "e1"), since(0))])
        .await;
    let v1 = e.space.history(s, None).unwrap()[0].body.id;
    e.write(vec![Op::Retract { versions: vec![v1] }]).await;
    assert!(e.objects(s, "p", at(3)).is_empty());
    assert_eq!(e.objects(s, "p", as_of(2, 3)), vec![obj(a)]);
    assert_eq!(
        rows(&e.space.history(s, None).unwrap()),
        vec![(
            obj(a),
            since(0),
            2,
            Some(3),
            Asserted,
            None,
            1,
            e.time_of(2)
        )]
    );
}

#[tokio::test]
async fn example_d_reassertion_noop_reaffirm_and_merge() {
    let (e, s, a, _, _) = functional_env().await;
    e.write(vec![assert_op(
        s,
        "p",
        value_conf(node_obj(a), "e1", 0.8),
        since(0),
    )])
    .await;
    let head = e.space.head();
    let same = e
        .write(vec![assert_op(
            s,
            "p",
            value_conf(node_obj(a), "e1", 0.8),
            since(0),
        )])
        .await;
    assert!(!same.changed && same.ops[0].no_op);
    assert_eq!((same.rev, e.space.head()), (head, head));
    let contained = e
        .write(vec![assert_op(
            s,
            "p",
            value_conf(node_obj(a), "e1", 0.8),
            iv(3, 9),
        )])
        .await;
    assert!(!contained.changed);
    let re = e
        .write(vec![assert_op(
            s,
            "p",
            value_conf(node_obj(a), "e2", 0.9),
            since(0),
        )])
        .await;
    assert!(re.changed);
    let h = e.space.history(s, None).unwrap();
    let (v1, v2) = (&h[0].body, &h[1].body);
    let (t2, t3) = (e.time_of(2), e.time_of(3));
    assert_eq!(
        rows(&h),
        vec![
            (obj(a), since(0), 2, Some(3), Asserted, None, 1, t2),
            (obj(a), since(0), 3, None, Reaffirmed, Some(v1.id), 2, t3),
        ]
    );
    assert_eq!(v2.confidence.get(), 0.9);
    assert_eq!(v2.provenance.source_id, "e2");
    // Same source, new confidence: Reaffirmed without new evidence.
    e.write(vec![assert_op(
        s,
        "p",
        value_conf(node_obj(a), "e2", 0.5),
        iv(1, 2),
    )])
    .await;
    let h = e.space.history(s, None).unwrap();
    assert_eq!(h[2].body.confidence.get(), 0.5);
    e.write(vec![assert_op(s, "p", value(node_obj(a), "e3"), iv(-5, 2))])
        .await;
    let h = e.space.history(s, None).unwrap();
    let id = |i: usize| Some(h[i].body.id);
    // Rev 4: same source, new confidence → Reaffirmed, evidence count kept, evidence time renewed. Rev 5: a
    // touching assertion from a new source → Merged over the hull, 1 + 2 assertions folded in.
    assert_eq!(
        rows(&h),
        vec![
            (obj(a), since(0), 2, Some(3), Asserted, None, 1, t2),
            (obj(a), since(0), 3, Some(4), Reaffirmed, id(0), 2, t3),
            (
                obj(a),
                since(0),
                4,
                Some(5),
                Reaffirmed,
                id(1),
                2,
                e.time_of(4)
            ),
            (obj(a), since(-5), 5, None, Merged, id(2), 3, e.time_of(5)),
        ]
    );
    assert_eq!(e.objects(s, "p", at(-3)), vec![obj(a)]);
}

#[tokio::test]
async fn multi_values_coexist_and_merge_per_object() {
    let e = Env::new().await;
    e.define("m", Cardinality::Multi, node_type()).await;
    let (s, a, b) = (e.node("s").await, e.node("a").await, e.node("b").await);
    e.write(vec![assert_op(s, "m", value(node_obj(a), "e1"), iv(0, 5))])
        .await;
    e.write(vec![assert_op(s, "m", value(node_obj(b), "e1"), iv(3, 8))])
        .await;
    assert_eq!(e.objects(s, "m", at(4)), vec![obj(a), obj(b)]);
    // Touching interval of the same object merges.
    e.write(vec![assert_op(s, "m", value(node_obj(a), "e1"), iv(5, 7))])
        .await;
    let cur = e.facts(s, "m", all_at(crate::TxView::Current));
    assert_eq!(cur.len(), 2);
    assert_eq!((cur[0].body.valid, cur[0].body.cause), (iv(0, 7), Merged));
    // Correct with Exactly(b) and no value removes b inside the window only.
    e.write(vec![correct(
        s,
        "m",
        ObjectSelector::Exactly(node_obj(b)),
        None,
        iv(4, 6),
    )])
    .await;
    assert_eq!(e.objects(s, "m", at(5)), vec![obj(a)]);
    assert_eq!(e.objects(s, "m", at(7)), vec![obj(b)]);
    // Multi Correct with a value replaces only the selected value.
    e.write(vec![correct(
        s,
        "m",
        ObjectSelector::Exactly(node_obj(a)),
        Some(value(node_obj(b), "e2")),
        iv(0, 2),
    )])
    .await;
    assert_eq!(e.objects(s, "m", at(1)), vec![obj(b)]);
    // Multi Correct with Any replaces every value.
    let c = e.node("c").await;
    e.write(vec![correct(
        s,
        "m",
        ObjectSelector::Any,
        Some(value(node_obj(c), "e3")),
        iv(0, 10),
    )])
    .await;
    for t in 0..10 {
        assert_eq!(e.objects(s, "m", at(t)), vec![obj(c)], "t={t}");
    }
    // RetractMatching closes every current version of the selector; none left → no-op.
    let r = e
        .write(vec![retract_matching(
            s,
            "m",
            ObjectSelector::Exactly(node_obj(c)),
        )])
        .await;
    assert!(r.changed);
    assert!(e.objects(s, "m", at(1)).is_empty());
    let r = e
        .write(vec![retract_matching(s, "m", ObjectSelector::Any)])
        .await;
    assert!(!r.changed && r.ops[0].no_op);
    e.space.verify_history().unwrap();
}

#[tokio::test]
async fn functional_assert_overrides_future_dated_and_end_leaves_them() {
    let (e, s, a, b, c) = functional_env().await;
    e.write(vec![assert_op(s, "p", value(node_obj(a), "e1"), since(10))])
        .await;
    // End before a future-dated version leaves it untouched.
    let r = e.write(vec![end(s, "p", ObjectSelector::Any, 5)]).await;
    assert!(r.ops[0].no_op && !r.changed);
    assert_eq!(e.objects(s, "p", at(12)), vec![obj(a)]);
    // A functional assert covering it replaces it entirely (D-03-7).
    e.write(vec![assert_op(s, "p", value(node_obj(b), "e1"), since(0))])
        .await;
    assert_eq!(e.objects(s, "p", at(12)), vec![obj(b)]);
    assert_eq!(e.space.stats().current_versions, 1);
    // A bounded assert keeps the rest.
    e.write(vec![assert_op(s, "p", value(node_obj(c), "e1"), iv(2, 4))])
        .await;
    let objs: Vec<_> = (0..6).map(|t| e.objects(s, "p", at(t))).collect();
    assert_eq!(
        objs,
        vec![
            vec![obj(b)],
            vec![obj(b)],
            vec![obj(c)],
            vec![obj(c)],
            vec![obj(b)],
            vec![obj(b)]
        ]
    );
    // Correct with None over a window removes it there only.
    e.write(vec![correct(s, "p", ObjectSelector::Any, None, iv(0, 3))])
        .await;
    assert!(e.objects(s, "p", at(1)).is_empty());
    assert_eq!(e.objects(s, "p", at(3)), vec![obj(c)]);
    e.space.verify_history().unwrap();
}

async fn op_error(e: &Env, ops: Vec<Op>) -> (usize, OpError) {
    match e.space.write(WriteBatch::new("test", ops)).await {
        Err(SilsilaError::Op { index, error }) => (index, error),
        other => panic!("expected an op error, got {other:?}"),
    }
}

#[tokio::test]
async fn per_op_errors() {
    let (e, s, a, _, _) = functional_env().await;
    let other = e
        .graph
        .create_namespace(&ns_name("other"), Default::default())
        .await
        .unwrap();
    let other = e.graph.space(other).await.unwrap();
    let r = other
        .write(WriteBatch::new(
            "t",
            vec![Op::EnsureNode {
                kind: kind(),
                key: nkey("x"),
            }],
        ))
        .await
        .unwrap();
    let foreign = r.ops[0].node.unwrap();
    e.write(vec![define("i", Cardinality::Functional, ValueType::Int)])
        .await;
    e.write(vec![define(
        "k",
        Cardinality::Multi,
        ValueType::Node {
            kind: Some(NodeKind::new("Org").unwrap()),
        },
    )])
    .await;
    let appends = e.store.append_count();
    let cases: Vec<(Vec<Op>, usize, OpError)> = vec![
        (
            vec![
                Op::EnsureNode {
                    kind: kind(),
                    key: nkey("z"),
                },
                assert_op(foreign, "p", value(node_obj(a), "e"), since(0)),
            ],
            1,
            OpError::UnknownNode,
        ),
        (
            vec![assert_op(s, "p", value(node_obj(foreign), "e"), since(0))],
            0,
            OpError::UnknownNode,
        ),
        (
            vec![Op::Assert {
                subject: NodeRef::Key {
                    kind: kind(),
                    key: nkey("missing"),
                },
                predicate: pn("p"),
                value: value(node_obj(a), "e"),
                valid: since(0),
            }],
            0,
            OpError::UnknownNode,
        ),
        (
            vec![assert_op(s, "nope", value(node_obj(a), "e"), since(0))],
            0,
            OpError::UnknownPredicate("nope".into()),
        ),
        (
            vec![assert_op(s, "p", value(text_ref("x"), "e"), since(0))],
            0,
            OpError::ValueTypeMismatch("p".into()),
        ),
        (
            vec![assert_op(
                s,
                "i",
                value(lit(Literal::Float(F64::new(1.0).unwrap())), "e"),
                since(0),
            )],
            0,
            OpError::ValueTypeMismatch("i".into()),
        ),
        (
            vec![assert_op(s, "i", value(node_obj(a), "e"), since(0))],
            0,
            OpError::ValueTypeMismatch("i".into()),
        ),
        (
            vec![assert_op(s, "k", value(node_obj(a), "e"), since(0))],
            0,
            OpError::ValueTypeMismatch("k".into()),
        ),
        (
            vec![correct(
                s,
                "p",
                ObjectSelector::Exactly(node_obj(a)),
                Some(value(node_obj(a), "e")),
                since(0),
            )],
            0,
            OpError::SelectorNotAllowed("p".into()),
        ),
        (
            vec![define("p", Cardinality::Multi, node_type())],
            0,
            OpError::PredicateConflict("p".into()),
        ),
        (
            vec![Op::DefinePredicate {
                name: pn("p"),
                cardinality: Cardinality::Functional,
                value_type: node_type(),
                description: "changed".into(),
            }],
            0,
            OpError::PredicateConflict("p".into()),
        ),
        (
            vec![Op::DefinePredicate {
                name: pn("d"),
                cardinality: Cardinality::Multi,
                value_type: ValueType::Int,
                description: "x".repeat(1025),
            }],
            0,
            OpError::TooLarge {
                field: "description",
            },
        ),
        (
            vec![Op::Retract {
                versions: vec![crate::FactVersionId(uuid::Uuid::from_u128(5))],
            }],
            0,
            OpError::UnknownVersion(crate::FactVersionId(uuid::Uuid::from_u128(5))),
        ),
        (
            vec![assert_op(s, "p", value(node_obj(a), ""), since(0))],
            0,
            OpError::TooLarge {
                field: "provenance",
            },
        ),
        (
            vec![
                Op::EnsureNode {
                    kind: kind(),
                    key: nkey("y"),
                },
                end(s, "p", ObjectSelector::Exactly(text_ref("x")), 1),
            ],
            1,
            OpError::ValueTypeMismatch("p".into()),
        ),
    ];
    for (ops, index, error) in cases {
        assert_eq!(op_error(&e, ops).await, (index, error));
    }
    assert_eq!(
        e.store.append_count(),
        appends,
        "failed batches append nothing"
    );
    assert!(
        e.space
            .node(
                &crate::NodeLookup::Key {
                    kind: kind(),
                    key: nkey("z")
                },
                crate::TxView::Current
            )
            .unwrap()
            .is_none()
    );
    // Identical redefinition and an existing node are no-ops.
    let r = e
        .write(vec![
            define("p", Cardinality::Functional, node_type()),
            Op::EnsureNode {
                kind: kind(),
                key: nkey("a"),
            },
        ])
        .await;
    assert!(!r.changed && r.ops.iter().all(|o| o.no_op));
    assert_eq!(r.ops[1].node, Some(a));
}

#[tokio::test]
async fn literal_limits_and_batch_labels() {
    let cfg = SilsilaConfig {
        max_text_literal_bytes: 4,
        max_ops_per_batch: 2,
        ..SilsilaConfig::default()
    };
    let e = Env::with_config(cfg).await;
    e.define("t", Cardinality::Multi, ValueType::Text).await;
    let s = e.node("s").await;
    assert_eq!(
        op_error(
            &e,
            vec![assert_op(s, "t", value(text_ref("12345"), "e"), since(0))]
        )
        .await,
        (0, OpError::TooLarge { field: "literal" })
    );
    let r = e
        .write(vec![assert_op(
            s,
            "t",
            value(text_ref("1234"), "e"),
            since(0),
        )])
        .await;
    assert!(r.changed);
    let three = vec![
        Op::EnsureNode {
            kind: kind(),
            key: nkey("a")
        };
        3
    ];
    assert!(matches!(
        e.space.write(WriteBatch::new("t", three)).await,
        Err(SilsilaError::BatchTooLarge(3))
    ));
    assert!(matches!(
        e.space.write(WriteBatch::new("", vec![])).await,
        Err(SilsilaError::InvalidName { field: "source_id" })
    ));
    assert!(matches!(
        e.space
            .write(WriteBatch::new("t", vec![]).with_key("k".repeat(257)))
            .await,
        Err(SilsilaError::InvalidName {
            field: "idempotency_key"
        })
    ));
    let bad = Interval {
        from: EpochMs(5),
        to: Some(EpochMs(5)),
    };
    assert!(matches!(
        e.space
            .write(WriteBatch::new(
                "t",
                vec![assert_op(s, "t", value(text_ref("a"), "e"), bad)]
            ))
            .await,
        Err(SilsilaError::InvalidInterval)
    ));
}

#[tokio::test]
async fn in_batch_creation_and_self_cancellation() {
    let e = Env::new().await;
    // Predicate and node created in the batch and used by later ops.
    let r = e
        .write(vec![
            define("p", Cardinality::Functional, ValueType::Int),
            Op::EnsureNode {
                kind: kind(),
                key: nkey("s"),
            },
            Op::Assert {
                subject: NodeRef::Key {
                    kind: kind(),
                    key: nkey("s"),
                },
                predicate: pn("p"),
                value: value(lit(Literal::Int(1)), "e"),
                valid: since(0),
            },
            // Inserted above, then closed in the same batch: removed instead of closed.
            Op::Assert {
                subject: NodeRef::Key {
                    kind: kind(),
                    key: nkey("s"),
                },
                predicate: pn("p"),
                value: value(lit(Literal::Int(2)), "e"),
                valid: since(0),
            },
        ])
        .await;
    let s = r.ops[1].node.unwrap();
    assert!(r.ops[2].inserted.is_empty() && r.ops[3].closed.is_empty());
    let h = e.space.history(s, None).unwrap();
    assert_eq!(
        rows(&h),
        vec![(
            FactObject::Literal(Literal::Int(2)),
            since(0),
            1,
            None,
            Asserted,
            None,
            1,
            e.time_of(1)
        )]
    );
    let changes = e.space.revision_changes(r.rev).unwrap();
    assert!(changes.closed.is_empty());
    assert_eq!(changes.inserted.len(), 1);
    // Prior rewiring: B over [5,∞) trims the base version into X = [0,5); C over [0,3) then closes X (in-batch)
    // and its remainder [3,5) points at X's prior, the base version.
    let base = h[0].body.id;
    let r = e
        .write(vec![
            assert_op(s, "p", value(lit(Literal::Int(3)), "e"), since(5)),
            assert_op(s, "p", value(lit(Literal::Int(4)), "e"), iv(0, 3)),
        ])
        .await;
    let changes = e.space.revision_changes(r.rev).unwrap();
    assert_eq!(changes.closed, vec![base]);
    let ins = rows(&changes.inserted);
    assert_eq!(ins.len(), 3);
    assert!(ins.contains(&(
        FactObject::Literal(Literal::Int(2)),
        iv(3, 5),
        2,
        None,
        Trimmed,
        Some(base),
        1,
        e.time_of(1)
    )));
    assert!(
        r.ops[0].inserted.len() == 1,
        "the cancelled remainder is not reported"
    );
    e.space.verify_history().unwrap();
}

#[tokio::test]
async fn empty_batches_with_and_without_key() {
    let e = Env::new().await;
    let appends = e.store.append_count();
    let r = e.space.write(WriteBatch::new("t", vec![])).await.unwrap();
    assert_eq!((r.rev, r.changed, r.deduplicated), (Rev(0), false, false));
    assert_eq!(e.store.append_count(), appends);
    let r = e
        .space
        .write(WriteBatch::new("t", vec![]).with_key("k1"))
        .await
        .unwrap();
    assert_eq!((r.rev, r.changed, r.deduplicated), (Rev(1), false, false));
    assert_eq!(e.space.head(), Rev(1));
    let again = e
        .space
        .write(
            WriteBatch::new(
                "t",
                vec![Op::EnsureNode {
                    kind: kind(),
                    key: nkey("a"),
                }],
            )
            .with_key("k1"),
        )
        .await
        .unwrap();
    assert_eq!(
        (again.rev, again.deduplicated, again.ops.len()),
        (Rev(1), true, 0)
    );
    assert_eq!(e.space.stats().nodes, 0);
}

#[tokio::test]
async fn retract_rules() {
    let (e, s, a, b, _) = functional_env().await;
    let r = e
        .write(vec![assert_op(s, "p", value(node_obj(a), "e"), since(0))])
        .await;
    let v = r.ops[0].inserted[0];
    e.write(vec![assert_op(s, "p", value(node_obj(b), "e"), since(0))])
        .await;
    // Retract of a closed version is a no-op.
    let r = e.write(vec![Op::Retract { versions: vec![v] }]).await;
    assert!(!r.changed && r.ops[0].no_op);
    // Retract of a current version (listed twice: the second is a no-op).
    let r = e
        .space
        .write(WriteBatch::new(
            "t",
            vec![assert_op(s, "p", value(node_obj(a), "e"), iv(20, 30))],
        ))
        .await
        .unwrap();
    let changes = e.space.revision_changes(r.rev).unwrap();
    let x = changes
        .inserted
        .iter()
        .find(|v| v.body.valid == iv(20, 30))
        .unwrap()
        .body
        .id;
    let r = e
        .write(vec![Op::Retract {
            versions: vec![x, x],
        }])
        .await;
    assert!(r.changed);
    assert_eq!(r.ops[0].closed, vec![x]);
    assert!(e.objects(s, "p", at(25)).is_empty());
    let _ = NewValue::new(node_obj(a), Provenance::new("e"));
}
