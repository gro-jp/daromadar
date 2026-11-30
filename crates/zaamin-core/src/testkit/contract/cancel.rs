//! Contract cases: cancellation and the cancellation fence (G5, spec 01 §5.6, §7.1, §10.4, §10.7).

use serde_json::json;

use super::ContractEnv;
use super::fixture::{
    Fx, LEASE_MS, Must, acquire, amo, child_entry, local, promise, release, req, step, timer,
};
use crate::handles::child_idempotency_key;
use crate::ids::{LeaseToken, RunId};
use crate::state::{EntryKind, EntryState, PromiseState, RunStatus};
use crate::step::StepFailure;
use crate::store::{
    AwaitOutcome, CancelOutcome, EnqueueRequest, LockOutcome, NewEntry, ParentLink, RetryOutcome,
    StartOutcome, TimerOutcome,
};

/// Cancelling a queued run finalizes it at once.
pub async fn cancel_queued_finalizes(env: &dyn ContractEnv) {
    let fx = Fx::new(env);
    let id = fx.start(json!(1)).await;
    let now = fx.now().await;
    assert_eq!(
        fx.store.cancel_run(&id, "user").await.must("cancel"),
        CancelOutcome::Finalized
    );
    let r = fx.run(id).await;
    assert_eq!(r.status, RunStatus::Cancelled);
    assert_eq!((r.finished_at_ms, r.next_wake_at_ms), (Some(now), None));
    assert!(fx.claim_max(1, 5).await.is_empty());
    let ghost = RunId(uuid::Uuid::from_u128(0xBEEF));
    assert_eq!(
        fx.store.cancel_run(&ghost, "x").await,
        Err(crate::error::ZaaminError::RunNotFound { run_id: ghost })
    );
}

/// Cancelling a parked run finalizes it and cancels its pending promises.
pub async fn cancel_waiting_finalizes_cancels_promises(env: &dyn ContractEnv) {
    let fx = Fx::new(env);
    let (id, lease) = fx.running(json!(1)).await;
    fx.store
        .promise_await(&lease, &[], promise(0, EntryKind::PromiseAwait, "p"), None)
        .await
        .must("park");
    assert_eq!(
        fx.store.cancel_run(&id, "user").await.must("cancel"),
        CancelOutcome::Finalized
    );
    let r = fx.run(id).await;
    assert_eq!((r.status, r.wait_kind), (RunStatus::Cancelled, None));
    let p = fx.promise(id, "p").await;
    assert_eq!(p.state, PromiseState::Cancelled);
    assert_eq!(
        fx.store.cancel_run(&id, "again").await.must("cancel again"),
        CancelOutcome::AlreadyTerminal(RunStatus::Cancelled)
    );
}

/// Cancelling a running run only sets the flag (and reason); the run keeps its lease.
pub async fn cancel_running_sets_flag(env: &dyn ContractEnv) {
    let fx = Fx::new(env);
    let (id, lease) = fx.running(json!(1)).await;
    let now = fx.now().await;
    assert_eq!(
        fx.store.cancel_run(&id, "user asked").await.must("cancel"),
        CancelOutcome::Requested
    );
    let r = fx.run(id).await;
    assert_eq!(r.status, RunStatus::Running);
    assert_eq!(r.cancel_requested_at_ms, Some(now));
    assert_eq!(r.cancel_reason.as_deref(), Some("user asked"));
    assert_eq!(r.lease_epoch, lease.epoch);
    assert!(
        fx.store
            .renew(&lease, LEASE_MS)
            .await
            .must("renew")
            .cancel_requested
    );
    // A second request keeps the first time and reason.
    fx.advance(5).await;
    assert_eq!(
        fx.store.cancel_run(&id, "again").await.must("cancel again"),
        CancelOutcome::Requested
    );
    let r = fx.run(id).await;
    assert_eq!(r.cancel_requested_at_ms, Some(now));
    assert_eq!(r.cancel_reason.as_deref(), Some("user asked"));
}

