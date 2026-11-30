//! Contract cases: child runs (spec 01 §5.7, §7.1 finalize).

use serde_json::json;

use super::ContractEnv;
use super::fixture::{Fx, Must, assert_err, child_entry, local, promise, req};
use crate::error::ZaaminError;
use crate::handles::child_idempotency_key;
use crate::ids::{LeaseToken, RunId};
use crate::promise::{PromiseSettlement, Rejection};
use crate::state::{EntryKind, RunStatus};
use crate::store::{AwaitOutcome, EnqueueRequest, NewEntry, ParentLink, RunFilter};
use crate::workflow::RunFailure;

fn child_id(n: u128) -> RunId {
    RunId(uuid::Uuid::from_u128(
        0xC1D0_0000_0000_4000_8000_0000_0000_0100 | n,
    ))
}

fn child_req(parent: RunId, id: RunId) -> EnqueueRequest {
    EnqueueRequest {
        run_id: Some(id),
        idempotency_key: Some(child_idempotency_key(&parent, "c")),
        parent: Some(ParentLink {
            parent_run_id: parent,
            promise_name: "child:c".to_owned(),
            cancel_with_parent: true,
        }),
        ..req(json!({"child": "c"}))
    }
}

/// A running parent with child `c` enqueued at seq 0 and parked on `child:c` at seq 1; returns the parent and
/// the claimed child's lease.
async fn parent_waiting_on_child(fx: &Fx<'_>) -> (RunId, LeaseToken) {
    let (p, lp) = fx.running(json!("parent")).await;
    let c = child_id(1);
    fx.store
        .enqueue_child(&lp, &[], child_entry(0, "c", c), child_req(p, c))
        .await
        .must("enqueue child");
    assert_eq!(
        fx.store
            .promise_await(
                &lp,
                &[],
                promise(1, EntryKind::PromiseAwait, "child:c"),
                None
            )
            .await
            .must("await child"),
        AwaitOutcome::Parked
    );
    let lc = fx.claim_only(c, 2).await.lease;
    (p, lc)
}

/// `enqueue_child` is idempotent across replays: same journaled id and key → the same child, one row.
pub async fn enqueue_child_idempotent_on_replay(env: &dyn ContractEnv) {
    let fx = Fx::new(env);
    let (p, lp) = fx.running(json!("parent")).await;
    let c = child_id(2);
    let got = fx
        .store
        .enqueue_child(&lp, &[], child_entry(0, "c", c), child_req(p, c))
        .await
        .must("first");
    assert_eq!(got, c);
    let r = fx.run(c).await;
    assert_eq!(r.status, RunStatus::Queued);
    assert_eq!(r.parent_run_id, Some(p));
    assert_eq!(r.parent_promise.as_deref(), Some("child:c"));
    assert!(r.cancel_with_parent);
    assert_eq!(r.idempotency_key, Some(child_idempotency_key(&p, "c")));
    assert_eq!(fx.entry(p, 0).await.output, Some(json!(c.to_string())));
    // The child is claimed by someone else, then the parent is reclaimed and replays the enqueue.
    fx.claim_only(c, 3).await;
    let lp2 = fx.reclaim(p, 2).await;
    let again = fx
        .store
        .enqueue_child(&lp2, &[], child_entry(0, "c", c), child_req(p, c))
        .await
        .must("replay");
    assert_eq!(again, c);
    let children = fx
        .store
        .list_runs(&RunFilter {
            parent_run_id: Some(p),
            ..RunFilter::default()
        })
        .await
        .must("list children");
    assert_eq!(children.len(), 1);
    assert_eq!(fx.status(c).await, RunStatus::Running);
}

/// A completed child resolves the parent's `child:{name}` promise with its output and wakes the parent.
pub async fn child_completion_settles_parent_promise(env: &dyn ContractEnv) {
    let fx = Fx::new(env);
    let (p, lc) = parent_waiting_on_child(&fx).await;
    fx.store
        .complete(&lc, &[], json!({"answer": 42}))
        .await
        .must("child completes");
    assert_eq!(
        fx.settlement(p, "child:c").await,
        Some(PromiseSettlement::Resolved(json!({"answer": 42})))
    );
    assert_eq!(fx.status(p).await, RunStatus::Queued);
    let lp = fx.claim_only(p, 1).await.lease;
    assert_eq!(
        fx.store
            .promise_await(
                &lp,
                &[],
                promise(1, EntryKind::PromiseAwait, "child:c"),
                None
            )
            .await
            .must("replay"),
        AwaitOutcome::Settled(PromiseSettlement::Resolved(json!({"answer": 42})))
    );
}

