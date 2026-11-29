//! Contract cases: keyed locks (G8, spec 01 §5.5, §7.3, §10.7).

use serde_json::json;

use super::ContractEnv;
use super::fixture::{Fx, Must, acquire, assert_err, promise, release};
use crate::error::ZaaminError;
use crate::ids::{LeaseToken, RunId};
use crate::state::{EntryKind, EntryState, RunStatus, WaitKind};
use crate::store::LockOutcome;
use crate::workflow::RunFailure;

/// `run` acquires `key` at `seq` and expects `want`.
async fn lock(fx: &Fx<'_>, lease: &LeaseToken, seq: u32, key: &str, want: LockOutcome) {
    let got = fx
        .store
        .lock_acquire(lease, &[], acquire(seq, key), key)
        .await
        .must("lock_acquire");
    assert_eq!(got, want, "lock {key} at seq {seq}");
}

/// A running holder of `k` and a parked waiter.
async fn holder_and_waiter(fx: &Fx<'_>) -> (RunId, LeaseToken, RunId) {
    let (a, la) = fx.running(json!("a")).await;
    lock(fx, &la, 0, "k", LockOutcome::Granted).await;
    let (b, lb) = fx.running(json!("b")).await;
    lock(fx, &lb, 0, "k", LockOutcome::Parked).await;
    (a, la, b)
}

/// The waiter `b` was handed `k`: queued, and its replayed acquire is granted.
async fn assert_handed_to(fx: &Fx<'_>, b: RunId) -> LeaseToken {
    let r = fx.run(b).await;
    assert_eq!((r.status, r.wait_kind), (RunStatus::Queued, None));
    let lb = fx.claim_only(b, 2).await.lease;
    lock(fx, &lb, 0, "k", LockOutcome::Granted).await;
    assert_eq!(fx.entry(b, 0).await.state, EntryState::Completed);
    lb
}

/// A free key is granted in the acquire transaction.
pub async fn lock_free_granted(env: &dyn ContractEnv) {
    let fx = Fx::new(env);
    let (id, lease) = fx.running(json!(1)).await;
    lock(&fx, &lease, 0, "k", LockOutcome::Granted).await;
    assert_eq!(fx.entry(id, 0).await.state, EntryState::Completed);
    assert_eq!(fx.status(id).await, RunStatus::Running);
    // A second key that sorts after the first is granted too.
    lock(&fx, &lease, 1, "l", LockOutcome::Granted).await;
}

/// A key held by another run parks the acquirer `waiting/lock` with no due time.
pub async fn lock_contended_parks(env: &dyn ContractEnv) {
    let fx = Fx::new(env);
    let (_, _, b) = holder_and_waiter(&fx).await;
    let r = fx.run(b).await;
    assert_eq!(
        (
            r.status,
            r.wait_kind,
            r.wait_ref.as_deref(),
            r.next_wake_at_ms
        ),
        (RunStatus::Waiting, Some(WaitKind::Lock), Some("k"), None)
    );
    assert_eq!(r.lease_worker_id, None);
    assert_eq!(fx.entry(b, 0).await.state, EntryState::Waiting);
    fx.advance(3_600_000).await;
    let due = fx.claim_max(1, 5).await;
    assert!(
        due.iter().all(|c| c.lease.run_id != b),
        "a lock waiter is never due by time"
    );
}

/// Three waiters are granted in FIFO order of their enqueue.
pub async fn lock_fifo_three_waiters(env: &dyn ContractEnv) {
    let fx = Fx::new(env);
    let (_, la) = fx.running(json!("holder")).await;
    lock(&fx, &la, 0, "k", LockOutcome::Granted).await;
    let mut waiters = Vec::new();
    for i in 0..3 {
        let (w, lw) = fx.running(json!(i)).await;
        lock(&fx, &lw, 0, "k", LockOutcome::Parked).await;
        waiters.push(w);
    }
    let mut lease = la;
    for (i, w) in waiters.iter().enumerate() {
        fx.store
            .lock_release(&lease, &[], release(1, "k"), "k")
            .await
            .must("release");
        assert_eq!(fx.status(*w).await, RunStatus::Queued, "waiter {i} is next");
        for later in &waiters[i + 1..] {
            assert_eq!(fx.status(*later).await, RunStatus::Waiting);
        }
        lease = fx.claim_only(*w, 1).await.lease;
        lock(&fx, &lease, 0, "k", LockOutcome::Granted).await;
    }
    fx.store
        .lock_release(&lease, &[], release(1, "k"), "k")
        .await
        .must("last release");
}

