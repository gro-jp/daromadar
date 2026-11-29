//! Contract cases: child runs (spec 01 §5.7, §7.1 finalize).

use serde_json::json;

use super::ContractEnv;
use super::fixture::{Fx, Must, child_entry, promise, req};
use crate::handles::child_idempotency_key;
use crate::ids::{LeaseToken, RunId};
use crate::promise::{PromiseSettlement, Rejection};
use crate::state::{EntryKind, RunStatus};
use crate::store::{AwaitOutcome, EnqueueRequest, ParentLink, RunFilter};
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