/// A failed child rejects the parent's promise with `child_failed`; a cancelled one with `child_cancelled`.
pub async fn child_failure_rejects_parent_promise(env: &dyn ContractEnv) {
    let fx = Fx::new(env);
    let (p, lc) = parent_waiting_on_child(&fx).await;
    fx.store
        .fail(
            &lc,
            &[],
            RunFailure {
                code: "boom".to_owned(),
                message: "it broke".to_owned(),
            },
        )
        .await
        .must("child fails");
    // The whole settlement is pinned: it is journaled by the parent and digested for Duplicate/Conflict, so
    // every store must build the same value (the child's code only, never its free-text message).
    assert_eq!(
        fx.settlement(p, "child:c").await,
        Some(PromiseSettlement::Rejected(Rejection {
            code: "child_failed".to_owned(),
            message: "child run failed: boom".to_owned(),
        }))
    );
    assert_eq!(fx.status(p).await, RunStatus::Queued);
    fx.claim_only(p, 1).await;
    // Cancelled child.
    let (p2, lc2) = {
        let (p2, lp2) = fx.running(json!("parent 2")).await;
        let c = child_id(9);
        fx.store
            .enqueue_child(&lp2, &[], child_entry(0, "c", c), child_req(p2, c))
            .await
            .must("enqueue child 2");
        let lc2 = fx.claim_only(c, 2).await.lease;
        (p2, lc2)
    };
    fx.store
        .cancel_run(&lc2.run_id, "stop")
        .await
        .must("cancel child");
    fx.store
        .finish_cancelled(&lc2, &[])
        .await
        .must("child cancelled");
    assert_eq!(
        fx.settlement(p2, "child:c").await,
        Some(PromiseSettlement::Rejected(Rejection {
            code: "child_cancelled".to_owned(),
            message: "child run cancelled".to_owned(),
        }))
    );
    assert_eq!(
        fx.status(p2).await,
        RunStatus::Running,
        "parent not parked: not requeued"
    );
}

/// A repeated `enqueue_child` (a retry after an ambiguous commit) answers the recorded child and inserts nothing:
/// also when the request names neither an id nor a key, and after retention deleted the child. Locals are flushed.
pub async fn enqueue_child_retry_returns_recorded_child(env: &dyn ContractEnv) {
    let fx = Fx::new(env);
    let (p, lp) = fx.running(json!("parent")).await;
    // Without an id and a key, only the entry identifies the child.
    let anonymous = || EnqueueRequest {
        run_id: None,
        idempotency_key: None,
        ..child_req(p, child_id(3))
    };
    let entry = || NewEntry {
        output: None,
        ..child_entry(0, "c", child_id(3))
    };
    let enqueue = async |locals: Vec<NewEntry>| {
        fx.store
            .enqueue_child(&lp, &locals, entry(), anonymous())
            .await
    };
    let first = enqueue(vec![]).await.must("first");
    assert_eq!(fx.entry(p, 0).await.output, Some(json!(first.to_string())));
    assert_eq!(enqueue(vec![]).await.must("retry"), first);
    assert_eq!(fx.all_runs().await.len(), 2, "no second child");
    // The same after the child finished and retention deleted it; only the locals are written.
    let lc = fx.claim_only(first, 2).await.lease;
    fx.store.complete(&lc, &[], json!(1)).await.must("complete");
    fx.advance(1).await;
    let cutoff = fx.now().await;
    let deleted = fx.store.delete_terminal_before(cutoff, 10).await;
    assert_eq!(deleted.must("retention"), 1);
    let locals = vec![local(1, EntryKind::Random, json!(7))];
    assert_eq!(enqueue(locals).await.must("late retry"), first);
    assert_eq!(fx.entry(p, 1).await.output, Some(json!(7)));
    assert_eq!(fx.all_runs().await.len(), 1, "no second child");
    // The same with a caller-chosen id and key, which retention freed too.
    let c = child_id(4);
    let named = |name: &str, id: RunId| EnqueueRequest {
        idempotency_key: Some(child_idempotency_key(&p, name)),
        parent: Some(ParentLink {
            parent_run_id: p,
            promise_name: format!("child:{name}"),
            cancel_with_parent: true,
        }),
        ..child_req(p, id)
    };
    let req = || named("d", c);
    for _ in 0..2 {
        let got = fx
            .store
            .enqueue_child(&lp, &[], child_entry(2, "d", c), req())
            .await
            .must("caller-chosen id");
        assert_eq!(got, c);
    }
    fx.store.cancel_run(&c, "x").await.must("cancel");
    fx.advance(1).await;
    let cutoff = fx.now().await;
    let deleted = fx.store.delete_terminal_before(cutoff, 10).await;
    assert_eq!(deleted.must("retention"), 1);
    let before = fx.snapshot().await;
    let again = fx
        .store
        .enqueue_child(&lp, &[], child_entry(2, "d", c), req())
        .await
        .must("late retry with an id");
    assert_eq!(again, c);
    // Another operation, or another child, at the recorded position is a conflict.
    let conflict = ZaaminError::JournalConflict { seq: 2 };
    for (entry, req) in [
        (child_entry(2, "e", c), named("e", c)),
        (child_entry(2, "d", child_id(5)), req()),
        (child_entry(2, "d", c), named("d", child_id(5))),
    ] {
        assert_err(
            fx.store.enqueue_child(&lp, &[], entry, req).await,
            &conflict,
            "another child",
        );
    }
    assert_eq!(fx.snapshot().await, before);
}

