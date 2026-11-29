//! Contract cases: fencing of every `LeaseToken` method (G6, spec 01 §8).
//!
//! Each fenced method gets two cases: a zombie whose epoch is stale after a reclaim, and a holder whose lease has
//! expired by the store clock. Both must get `LeaseLost` and leave the store unchanged.

use serde_json::json;

use super::ContractEnv;
use super::fixture::{
    Fx, LEASE_MS, Must, acquire, amo, assert_err, child_entry, local, promise, release, req, step,
    timer,
};
use crate::error::{LeaseLostReason, ZaaminError};
use crate::handles::child_idempotency_key;
use crate::ids::{LeaseToken, RunId};
use crate::interrupt::{BlockReason, DeterminismViolation};
use crate::state::{EntryKind, EntryState};
use crate::step::StepFailure;
use crate::store::{EnqueueRequest, JournalStore, NewEntry, ParentLink};
use crate::workflow::RunFailure;

/// Every method of `JournalStore` that takes a `LeaseToken`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Fenced {
    Renew,
    LoadJournal,
    ReleaseLease,
    CommitEntries,
    RecordStepStarted,
    RecordStepResult,
    RecordStepRetry,
    MarkIndeterminate,
    ParkTimer,
    PromiseCreate,
    PromiseAwait,
    PromisePeek,
    LockAcquire,
    LockRelease,
    EnqueueChild,
    Complete,
    Fail,
    FinishCancelled,
    Block,
}

/// The buffered local every call passes (it must not be committed either).
fn locals() -> Vec<NewEntry> {
    vec![local(9, EntryKind::Now, json!(1))]
}

/// Calls `op` with `lease` and arguments that would succeed under a valid lease. The run already has a
/// `started` at-most-once marker at seq 0 and holds lock `k` (acquired at seq 1).
pub(crate) async fn call(
    store: &dyn JournalStore,
    op: Fenced,
    lease: &LeaseToken,
) -> Result<(), ZaaminError> {
    let l = locals();
    let failure = || StepFailure {
        code: "boom".to_owned(),
        message: "m".to_owned(),
        attempts: 1,
    };
    match op {
        Fenced::Renew => store.renew(lease, LEASE_MS).await.map(drop),
        Fenced::LoadJournal => store.load_journal(lease).await.map(drop),
        Fenced::ReleaseLease => store.release_lease(lease).await,
        Fenced::CommitEntries => store.commit_entries(lease, &l).await,
        Fenced::RecordStepStarted => store
            .record_step_started(lease, &l, amo(10, "a2", EntryState::Started, None))
            .await
            .map(drop),
        Fenced::RecordStepResult => {
            store
                .record_step_result(
                    lease,
                    &l,
                    step(10, "s", EntryState::Completed, Some(json!(1))),
                    None,
                )
                .await
        }
        Fenced::RecordStepRetry => store
            .record_step_retry(
                lease,
                &l,
                NewEntry {
                    attempt: 1,
                    ..step(10, "s", EntryState::RetryWait, None)
                },
                failure(),
                i64::MAX,
                false,
            )
            .await
            .map(drop),
        Fenced::MarkIndeterminate => store.mark_indeterminate(lease, &l, 0).await,
        Fenced::ParkTimer => store
            .park_timer(lease, &l, timer(10, "t"), i64::MAX)
            .await
            .map(drop),
        Fenced::PromiseCreate => store
            .promise_create(lease, &l, promise(10, EntryKind::PromiseCreate, "p"), None)
            .await
            .map(drop),
        Fenced::PromiseAwait => store
            .promise_await(lease, &l, promise(10, EntryKind::PromiseAwait, "p"), None)
            .await
            .map(drop),
        Fenced::PromisePeek => store
            .promise_peek(lease, &l, promise(10, EntryKind::PromisePeek, "p"))
            .await
            .map(drop),
        Fenced::LockAcquire => store
            .lock_acquire(lease, &l, acquire(10, "m"), "m")
            .await
            .map(drop),
        Fenced::LockRelease => store.lock_release(lease, &l, release(10, "k"), "k").await,
        Fenced::EnqueueChild => {
            let child = RunId(uuid::Uuid::from_u128(
                0xC1D0_0000_0000_4000_8000_0000_0000_0001,
            ));
            let r = EnqueueRequest {
                run_id: Some(child),
                idempotency_key: Some(child_idempotency_key(&lease.run_id, "c")),
                parent: Some(ParentLink {
                    parent_run_id: lease.run_id,
                    promise_name: "child:c".to_owned(),
                    cancel_with_parent: true,
                }),
                ..req(json!({"child": "c"}))
            };
            store
                .enqueue_child(lease, &l, child_entry(10, "c", child), r)
                .await
                .map(drop)
        }
        Fenced::Complete => store.complete(lease, &l, json!("done")).await,
        Fenced::Fail => {
            store
                .fail(
                    lease,
                    &l,
                    RunFailure {
                        code: "x".to_owned(),
                        message: "m".to_owned(),
                    },
                )
                .await
        }
        Fenced::FinishCancelled => store.finish_cancelled(lease, &l).await,
        Fenced::Block => {
            let v = BlockReason::DeterminismViolation(Box::new(DeterminismViolation {
                run_id: lease.run_id,
                seq: 3,
                recorded: None,
                requested: None,
            }));
            store.block(lease, &v).await
        }
    }
}

