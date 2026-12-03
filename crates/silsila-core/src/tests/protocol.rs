//! The commit protocol with `MemGraphStore` faults (spec 03 fast item 8), concurrency (item 9) and namespace
//! isolation (item 10).

use std::sync::Arc;

use super::support::*;
use crate::store::Fault;
use crate::{
    Cardinality, EpochMs, FactObject, Literal, NodeRef, ObjectSelector, Op, OpError, PprRequest,
    Rev, SilsilaError, Space, StoreError, TemporalView, TxView, ValidView, ValueType, WriteBatch,
};

/// Everything a reader can observe of a space, for "arena unchanged" and "arena equals store" checks.
fn state(
    s: &Space,
) -> (
    Rev,
    Vec<crate::FactVersion>,
    Vec<crate::NodeRecord>,
    crate::SpaceStats,
) {
    (
        s.head(),
        s.scan_versions(None, 10_000),
        s.scan_nodes(None, 10_000),
        s.stats(),
    )
}

async fn setup() -> (Env, crate::NodeId) {
    let e = Env::new().await;
    e.define("p", Cardinality::Functional, ValueType::Int).await;
    let s = e.node("s").await;
    (e, s)
}

fn int_assert(s: crate::NodeId, v: i64) -> Op {
    assert_op(s, "p", value(lit(Literal::Int(v)), "e"), since(0))
}

#[tokio::test]
async fn fail_before_commit_leaves_the_arena_and_a_retry_succeeds() {
    let (e, s) = setup().await;
    let before = state(&e.space);
    let appends = e.store.append_count();
    e.store.inject_once(Fault::FailBeforeCommit);
    let batch = WriteBatch::new("t", vec![int_assert(s, 1)]).with_key("k1");
    let r = e.space.write(batch.clone()).await;
    assert!(
        matches!(r, Err(SilsilaError::Store(StoreError::Backend(_)))),
        "{r:?}"
    );
    assert_eq!(state(&e.space), before);
    assert_eq!(e.store.append_count(), appends);
    let r = e.space.write(batch).await.unwrap();
    assert!(r.changed && !r.deduplicated);
    assert_eq!(r.rev, before.0.next());
    assert_eq!(
        e.objects(s, "p", at(0)),
        vec![FactObject::Literal(Literal::Int(1))]
    );
}

#[tokio::test]
async fn fail_after_commit_resyncs_and_the_retry_is_deduplicated() {
    let (e, s) = setup().await;
    let head = e.space.head();
    e.store.inject_once(Fault::FailAfterCommit);
    let batch = WriteBatch::new("t", vec![int_assert(s, 1)]).with_key("k1");
    let r = e.space.write(batch.clone()).await;
    assert!(
        matches!(r, Err(SilsilaError::Store(StoreError::Backend(_)))),
        "{r:?}"
    );
    // The arena is behind the store until the next write resynchronises it.
    assert_eq!(e.space.head(), head);
    let r = e.space.write(batch).await.unwrap();
    assert!(r.deduplicated && !r.changed && r.ops.is_empty());
    assert_eq!(r.rev, head.next());
    let reloaded = e.twin_graph().space(e.space.id()).await.unwrap();
    assert_eq!(state(&e.space), state(&reloaded));
    // `refresh` is a no-op when nothing is newer.
    assert_eq!(e.space.refresh().await.unwrap(), head.next());
}

#[tokio::test]
async fn a_foreign_writer_is_caught_up_and_the_write_replanned() {
    let (e, s) = setup().await;
    let twin = e.twin_graph();
    let foreign = twin.space(e.space.id()).await.unwrap();
    let head = e.space.head();
    // The other process asserts 7; ours asserts 8 over the same interval without having seen 7.
    let w = foreign
        .write(WriteBatch::new("other", vec![int_assert(s, 7)]))
        .await
        .unwrap();
    assert_eq!(w.rev, head.next());
    let ours = e
        .space
        .write(WriteBatch::new("t", vec![int_assert(s, 8)]))
        .await
        .unwrap();
    assert_eq!(ours.rev, head.next().next());
    // Replanned on top of the foreign revision: 7 was closed by our assert.
    assert_eq!(ours.ops[0].closed.len(), 1);
    assert_eq!(
        e.objects(s, "p", at(0)),
        vec![FactObject::Literal(Literal::Int(8))]
    );
    assert_eq!(foreign.refresh().await.unwrap(), ours.rev);
    assert_eq!(state(&foreign), state(&e.space));
    // A foreign write with a key that ours reuses: the store reports the duplicate, the arena catches up.
    foreign
        .write(WriteBatch::new("other", vec![int_assert(s, 9)]).with_key("shared"))
        .await
        .unwrap();
    let dup = e
        .space
        .write(WriteBatch::new("t", vec![int_assert(s, 10)]).with_key("shared"))
        .await
        .unwrap();
    assert!(dup.deduplicated);
    assert_eq!(state(&foreign), state(&e.space));
}