/// A release hands the key to the oldest waiter and requeues it; the old holder must then wait.
pub async fn release_hands_off_and_wakes(env: &dyn ContractEnv) {
    let fx = Fx::new(env);
    let (a, la, b) = holder_and_waiter(&fx).await;
    let now = fx.now().await;
    fx.store
        .lock_release(&la, &[], release(1, "k"), "k")
        .await
        .must("release");
    assert_eq!(fx.entry(a, 1).await.state, EntryState::Completed);
    assert_eq!(fx.run(b).await.next_wake_at_ms, Some(now));
    assert_handed_to(&fx, b).await;
    lock(&fx, &la, 2, "k", LockOutcome::Parked).await;
}

async fn release_on_terminal(env: &dyn ContractEnv, how: &str) {
    let fx = Fx::new(env);
    let (a, la, b) = holder_and_waiter(&fx).await;
    match how {
        "complete" => fx.store.complete(&la, &[], json!(1)).await.must("complete"),
        "fail" => fx
            .store
            .fail(
                &la,
                &[],
                RunFailure {
                    code: "boom".to_owned(),
                    message: String::new(),
                },
            )
            .await
            .must("fail"),
        _ => {
            fx.store.cancel_run(&a, "stop").await.must("cancel");
            fx.store
                .finish_cancelled(&la, &[])
                .await
                .must("finish cancelled");
        }
    }
    assert!(fx.status(a).await.is_terminal());
    assert_handed_to(&fx, b).await;
}

/// Completing the holder releases its locks with hand-off.
pub async fn release_on_complete(env: &dyn ContractEnv) {
    release_on_terminal(env, "complete").await;
}

/// Failing the holder releases its locks with hand-off.
pub async fn release_on_fail(env: &dyn ContractEnv) {
    release_on_terminal(env, "fail").await;
}

/// Cancelling the holder releases its locks with hand-off.
pub async fn release_on_cancel(env: &dyn ContractEnv) {
    release_on_terminal(env, "cancel").await;
}

/// A cancelled waiter is removed from the queue; the next waiter gets the key.
pub async fn waiter_cancel_removed(env: &dyn ContractEnv) {
    let fx = Fx::new(env);
    let (_, la, b) = holder_and_waiter(&fx).await;
    let (c, lc) = fx.running(json!("c")).await;
    lock(&fx, &lc, 0, "k", LockOutcome::Parked).await;
    assert_eq!(
        fx.store.cancel_run(&b, "stop").await.must("cancel b"),
        crate::store::CancelOutcome::Finalized
    );
    fx.store
        .lock_release(&la, &[], release(1, "k"), "k")
        .await
        .must("release");
    assert_eq!(fx.status(b).await, RunStatus::Cancelled);
    assert_eq!(fx.status(c).await, RunStatus::Queued);
}

/// Acquiring a key the run already holds → `LockReentry`. Nothing is written.
pub async fn reentry_rejected(env: &dyn ContractEnv) {
    let fx = Fx::new(env);
    let (a, la) = fx.running(json!("a")).await;
    lock(&fx, &la, 0, "k", LockOutcome::Granted).await;
    assert_err(
        fx.store.lock_acquire(&la, &[], acquire(1, "k"), "k").await,
        &ZaaminError::LockReentry,
        "re-entry",
    );
    assert!(!fx.has_entry(a, 1).await);
    assert_eq!(fx.status(a).await, RunStatus::Running);
}

