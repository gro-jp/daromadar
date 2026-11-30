//! Contract cases: fencing of every `LeaseToken` method (G6, spec 01 §8).
//!
//! Each fenced method gets two cases: a zombie whose epoch is stale after a reclaim, and a holder whose lease has
//! expired by the store clock. Both must get `LeaseLost` and leave the store unchanged. Those runs hold a lock, under
//! which a timer or promise park is refused anyway, so parking has cases without one; and a control case shows that
//! every call succeeds under a valid lease.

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
use crate::state::{EntryKind, EntryState, RunStatus};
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

/// The calls that park a run which holds no lock, with arguments that do park it under a valid lease.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Park {
    Timer,
    Promise,
    Retry,
}

const PARKS: [Park; 3] = [Park::Timer, Park::Promise, Park::Retry];

async fn park(store: &dyn JournalStore, p: Park, lease: &LeaseToken) -> Result<(), ZaaminError> {
    match p {
        Park::Timer => call(store, Fenced::ParkTimer, lease).await,
        Park::Promise => call(store, Fenced::PromiseAwait, lease).await,
        Park::Retry => {
            let entry = NewEntry {
                attempt: 1,
                ..step(10, "s", EntryState::RetryWait, None)
            };
            let failure = StepFailure {
                code: "boom".to_owned(),
                message: "m".to_owned(),
                attempts: 1,
            };
            store
                .record_step_retry(lease, &locals(), entry, failure, i64::MAX, true)
                .await
                .map(drop)
        }
    }
}

/// The calls of [`PARKS`] with a stale lease of a run without locks are `LeaseLost` and change nothing; the owner's
/// same call then parks the run.
async fn parks_without_locks(env: &dyn ContractEnv, stale: LeaseLostReason) {
    let fx = Fx::new(env);
    let lost = ZaaminError::LeaseLost { reason: stale };
    for p in PARKS {
        let (id, old) = fx.running(json!(format!("{p:?}"))).await;
        let zombie = stale == LeaseLostReason::EpochMismatch;
        let current = if zombie {
            Some(fx.reclaim(id, 2).await)
        } else {
            fx.advance(LEASE_MS).await;
            None
        };
        let before = fx.snapshot().await;
        let r = park(fx.store.as_ref(), p, &old).await;
        assert_err(r, &lost, &format!("{p:?}"));
        assert_eq!(fx.snapshot().await, before, "{p:?} changed the store");
        let current = match current {
            Some(l) => l,
            None => fx.claim_only(id, 2).await.lease,
        };
        park(fx.store.as_ref(), p, &current)
            .await
            .must("the owner parks");
        assert_eq!(fx.status(id).await, RunStatus::Waiting, "{p:?}");
    }
}

/// A zombie of a run that holds no lock cannot park it.
pub async fn zombie_park_rejected_without_locks(env: &dyn ContractEnv) {
    parks_without_locks(env, LeaseLostReason::EpochMismatch).await;
}

/// A worker whose lease has expired cannot park a run that holds no lock.
pub async fn expired_lease_park_rejected_without_locks(env: &dyn ContractEnv) {
    parks_without_locks(env, LeaseLostReason::Expired).await;
}