/// Cancelling a terminal run changes nothing.
pub async fn cancel_terminal_noop(env: &dyn ContractEnv) {
    let fx = Fx::new(env);
    let (id, lease) = fx.running(json!(1)).await;
    fx.store
        .complete(&lease, &[], json!("out"))
        .await
        .must("complete");
    let before = fx.run(id).await;
    fx.advance(10).await;
    assert_eq!(
        fx.store.cancel_run(&id, "late").await.must("cancel"),
        CancelOutcome::AlreadyTerminal(RunStatus::Completed)
    );
    assert_eq!(fx.run(id).await, before);
}

fn child_req(parent: RunId, name: &str, id: RunId, cancel_with_parent: bool) -> EnqueueRequest {
    EnqueueRequest {
        run_id: Some(id),
        idempotency_key: Some(child_idempotency_key(&parent, name)),
        parent: Some(ParentLink {
            parent_run_id: parent,
            promise_name: format!("child:{name}"),
            cancel_with_parent,
        }),
        ..req(json!({"child": name}))
    }
}

fn kid(n: u128) -> RunId {
    RunId(uuid::Uuid::from_u128(
        0xC1D0_0000_0000_4000_8000_0000_0000_0000 | n,
    ))
}

/// A parent's terminal transition cancels its `cancel_with_parent` children: queued, waiting and blocked ones are
/// finalized `cancelled` in the same transaction, running ones get the flag and see it at renewal; others are
/// untouched (spec 01 §7.1, §10.7).
pub async fn cancel_cascades_to_children(env: &dyn ContractEnv) {
    let fx = Fx::new(env);
    let (p, lp) = fx.running(json!("parent")).await;
    let names = ["queued", "running", "waiting", "blocked", "detached"];
    for (i, n) in names.iter().enumerate() {
        let seq = u32::try_from(i).unwrap_or(0);
        let id = kid(seq.into());
        fx.store
            .enqueue_child(
                &lp,
                &[],
                child_entry(seq, n, id),
                child_req(p, n, id, *n != "detached"),
            )
            .await
            .must("enqueue child");
    }
    let (running, waiting, blocked) = (kid(1), kid(2), kid(3));
    let mut leases = Vec::new();
    for c in fx.claim_max(2, 10).await {
        leases.push(c.lease);
    }
    assert_eq!(leases.len(), 5);
    let lease_of = |id: RunId| -> LeaseToken {
        leases
            .iter()
            .find(|l| l.run_id == id)
            .cloned()
            .must("child lease")
    };
    // queued + detached go back to queued; waiting parks; blocked becomes nondeterministic.
    for id in [kid(0), kid(4)] {
        fx.store.release_lease(&lease_of(id)).await.must("release");
    }
    fx.store
        .promise_await(
            &lease_of(waiting),
            &[],
            promise(0, EntryKind::PromiseAwait, "p"),
            None,
        )
        .await
        .must("child parks");
    let v = crate::interrupt::BlockReason::DeterminismViolation(Box::new(
        crate::interrupt::DeterminismViolation {
            run_id: blocked,
            seq: 0,
            recorded: None,
            requested: None,
        },
    ));
    fx.store.block(&lease_of(blocked), &v).await.must("block");
    // The parent parks on a child and is cancelled while parked.
    fx.store
        .promise_await(
            &lp,
            &[],
            promise(5, EntryKind::PromiseAwait, "child:queued"),
            None,
        )
        .await
        .must("parent parks");
    let now = fx.now().await;
    assert_eq!(
        fx.store.cancel_run(&p, "user").await.must("cancel parent"),
        CancelOutcome::Finalized
    );
    for id in [kid(0), waiting] {
        let r = fx.run(id).await;
        assert_eq!(
            (r.status, r.next_wake_at_ms, r.finished_at_ms),
            (RunStatus::Cancelled, None, Some(now))
        );
        assert_eq!(r.cancel_requested_at_ms, Some(now));
        assert_eq!(r.cancel_reason.as_deref(), Some("parent_terminal"));
        assert_eq!(r.wait_kind, None);
    }
    assert_eq!(
        fx.promise(waiting, "p").await.state,
        PromiseState::Cancelled,
        "the child's own finalize list ran"
    );
    let r = fx.run(running).await;
    assert_eq!(r.status, RunStatus::Running);
    assert!(r.cancel_requested_at_ms.is_some());
    assert!(
        fx.store
            .renew(&lease_of(running), LEASE_MS)
            .await
            .must("renew")
            .cancel_requested
    );
    let r = fx.run(blocked).await;
    assert_eq!(r.status, RunStatus::Cancelled);
    assert!(r.finished_at_ms.is_some());
    let r = fx.run(kid(4)).await;
    assert_eq!(
        (r.status, r.cancel_requested_at_ms),
        (RunStatus::Queued, None)
    );
    // Only the detached child is left to claim.
    let claimed: Vec<_> = fx
        .claim_max(3, 10)
        .await
        .iter()
        .map(|c| (c.lease.run_id, c.cancel_requested))
        .collect();
    assert_eq!(claimed, vec![(kid(4), false)]);
}