/// A running run with an at-most-once marker at seq 0 and lock `k` acquired at seq 1.
async fn prepared(fx: &Fx<'_>) -> (RunId, LeaseToken) {
    let (id, lease) = fx.running(json!("fenced")).await;
    fx.store
        .record_step_started(&lease, &[], amo(0, "a", EntryState::Started, None))
        .await
        .must("marker");
    fx.store
        .lock_acquire(&lease, &[], acquire(1, "k"), "k")
        .await
        .must("lock k");
    (id, lease)
}

/// After the rejected call: the current lease still holds `k` and nobody took `m`.
async fn probe_locks(fx: &Fx<'_>, current: &LeaseToken) {
    fx.store
        .lock_release(current, &[], release(20, "k"), "k")
        .await
        .must("k still held by the run");
    let out = fx
        .store
        .lock_acquire(current, &[], acquire(21, "m"), "m")
        .await
        .must("m still free");
    assert_eq!(out, crate::store::LockOutcome::Granted);
}

/// The zombie case: stale epoch after a reclaim → `LeaseLost(EpochMismatch)`, store unchanged.
pub(crate) async fn zombie(env: &dyn ContractEnv, op: Fenced) {
    let fx = Fx::new(env);
    let (id, old) = prepared(&fx).await;
    let current = fx.reclaim(id, 2).await;
    let before = fx.snapshot().await;
    assert_err(
        call(fx.store.as_ref(), op, &old).await,
        &ZaaminError::LeaseLost {
            reason: LeaseLostReason::EpochMismatch,
        },
        &format!("zombie {op:?}"),
    );
    assert_eq!(
        fx.snapshot().await,
        before,
        "zombie {op:?} changed the store"
    );
    probe_locks(&fx, &current).await;
}

/// The expired case: lease expired by the store clock → `LeaseLost(Expired)`, store unchanged.
pub(crate) async fn expired(env: &dyn ContractEnv, op: Fenced) {
    let fx = Fx::new(env);
    let (id, lease) = prepared(&fx).await;
    fx.advance(LEASE_MS).await;
    let before = fx.snapshot().await;
    assert_err(
        call(fx.store.as_ref(), op, &lease).await,
        &ZaaminError::LeaseLost {
            reason: LeaseLostReason::Expired,
        },
        &format!("expired {op:?}"),
    );
    assert_eq!(
        fx.snapshot().await,
        before,
        "expired {op:?} changed the store"
    );
    let current = fx.claim_only(id, 2).await.lease;
    probe_locks(&fx, &current).await;
}