/// A run that holds `k` and contends for `z` (which sorts after `k`) parks as a waiter and keeps `k`; the release
/// of `z` hands it over (spec 01 §5.5: waiting while holding lower keys is allowed, the order rule excludes
/// deadlocks).
pub async fn lock_wait_while_holding_lower_key(env: &dyn ContractEnv) {
    let fx = Fx::new(env);
    let (a, la) = fx.running(json!("a")).await;
    lock(&fx, &la, 0, "k", LockOutcome::Granted).await;
    let (_, lb) = fx.running(json!("b")).await;
    lock(&fx, &lb, 0, "z", LockOutcome::Granted).await;
    lock(&fx, &la, 1, "z", LockOutcome::Parked).await;
    let r = fx.run(a).await;
    assert_eq!(
        (r.status, r.wait_kind, r.wait_ref.as_deref()),
        (RunStatus::Waiting, Some(WaitKind::Lock), Some("z"))
    );
    // `k` stays held by the parked run: a third run contending for it parks too.
    let (c, lc) = fx.running(json!("c")).await;
    lock(&fx, &lc, 0, "k", LockOutcome::Parked).await;
    fx.store
        .lock_release(&lb, &[], release(1, "z"), "z")
        .await
        .must("release z");
    assert_eq!(fx.status(a).await, RunStatus::Queued);
    let la = fx.claim_only(a, 2).await.lease;
    lock(&fx, &la, 0, "k", LockOutcome::Granted).await;
    lock(&fx, &la, 1, "z", LockOutcome::Granted).await;
    fx.store
        .complete(&la, &[], json!("done"))
        .await
        .must("complete a");
    assert_eq!(fx.status(c).await, RunStatus::Queued);
}

/// Releasing a key the run does not hold → `LockNotHeld`, nothing written.
pub async fn release_not_held_rejected(env: &dyn ContractEnv) {
    let fx = Fx::new(env);
    let (a, la) = fx.running(json!("a")).await;
    assert_err(
        fx.store.lock_release(&la, &[], release(0, "k"), "k").await,
        &ZaaminError::LockNotHeld,
        "free key",
    );
    let (_, lb) = fx.running(json!("b")).await;
    lock(&fx, &lb, 0, "k", LockOutcome::Granted).await;
    assert_err(
        fx.store.lock_release(&la, &[], release(0, "k"), "k").await,
        &ZaaminError::LockNotHeld,
        "key held by another run",
    );
    assert!(!fx.has_entry(a, 0).await);
}

/// Awaiting a promise while holding a lock → `LockHeldAcrossSuspend`, no entry and no promise row.
pub async fn await_with_lock_rejected(env: &dyn ContractEnv) {
    let fx = Fx::new(env);
    let (a, la) = fx.running(json!("a")).await;
    lock(&fx, &la, 0, "k", LockOutcome::Granted).await;
    assert_err(
        fx.store
            .promise_await(&la, &[], promise(1, EntryKind::PromiseAwait, "p"), None)
            .await,
        &ZaaminError::LockHeldAcrossSuspend,
        "await with lock",
    );
    assert!(!fx.has_entry(a, 1).await);
    assert_eq!(fx.store.get_promise(&a, "p").await.must("get"), None);
}

/// Locks belong to runs: a reclaimed run still holds its key and releases it under the new lease.
pub async fn lock_survives_reclaim(env: &dyn ContractEnv) {
    let fx = Fx::new(env);
    let (a, la) = fx.running(json!("a")).await;
    lock(&fx, &la, 0, "k", LockOutcome::Granted).await;
    let la2 = fx.reclaim(a, 2).await;
    let (b, lb) = fx.running(json!("b")).await;
    lock(&fx, &lb, 0, "k", LockOutcome::Parked).await;
    fx.store
        .lock_release(&la2, &[], release(1, "k"), "k")
        .await
        .must("release under the new lease");
    assert_handed_to(&fx, b).await;
}