/// The control of the zombie and expiry cases: with a valid lease every one of those calls succeeds, so nothing but
/// the fence refuses them there. Timer and promise parks need a run without locks.
pub async fn fenced_calls_succeed_under_a_valid_lease(env: &dyn ContractEnv) {
    use Fenced::*;
    let fx = Fx::new(env);
    let parks = [ParkTimer, PromiseAwait];
    for op in [
        Renew,
        LoadJournal,
        CommitEntries,
        RecordStepStarted,
        RecordStepResult,
        RecordStepRetry,
        MarkIndeterminate,
        PromiseCreate,
        PromisePeek,
        LockAcquire,
        LockRelease,
        EnqueueChild,
        Complete,
        Fail,
        FinishCancelled,
        Block,
        ParkTimer,
        PromiseAwait,
        ReleaseLease,
    ] {
        let (id, lease) = prepared(&fx).await;
        if parks.contains(&op) {
            fx.store
                .lock_release(&lease, &[], release(2, "k"), "k")
                .await
                .must("release k");
        }
        call(fx.store.as_ref(), op, &lease)
            .await
            .must(&format!("{op:?} under a valid lease"));
        let reads = [Renew, LoadJournal, ReleaseLease, Block];
        assert_eq!(
            fx.has_entry(id, 9).await,
            !reads.contains(&op),
            "{op:?}: the buffered locals"
        );
        // The run ends, so that the next one finds its locks free and is the only due run.
        if op == Block {
            fx.store
                .cancel_run(&id, "next")
                .await
                .must("cancel blocked");
        } else if op == ReleaseLease {
            let l = fx.claim_only(id, 1).await.lease;
            fx.store.finish_cancelled(&l, &[]).await.must("finish");
        } else if fx.status(id).await == RunStatus::Running {
            fx.store.finish_cancelled(&lease, &[]).await.must("finish");
        }
    }
}