/// A `cancel_with_parent` child parked as the first waiter of a key is finalized with its parent and loses its
/// waiter row in the same transaction, so the key goes to the next waiter in FIFO order, never to the cancelled
/// child (agy M1 review Part 1 #1).
pub async fn parent_terminal_child_lock_waiter_removed(env: &dyn ContractEnv) {
    let fx = Fx::new(env);
    let (holder, lh) = fx.running(json!("holder")).await;
    assert_eq!(
        fx.store
            .lock_acquire(&lh, &[], acquire(0, "k"), "k")
            .await
            .must("holder locks"),
        LockOutcome::Granted
    );
    let (p, lp) = fx.running(json!("parent")).await;
    let child = kid(7);
    fx.store
        .enqueue_child(
            &lp,
            &[],
            child_entry(0, "c", child),
            child_req(p, "c", child, true),
        )
        .await
        .must("enqueue child");
    let lc = fx.claim_only(child, 2).await.lease;
    assert_eq!(
        fx.store
            .lock_acquire(&lc, &[], acquire(0, "k"), "k")
            .await
            .must("child waits first"),
        LockOutcome::Parked
    );
    let (second, ls) = fx.running(json!("second")).await;
    assert_eq!(
        fx.store
            .lock_acquire(&ls, &[], acquire(0, "k"), "k")
            .await
            .must("second waits"),
        LockOutcome::Parked
    );
    fx.store
        .complete(&lp, &[], json!("parent done"))
        .await
        .must("parent completes");
    let r = fx.run(child).await;
    assert_eq!(
        (r.status, r.wait_kind, r.next_wake_at_ms),
        (RunStatus::Cancelled, None, None)
    );
    fx.store
        .lock_release(&lh, &[], release(1, "k"), "k")
        .await
        .must("holder releases");
    assert_eq!(
        fx.status(second).await,
        RunStatus::Queued,
        "the key went to the live waiter"
    );
    assert_eq!(fx.status(child).await, RunStatus::Cancelled);
    let c = fx.claim_only(second, 3).await;
    assert_eq!(
        fx.store
            .lock_acquire(&c.lease, &[], acquire(0, "k"), "k")
            .await
            .must("replayed acquire"),
        LockOutcome::Granted
    );
    assert_eq!(fx.status(holder).await, RunStatus::Running);
}

/// A running run with all locals, ready to be cancelled.
async fn cancel_requested(fx: &Fx<'_>) -> (RunId, LeaseToken) {
    let (id, lease) = fx.running(json!("c")).await;
    assert_eq!(
        fx.store.cancel_run(&id, "user").await.must("cancel"),
        CancelOutcome::Requested
    );
    (id, lease)
}

/// After a `Cancelled` outcome: still running under the same lease, locals committed, then `finish_cancelled`.
async fn assert_fenced_then_finish(fx: &Fx<'_>, id: RunId, lease: &LeaseToken) {
    let r = fx.run(id).await;
    assert_eq!(r.status, RunStatus::Running, "the fence does not park");
    assert_eq!((r.lease_epoch, r.wait_kind), (lease.epoch, None));
    assert!(fx.has_entry(id, 0).await, "locals committed");
    fx.store
        .finish_cancelled(lease, &[])
        .await
        .must("finish cancelled");
    assert_eq!(fx.status(id).await, RunStatus::Cancelled);
}