macro_rules! fenced_cases {
    ($($op:ident => $zombie:ident, $expired:ident;)+) => {
        $(
            #[doc = concat!("Zombie `", stringify!($op), "` after a reclaim is rejected and changes nothing.")]
            pub async fn $zombie(env: &dyn ContractEnv) {
                zombie(env, Fenced::$op).await;
            }

            #[doc = concat!("`", stringify!($op), "` with an expired lease is rejected and changes nothing.")]
            pub async fn $expired(env: &dyn ContractEnv) {
                expired(env, Fenced::$op).await;
            }
        )+
    };
}

fenced_cases! {
    Renew => zombie_renew_rejected_after_reclaim, expired_lease_renew_rejected;
    LoadJournal => zombie_load_journal_rejected_after_reclaim, expired_lease_load_journal_rejected;
    ReleaseLease => zombie_release_lease_rejected_after_reclaim, expired_lease_release_lease_rejected;
    CommitEntries => zombie_commit_entries_rejected_after_reclaim, expired_lease_commit_entries_rejected;
    RecordStepStarted => zombie_record_step_started_rejected_after_reclaim,
        expired_lease_record_step_started_rejected;
    RecordStepResult => zombie_record_step_result_rejected_after_reclaim,
        expired_lease_record_step_result_rejected;
    RecordStepRetry => zombie_record_step_retry_rejected_after_reclaim,
        expired_lease_record_step_retry_rejected;
    MarkIndeterminate => zombie_mark_indeterminate_rejected_after_reclaim,
        expired_lease_mark_indeterminate_rejected;
    ParkTimer => zombie_park_timer_rejected_after_reclaim, expired_lease_park_timer_rejected;
    PromiseCreate => zombie_promise_create_rejected_after_reclaim, expired_lease_promise_create_rejected;
    PromiseAwait => zombie_promise_await_rejected_after_reclaim, expired_lease_promise_await_rejected;
    PromisePeek => zombie_promise_peek_rejected_after_reclaim, expired_lease_promise_peek_rejected;
    LockAcquire => zombie_lock_acquire_rejected_after_reclaim, expired_lease_lock_acquire_rejected;
    LockRelease => zombie_lock_release_rejected_after_reclaim, expired_lease_lock_release_rejected;
    EnqueueChild => zombie_enqueue_child_rejected_after_reclaim, expired_lease_enqueue_child_rejected;
    Complete => zombie_complete_rejected_after_reclaim, expired_lease_complete_rejected;
    Fail => zombie_fail_rejected_after_reclaim, expired_lease_fail_rejected;
    FinishCancelled => zombie_finish_cancelled_rejected_after_reclaim, expired_lease_finish_cancelled_rejected;
    Block => zombie_block_rejected_after_reclaim, expired_lease_block_rejected;
}

/// The same worker id with an older epoch is rejected; the current epoch is accepted.
pub async fn same_worker_id_old_epoch_rejected(env: &dyn ContractEnv) {
    let fx = Fx::new(env);
    let (id, old) = fx.running(json!(1)).await;
    let current = fx.reclaim(id, 1).await;
    assert_eq!(current.worker_id, old.worker_id);
    assert_eq!(current.epoch, old.epoch + 1);
    assert_err(
        fx.store.commit_entries(&old, &locals()).await,
        &ZaaminError::LeaseLost {
            reason: LeaseLostReason::EpochMismatch,
        },
        "old epoch, same worker",
    );
    assert!(!fx.has_entry(id, 9).await);
    let other_worker = LeaseToken {
        worker_id: super::fixture::worker(7),
        ..current.clone()
    };
    assert_err(
        fx.store.renew(&other_worker, LEASE_MS).await,
        &ZaaminError::LeaseLost {
            reason: LeaseLostReason::EpochMismatch,
        },
        "right epoch, other worker",
    );
    fx.store
        .commit_entries(&current, &locals())
        .await
        .must("current epoch");
    assert!(fx.has_entry(id, 9).await);
    // A run that never existed.
    let ghost = LeaseToken {
        run_id: RunId(uuid::Uuid::from_u128(77)),
        ..current
    };
    assert_err(
        fx.store.renew(&ghost, LEASE_MS).await,
        &ZaaminError::LeaseLost {
            reason: LeaseLostReason::NotRunning,
        },
        "unknown run",
    );
}