#[tokio::test]
async fn injected_conflicts_are_retried_then_reported_as_contention() {
    let (e, s) = setup().await;
    e.store.inject_once(Fault::Conflict);
    let r = e
        .space
        .write(WriteBatch::new("t", vec![int_assert(s, 1)]))
        .await
        .unwrap();
    assert!(r.changed);
    let appends = e.store.append_count();
    let before = state(&e.space);
    for _ in 0..3 {
        e.store.inject_once(Fault::Conflict);
    }
    let r = e
        .space
        .write(WriteBatch::new("t", vec![int_assert(s, 2)]))
        .await;
    assert!(matches!(r, Err(SilsilaError::Contention)), "{r:?}");
    assert_eq!(e.store.append_count(), appends);
    assert_eq!(state(&e.space), before);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn concurrent_writers_produce_gapless_revisions_and_whole_reads() {
    let e = Env::new().await;
    let (tasks, per_task) = (8u64, 100u64);
    let total = tasks * per_task;
    let mut handles = Vec::new();
    for task in 0..tasks {
        let space = e.space.clone();
        handles.push(tokio::spawn(async move {
            for i in 0..per_task {
                // One batch = two new nodes: a reader that saw part of a batch would count an odd number of nodes
                // or a node count that does not match the head. Node-only batches keep 800 writes inside the fast
                // tier's per-test budget; the fact paths under one writer lock are the same code.
                let n = |x: &str| Op::EnsureNode {
                    kind: kind(),
                    key: nkey(&format!("{x}{task}-{i}")),
                };
                let r = space
                    .write(WriteBatch::new("w", vec![n("a"), n("b")]))
                    .await
                    .unwrap();
                assert!(r.changed);
            }
        }));
    }
    let reader = {
        let space = e.space.clone();
        tokio::spawn(async move {
            // A bounded number of reads interleaved with the writers (an unbounded spin would only burn CPU).
            for reads in 1..=256u32 {
                let st = space.stats();
                assert_eq!(st.nodes, 2 * st.head.0, "a partial revision was visible");
                if st.head.0 == total {
                    return reads;
                }
                tokio::task::yield_now().await;
            }
            256
        })
    };
    for h in handles {
        h.await.unwrap();
    }
    assert!(reader.await.unwrap() >= 1);
    let head = e.space.head();
    assert_eq!(head.0, total);
    let revs: Vec<Rev> = (1..=head.0)
        .filter_map(|r| e.space.revision(Rev(r)).map(|i| i.rev))
        .collect();
    assert_eq!(revs, (1..=head.0).map(Rev).collect::<Vec<_>>());
    // Every revision holds exactly the two nodes of one batch, and replaying the committed batches in revision
    // order gives the same state.
    let nodes = e.space.scan_nodes(None, 10_000);
    assert_eq!(nodes.len() as u64, 2 * total);
    for (r, pair) in nodes.chunks(2).enumerate() {
        let rev = Rev(r as u64 + 1);
        assert!(pair.iter().all(|n| n.created_rev == rev));
        let mut k: Vec<&str> = pair.iter().map(|n| n.key.as_str()).collect();
        k.sort_unstable();
        assert!(k[0].starts_with('a') && k[1].starts_with('b') && k[0][1..] == k[1][1..]);
    }
    let replay = e.twin_graph().space(e.space.id()).await.unwrap();
    assert_eq!(state(&replay), state(&e.space));
}

#[tokio::test]
async fn namespaces_are_isolated() {
    let e = Env::new().await;
    let other = e
        .graph
        .create_namespace(&ns_name("other"), Default::default())
        .await
        .unwrap();
    let b = e.graph.space(other).await.unwrap();
    // Identical kinds, keys, predicates and facts in both.
    let fill = |space: Arc<Space>| async move {
        let ops = vec![
            define("link", Cardinality::Multi, node_type()),
            Op::EnsureNode {
                kind: kind(),
                key: nkey("x"),
            },
            Op::EnsureNode {
                kind: kind(),
                key: nkey("y"),
            },
            Op::Assert {
                subject: NodeRef::Key {
                    kind: kind(),
                    key: nkey("x"),
                },
                predicate: pn("link"),
                value: value(
                    crate::FactObjectRef::Node(NodeRef::Key {
                        kind: kind(),
                        key: nkey("y"),
                    }),
                    "e",
                ),
                valid: since(0),
            },
        ];
        let r = space.write(WriteBatch::new("t", ops)).await.unwrap();
        (r.ops[1].node.unwrap(), r.ops[2].node.unwrap())
    };
    let (ax, ay) = fill(e.space.clone()).await;
    let (bx, by) = fill(b.clone()).await;
    assert_ne!(ax, bx);
    let b_answers = |b: &Space| {
        let ppr = b
            .ppr(&PprRequest::new(
                vec![(bx, 1.0)],
                TemporalView::current(EpochMs(1)),
            ))
            .unwrap();
        (
            state(b),
            b.timeline(bx, TxView::Current, None).unwrap(),
            format!("{ppr:?}"),
        )
    };
    let before = b_answers(&b);
    // Writes to A change nothing in B.
    e.write(vec![
        retract_matching(ax, "link", ObjectSelector::Any),
        assert_op(ax, "link", value(node_obj(ax), "e"), since(0)),
    ])
    .await;
    assert_eq!(b_answers(&b), before);
    // B's ids are unknown in A: as PPR seeds and as node references.
    let ppr = e
        .space
        .ppr(&PprRequest::new(
            vec![(bx, 1.0), (ay, 1.0)],
            TemporalView {
                tx: TxView::Current,
                valid: ValidView::All,
            },
        ))
        .unwrap();
    assert_eq!(ppr.unknown_seeds, vec![bx]);
    let r = e
        .space
        .write(WriteBatch::new(
            "t",
            vec![assert_op(by, "link", value(node_obj(ay), "e"), since(0))],
        ))
        .await;
    assert!(matches!(
        r,
        Err(SilsilaError::Op {
            index: 0,
            error: OpError::UnknownNode
        })
    ));
    assert!(e.objects(by, "link", at(0)).is_empty());
}