fn locals() -> [NewEntry; 1] {
    [local(0, EntryKind::Now, json!(1))]
}

/// Cancel committed before a `Deadline::None` promise park: the await returns `Cancelled` and does not park.
pub async fn cancel_then_promise_park_no_deadline_returns_cancelled(env: &dyn ContractEnv) {
    let fx = Fx::new(env);
    let (id, lease) = cancel_requested(&fx).await;
    let out = fx
        .store
        .promise_await(
            &lease,
            &locals(),
            promise(1, EntryKind::PromiseAwait, "p"),
            None,
        )
        .await
        .must("await");
    assert_eq!(out, AwaitOutcome::Cancelled);
    assert_eq!(fx.entry(id, 1).await.state, EntryState::Waiting);
    assert_eq!(fx.promise(id, "p").await.state, PromiseState::Pending);
    assert_fenced_then_finish(&fx, id, &lease).await;
    assert_eq!(fx.promise(id, "p").await.state, PromiseState::Cancelled);
}

/// Cancel committed before a timer park: `Cancelled`, entry `waiting`, not parked.
pub async fn cancel_then_timer_park_returns_cancelled(env: &dyn ContractEnv) {
    let fx = Fx::new(env);
    let (id, lease) = cancel_requested(&fx).await;
    let wake = fx.now().await + 60_000;
    let out = fx
        .store
        .park_timer(&lease, &locals(), timer(1, "t"), wake)
        .await
        .must("park");
    assert_eq!(out, TimerOutcome::Cancelled);
    let e = fx.entry(id, 1).await;
    assert_eq!((e.state, e.wake_at_ms), (EntryState::Waiting, Some(wake)));
    assert_fenced_then_finish(&fx, id, &lease).await;
}

/// Cancel committed before a contended acquire: `Cancelled`, no waiter row, not parked.
pub async fn cancel_then_lock_contended_returns_cancelled_no_waiter(env: &dyn ContractEnv) {
    let fx = Fx::new(env);
    let (holder, lh) = fx.running(json!("holder")).await;
    fx.store
        .lock_acquire(&lh, &[], acquire(0, "k"), "k")
        .await
        .must("holder locks");
    let (id, lease) = cancel_requested(&fx).await;
    let out = fx
        .store
        .lock_acquire(&lease, &locals(), acquire(1, "k"), "k")
        .await
        .must("acquire");
    assert_eq!(out, LockOutcome::Cancelled);
    assert_eq!(fx.entry(id, 1).await.state, EntryState::Waiting);
    // No waiter row: the release frees the key instead of handing it to the cancelled run.
    fx.store
        .lock_release(&lh, &[], release(1, "k"), "k")
        .await
        .must("release");
    assert_eq!(fx.status(id).await, RunStatus::Running);
    let again = fx
        .store
        .lock_acquire(&lh, &[], acquire(2, "k"), "k")
        .await
        .must("re-acquire");
    assert_eq!(again, LockOutcome::Granted);
    assert_eq!(fx.status(holder).await, RunStatus::Running);
    assert_fenced_then_finish(&fx, id, &lease).await;
}

/// Cancel committed before a retry park: `Cancelled`, `retry_wait` recorded, not parked.
pub async fn cancel_then_retry_park_returns_cancelled(env: &dyn ContractEnv) {
    let fx = Fx::new(env);
    let (id, lease) = cancel_requested(&fx).await;
    let at = fx.now().await + 60_000;
    let out = fx
        .store
        .record_step_retry(
            &lease,
            &locals(),
            NewEntry {
                attempt: 1,
                ..step(1, "s", EntryState::RetryWait, None)
            },
            StepFailure {
                code: "flaky".to_owned(),
                message: String::new(),
                attempts: 1,
            },
            at,
            true,
        )
        .await
        .must("retry");
    assert_eq!(out, RetryOutcome::Cancelled);
    let e = fx.entry(id, 1).await;
    assert_eq!((e.state, e.retry_at_ms), (EntryState::RetryWait, Some(at)));
    assert_fenced_then_finish(&fx, id, &lease).await;
}