/// The `child` entry records the id `enqueue_child` returns; an entry that names another run is refused.
pub async fn enqueue_child_records_the_child_it_returns(env: &dyn ContractEnv) {
    let fx = Fx::new(env);
    let (p, lp) = fx.running(json!("parent")).await;
    let before = fx.snapshot().await;
    let wrong = child_entry(0, "c", child_id(8));
    assert_err(
        fx.store
            .enqueue_child(&lp, &[], wrong, child_req(p, child_id(7)))
            .await,
        &ZaaminError::JournalConflict { seq: 0 },
        "the entry names another run",
    );
    assert_eq!(fx.snapshot().await, before);
    // The key already names the child: its id is returned and recorded.
    let c = child_id(7);
    let entry = || NewEntry {
        output: None,
        ..child_entry(0, "c", c)
    };
    let got = fx
        .store
        .enqueue_child(&lp, &[], entry(), child_req(p, c))
        .await
        .must("by id");
    assert_eq!(got, c);
    let by_key = EnqueueRequest {
        run_id: None,
        ..child_req(p, c)
    };
    let second = NewEntry { seq: 1, ..entry() };
    let got = fx
        .store
        .enqueue_child(&lp, &[], second, by_key)
        .await
        .must("by key");
    assert_eq!(got, c);
    for seq in [0, 1] {
        assert_eq!(fx.entry(p, seq).await.output, Some(json!(c.to_string())));
    }
}

/// Only `enqueue_child` makes a child: `enqueue` refuses a parent link and a child's idempotency key, and writes
/// nothing. A forged child would miss the parent's journal and its termination, and a taken key would stop the real
/// child from being enqueued.
pub async fn external_child_links_rejected(env: &dyn ContractEnv) {
    let fx = Fx::new(env);
    let (p, lp) = fx.running(json!("parent")).await;
    let c = child_id(1);
    let before = fx.snapshot().await;
    let linked = EnqueueRequest {
        idempotency_key: None,
        ..child_req(p, c)
    };
    assert_err(
        fx.store.enqueue(linked).await,
        &ZaaminError::InvalidName { what: "parent" },
        "a parent link",
    );
    for key in [child_idempotency_key(&p, "c"), "child:".to_owned()] {
        let keyed = EnqueueRequest {
            idempotency_key: Some(key),
            ..req(json!({"child": "c"}))
        };
        assert_err(
            fx.store.enqueue(keyed).await,
            &ZaaminError::ReservedName,
            "a child's key",
        );
    }
    assert_eq!(fx.snapshot().await, before);
    // Keys that merely look similar are the caller's, and the engine's own path is unchanged.
    let similar = EnqueueRequest {
        idempotency_key: Some("children".to_owned()),
        ..req(json!(1))
    };
    fx.store.enqueue(similar).await.must("another key");
    fx.store
        .enqueue_child(&lp, &[], child_entry(0, "c", c), child_req(p, c))
        .await
        .must("enqueue_child");
    assert_eq!(fx.run(c).await.parent_run_id, Some(p));
}

/// `enqueue_child` makes a child of the leased run only: a parent link to another run, or a child's key of another
/// run, is refused and nothing is written.
pub async fn child_links_name_the_leased_run(env: &dyn ContractEnv) {
    let fx = Fx::new(env);
    let (p, lp) = fx.running(json!("parent")).await;
    let other = fx.start(json!("other")).await;
    let c = child_id(1);
    let before = fx.snapshot().await;
    let foreign_link = EnqueueRequest {
        parent: child_req(other, c).parent,
        ..child_req(p, c)
    };
    let foreign_key = EnqueueRequest {
        idempotency_key: Some(child_idempotency_key(&other, "c")),
        ..child_req(p, c)
    };
    // The same within one run: the key and the promise are those of the entry's name.
    let mut siblings_promise = child_req(p, c);
    if let Some(link) = &mut siblings_promise.parent {
        link.promise_name = "child:sibling".to_owned();
    }
    let siblings_key = EnqueueRequest {
        idempotency_key: Some(child_idempotency_key(&p, "sibling")),
        ..child_req(p, c)
    };
    let key_without_link = EnqueueRequest {
        parent: None,
        ..child_req(p, c)
    };
    let bad_parent = ZaaminError::InvalidName { what: "parent" };
    for (r, want) in [
        (foreign_link, bad_parent.clone()),
        (siblings_promise, bad_parent.clone()),
        (foreign_key, ZaaminError::ReservedName),
        (siblings_key, ZaaminError::ReservedName),
        (key_without_link, bad_parent),
    ] {
        assert_err(
            fx.store
                .enqueue_child(&lp, &[], child_entry(0, "c", c), r)
                .await,
            &want,
            "another run's child",
        );
    }
    assert_eq!(fx.snapshot().await, before);
    fx.store
        .enqueue_child(&lp, &[], child_entry(0, "c", c), child_req(p, c))
        .await
        .must("its own child");
}