/// One call with invalid arguments: what it is, the store's answer and the error a valid lease gets.
type BadCall = (&'static str, Result<(), ZaaminError>, ZaaminError);

/// Calls every fenced method that checks its arguments with arguments it refuses (wrong entry kind or state, bad
/// name or key, U+0000, an oversized output), each with the buffered locals.
async fn bad_calls(store: &dyn JournalStore, lease: &LeaseToken) -> Vec<BadCall> {
    let l = locals();
    let iet = || ZaaminError::InvalidEntryTransition;
    let nul = |what| ZaaminError::NulCharacter { what };
    let name = |what| ZaaminError::InvalidName { what };
    let wrong_kind = |kind: EntryKind, state: EntryState| NewEntry {
        kind,
        state,
        ..step(10, "s", state, None)
    };
    let mut out: Vec<BadCall> = Vec::new();
    out.push((
        "record_step_started wrong kind",
        store
            .record_step_started(lease, &l, step(10, "s", EntryState::Started, None))
            .await
            .map(drop),
        iet(),
    ));
    out.push((
        "record_step_result wrong kind",
        store
            .record_step_result(
                lease,
                &l,
                wrong_kind(EntryKind::Timer, EntryState::Completed),
                None,
            )
            .await,
        iet(),
    ));
    out.push((
        "record_step_result failed without failure",
        store
            .record_step_result(lease, &l, step(10, "s", EntryState::Failed, None), None)
            .await,
        iet(),
    ));
    out.push((
        "record_step_result NUL output",
        store
            .record_step_result(
                lease,
                &l,
                step(10, "s", EntryState::Completed, Some(json!("a\u{0}b"))),
                None,
            )
            .await,
        nul("step_output"),
    ));
    out.push((
        "record_step_retry wrong kind",
        store
            .record_step_retry(
                lease,
                &l,
                NewEntry {
                    attempt: 1,
                    ..amo(10, "a", EntryState::RetryWait, None)
                },
                StepFailure {
                    code: "boom".to_owned(),
                    message: String::new(),
                    attempts: 1,
                },
                i64::MAX,
                false,
            )
            .await
            .map(drop),
        iet(),
    ));
    out.push((
        "park_timer wrong kind",
        store
            .park_timer(
                lease,
                &l,
                wrong_kind(EntryKind::Step, EntryState::Waiting),
                i64::MAX,
            )
            .await
            .map(drop),
        iet(),
    ));
    out.push((
        "park_timer empty name",
        store
            .park_timer(lease, &l, timer(10, ""), i64::MAX)
            .await
            .map(drop),
        name("timer_name"),
    ));
    out.push((
        "promise_create wrong kind",
        store
            .promise_create(lease, &l, promise(10, EntryKind::PromiseAwait, "p"), None)
            .await
            .map(drop),
        iet(),
    ));
    out.push((
        "promise_await empty name",
        store
            .promise_await(lease, &l, promise(10, EntryKind::PromiseAwait, ""), None)
            .await
            .map(drop),
        name("promise_name"),
    ));
    out.push((
        "promise_peek wrong kind",
        store
            .promise_peek(lease, &l, promise(10, EntryKind::PromiseCreate, "p"))
            .await
            .map(drop),
        iet(),
    ));
    out.push((
        "lock_acquire empty key",
        store
            .lock_acquire(lease, &l, acquire(10, ""), "")
            .await
            .map(drop),
        name("lock_key"),
    ));
    out.push((
        "lock_acquire NUL in the key",
        store
            .lock_acquire(lease, &l, acquire(10, "k"), "k\u{0}")
            .await
            .map(drop),
        name("lock_key"),
    ));
    out.push((
        "lock_release NUL in the key",
        store
            .lock_release(lease, &l, release(10, "k"), "k\u{0}")
            .await,
        name("lock_key"),
    ));
    out.push((
        "renew too long",
        store.renew(lease, u64::MAX).await.map(drop),
        ZaaminError::InvalidConfig { field: "lease_ms" },
    ));
    out.push((
        "commit_entries with an entry that is not a first write",
        store
            .commit_entries(lease, &[amo(10, "a", EntryState::Completed, None)])
            .await,
        ZaaminError::JournalConflict { seq: 10 },
    ));
    out.push((
        "lock_acquire wrong kind",
        store
            .lock_acquire(lease, &l, release(10, "m"), "m")
            .await
            .map(drop),
        iet(),
    ));
    out.push((
        "lock_release empty key",
        store.lock_release(lease, &l, release(10, ""), "").await,
        name("lock_key"),
    ));
    let child = |input| EnqueueRequest {
        idempotency_key: Some(child_idempotency_key(&lease.run_id, "c")),
        parent: Some(ParentLink {
            parent_run_id: lease.run_id,
            promise_name: "child:c".to_owned(),
            cancel_with_parent: true,
        }),
        ..req(input)
    };
    let child_id = RunId(uuid::Uuid::from_u128(
        0xC1D0_0000_0000_4000_8000_0000_0000_0002,
    ));
    out.push((
        "enqueue_child NUL input",
        store
            .enqueue_child(
                lease,
                &l,
                child_entry(10, "c", child_id),
                child(json!("\u{0}")),
            )
            .await
            .map(drop),
        nul("input"),
    ));
    out.push((
        "enqueue_child wrong kind",
        store
            .enqueue_child(
                lease,
                &l,
                step(10, "c", EntryState::Completed, None),
                child(json!({"child": "c"})),
            )
            .await
            .map(drop),
        iet(),
    ));
    out.push((
        "complete NUL output",
        store.complete(lease, &l, json!({"k": "\u{0}"})).await,
        nul("output"),
    ));
    let max = crate::limits::DEFAULT_PAYLOAD_MAX_BYTES;
    let big = json!("z".repeat(usize::try_from(max).unwrap_or(usize::MAX)));
    out.push((
        "complete oversized output",
        store.complete(lease, &l, big).await,
        ZaaminError::PayloadTooLarge {
            what: "output",
            size: u64::from(max) + 2,
            max: u64::from(max),
        },
    ));
    out
}

/// A stale lease gets `LeaseLost` even when the other arguments are invalid: every `LeaseToken` method fences
/// before it checks its arguments (agy M1 review Part 1 #3), so a zombie never sees a refusal it would act on
/// (the worker fails a run whose `complete` is refused) and both stores answer alike.
pub async fn stale_lease_fenced_before_argument_checks(env: &dyn ContractEnv) {
    let fx = Fx::new(env);
    let (id, old) = prepared(&fx).await;
    let current = fx.reclaim(id, 2).await;
    let before = fx.snapshot().await;
    let lost = ZaaminError::LeaseLost {
        reason: LeaseLostReason::EpochMismatch,
    };
    for (what, r, _) in bad_calls(fx.store.as_ref(), &old).await {
        assert_err(r, &lost, &format!("zombie {what}"));
    }
    assert_eq!(
        fx.snapshot().await,
        before,
        "zombie calls changed the store"
    );
    fx.advance(LEASE_MS).await;
    let expired = ZaaminError::LeaseLost {
        reason: LeaseLostReason::Expired,
    };
    for (what, r, _) in bad_calls(fx.store.as_ref(), &current).await {
        assert_err(r, &expired, &format!("expired {what}"));
    }
    assert_eq!(
        fx.snapshot().await,
        before,
        "expired calls changed the store"
    );
}

/// With a valid lease the same invalid arguments get the same error from every store (an entry whose kind or
/// state the method cannot write is `InvalidEntryTransition`), and nothing is written, not even the locals.
pub async fn invalid_arguments_rejected_identically(env: &dyn ContractEnv) {
    let fx = Fx::new(env);
    let (_, lease) = prepared(&fx).await;
    let before = fx.snapshot().await;
    for (what, r, want) in bad_calls(fx.store.as_ref(), &lease).await {
        assert_err(r, &want, what);
    }
    assert_eq!(
        fx.snapshot().await,
        before,
        "a refused call changed the store"
    );
    probe_locks(&fx, &lease).await;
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

/// Retention deletes a finished run and its caller-chosen id is enqueued again: a token of the deleted run
/// never fences the new run, although run id, worker and epoch are equal (the row incarnation differs; codex M1
/// review Part 1 #2).
pub async fn lease_token_not_reused_after_retention(env: &dyn ContractEnv) {
    let fx = Fx::new(env);
    let id = super::fixture::caller_id(0x2E);
    let with_id = || EnqueueRequest {
        run_id: Some(id),
        ..req(json!("same"))
    };
    fx.start_req(with_id()).await;
    // Worker 1 stalls with epoch 1; worker 2 reclaims and finishes the run; retention deletes it.
    let zombie = fx.claim_only(id, 1).await.lease;
    let finisher = fx.reclaim(id, 2).await;
    fx.store
        .complete(&finisher, &[], json!("done"))
        .await
        .must("complete");
    fx.advance(1).await;
    let cutoff = fx.now().await;
    assert_eq!(
        fx.store
            .delete_terminal_before(cutoff, 10)
            .await
            .must("retention"),
        1
    );
    assert!(fx.store.get_run(&id).await.must("get_run").is_none());
    // The id is enqueued again and worker 1 claims the new run at epoch 1.
    fx.start_req(with_id()).await;
    let fresh = fx.claim_only(id, 1).await.lease;
    assert_eq!(
        (fresh.run_id, &fresh.worker_id, fresh.epoch),
        (zombie.run_id, &zombie.worker_id, zombie.epoch)
    );
    assert_ne!(fresh, zombie, "the incarnation tells the runs apart");
    assert_eq!(fx.run(id).await.incarnation, fresh.incarnation);
    let before = fx.snapshot().await;
    let lost = ZaaminError::LeaseLost {
        reason: LeaseLostReason::EpochMismatch,
    };
    assert_err(
        fx.store.renew(&zombie, LEASE_MS).await,
        &lost,
        "renew with the old token",
    );
    assert_err(
        fx.store.commit_entries(&zombie, &locals()).await,
        &lost,
        "write with the old token",
    );
    assert_err(
        fx.store.complete(&zombie, &[], json!("stale")).await,
        &lost,
        "complete with the old token",
    );
    assert_eq!(fx.snapshot().await, before, "store unchanged");
    fx.store
        .renew(&fresh, LEASE_MS)
        .await
        .must("the new token is valid");
}