/// A park that commits before the cancel is finalized directly by `cancel_run` (every park kind).
pub async fn park_then_cancel_finalizes_directly(env: &dyn ContractEnv) {
    let fx = Fx::new(env);
    let (holder, lh) = fx.running(json!("holder")).await;
    fx.store
        .lock_acquire(&lh, &[], acquire(0, "k"), "k")
        .await
        .must("holder locks");
    let far = fx.now().await + 3_600_000;
    let mut parked = Vec::new();
    for kind in ["timer", "promise", "lock", "retry"] {
        let (id, lease) = fx.running(json!(kind)).await;
        match kind {
            "timer" => {
                let o = fx
                    .store
                    .park_timer(&lease, &[], timer(0, "t"), far)
                    .await
                    .must("timer");
                assert_eq!(o, TimerOutcome::Parked);
            }
            "promise" => {
                let o = fx
                    .store
                    .promise_await(&lease, &[], promise(0, EntryKind::PromiseAwait, "p"), None)
                    .await
                    .must("promise");
                assert_eq!(o, AwaitOutcome::Parked);
            }
            "lock" => {
                let o = fx
                    .store
                    .lock_acquire(&lease, &[], acquire(0, "k"), "k")
                    .await
                    .must("lock");
                assert_eq!(o, LockOutcome::Parked);
            }
            _ => {
                let o = fx
                    .store
                    .record_step_retry(
                        &lease,
                        &[],
                        step(0, "s", EntryState::RetryWait, None),
                        StepFailure {
                            code: "flaky".to_owned(),
                            message: String::new(),
                            attempts: 1,
                        },
                        far,
                        true,
                    )
                    .await
                    .must("retry");
                assert_eq!(o, RetryOutcome::Parked);
            }
        }
        parked.push(id);
    }
    for id in &parked {
        assert_eq!(fx.status(*id).await, RunStatus::Waiting);
        assert_eq!(
            fx.store.cancel_run(id, "user").await.must("cancel"),
            CancelOutcome::Finalized
        );
        assert_eq!(fx.status(*id).await, RunStatus::Cancelled);
    }
    // The cancelled lock waiter is gone: the release frees the key.
    fx.store
        .lock_release(&lh, &[], release(1, "k"), "k")
        .await
        .must("release");
    assert_eq!(
        fx.store
            .lock_acquire(&lh, &[], acquire(2, "k"), "k")
            .await
            .must("re-acquire"),
        LockOutcome::Granted
    );
    assert_eq!(fx.status(holder).await, RunStatus::Running);
    fx.advance(3_600_000).await;
    let back: Vec<RunId> = fx
        .claim_max(1, 10)
        .await
        .iter()
        .map(|c| c.lease.run_id)
        .collect();
    assert!(
        parked.iter().all(|id| !back.contains(id)),
        "nothing cancelled comes back"
    );
}

/// Cancel committed before the at-most-once marker: only the locals commit, no marker exists.
pub async fn cancel_then_amo_start_not_started(env: &dyn ContractEnv) {
    let fx = Fx::new(env);
    let (id, lease) = cancel_requested(&fx).await;
    let out = fx
        .store
        .record_step_started(&lease, &locals(), amo(1, "pay", EntryState::Started, None))
        .await
        .must("start");
    assert_eq!(out, StartOutcome::Cancelled);
    assert!(!fx.has_entry(id, 1).await, "no marker");
    assert_fenced_then_finish(&fx, id, &lease).await;
}

/// `complete` after a cancel request still commits: the first terminal transition wins.
pub async fn complete_after_cancel_request_completes(env: &dyn ContractEnv) {
    let fx = Fx::new(env);
    let (id, lease) = cancel_requested(&fx).await;
    fx.store
        .complete(&lease, &[], json!("finished anyway"))
        .await
        .must("complete");
    let r = fx.run(id).await;
    assert_eq!(r.status, RunStatus::Completed);
    assert_eq!(r.output, Some(json!("finished anyway")));
    assert_eq!(
        fx.store.cancel_run(&id, "again").await.must("cancel"),
        CancelOutcome::AlreadyTerminal(RunStatus::Completed)
    );
}
