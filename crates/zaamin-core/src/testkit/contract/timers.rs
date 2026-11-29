//! Contract cases: durable timers (G7, spec 01 §5.3).

use serde_json::json;

use super::ContractEnv;
use super::fixture::{Fx, Must, acquire, assert_err, timer};
use crate::error::ZaaminError;
use crate::state::{EntryState, RunStatus, WaitKind};
use crate::store::TimerOutcome;

/// A timer not yet due parks the run `waiting/timer` until its wake time; the replay then fires it.
pub async fn timer_parks_until_wake_at(env: &dyn ContractEnv) {
    let fx = Fx::new(env);
    let (id, lease) = fx.running(json!(1)).await;
    let wake = fx.now().await + 5_000;
    assert_eq!(
        fx.store
            .park_timer(&lease, &[], timer(0, "nap"), wake)
            .await
            .must("park"),
        TimerOutcome::Parked
    );
    let r = fx.run(id).await;
    assert_eq!(
        (r.status, r.wait_kind, r.next_wake_at_ms, r.lease_worker_id),
        (RunStatus::Waiting, Some(WaitKind::Timer), Some(wake), None)
    );
    let e = fx.entry(id, 0).await;
    assert_eq!((e.state, e.wake_at_ms), (EntryState::Waiting, Some(wake)));
    fx.advance(4_999).await;
    assert!(fx.claim_max(1, 5).await.is_empty());
    fx.advance(1).await;
    let lease2 = fx.claim_only(id, 1).await.lease;
    assert_eq!(
        fx.store
            .park_timer(&lease2, &[], timer(0, "nap"), wake)
            .await
            .must("replay"),
        TimerOutcome::Elapsed
    );
    let e = fx.entry(id, 0).await;
    assert_eq!((e.state, e.wake_at_ms), (EntryState::Fired, Some(wake)));
    assert_eq!(fx.status(id).await, RunStatus::Running);
}

/// Due-ness is decided by the store clock: a wake time at or before store now fires without parking.
pub async fn timer_due_by_store_clock(env: &dyn ContractEnv) {
    let fx = Fx::new(env);
    let (id, lease) = fx.running(json!(1)).await;
    let now = fx.now().await;
    for (seq, wake) in [(0, now), (1, now - 10_000)] {
        assert_eq!(
            fx.store
                .park_timer(&lease, &[], timer(seq, "t"), wake)
                .await
                .must("due timer"),
            TimerOutcome::Elapsed
        );
        let e = fx.entry(id, seq).await;
        assert_eq!((e.state, e.wake_at_ms), (EntryState::Fired, Some(wake)));
    }
    assert_eq!(
        fx.store
            .park_timer(&lease, &[], timer(2, "t"), now + 1)
            .await
            .must("one ms ahead"),
        TimerOutcome::Parked
    );
}

/// The wake time is fixed on first entry: a replay passing another value still uses the journaled one.
pub async fn timer_wake_at_journaled_once(env: &dyn ContractEnv) {
    let fx = Fx::new(env);
    let (id, lease) = fx.running(json!(1)).await;
    let wake = fx.now().await + 5_000;
    fx.store
        .park_timer(&lease, &[], timer(0, "nap"), wake)
        .await
        .must("park");
    fx.advance(5_000).await;
    let lease2 = fx.claim_only(id, 1).await.lease;
    let recomputed = fx.now().await + 5_000;
    assert_eq!(
        fx.store
            .park_timer(&lease2, &[], timer(0, "nap"), recomputed)
            .await
            .must("replay with a recomputed wake time"),
        TimerOutcome::Elapsed
    );
    assert_eq!(fx.entry(id, 0).await.wake_at_ms, Some(wake));
}

/// Sleeping while holding a lock → `LockHeldAcrossSuspend`, nothing written.
pub async fn sleep_with_lock_rejected(env: &dyn ContractEnv) {
    let fx = Fx::new(env);
    let (id, lease) = fx.running(json!(1)).await;
    fx.store
        .lock_acquire(&lease, &[], acquire(0, "k"), "k")
        .await
        .must("lock");
    let wake = fx.now().await + 1_000;
    assert_err(
        fx.store
            .park_timer(&lease, &[], timer(1, "nap"), wake)
            .await,
        &ZaaminError::LockHeldAcrossSuspend,
        "sleep with lock",
    );
    assert_err(
        fx.store
            .park_timer(&lease, &[], timer(1, "nap"), wake - 1_000)
            .await,
        &ZaaminError::LockHeldAcrossSuspend,
        "due sleep with lock",
    );
    assert!(!fx.has_entry(id, 1).await);
    assert_eq!(fx.status(id).await, RunStatus::Running);
}
