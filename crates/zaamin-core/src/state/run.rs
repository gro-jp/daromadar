//! Run state machine (spec 01 §7.1) and the enqueue identity rules (spec 01 §8).

use super::{RunStatus, WaitKind};
use crate::error::ZaaminError;
use crate::ids::RunId;

/// The parts of a run row the state machine reads.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunState {
    /// Current status.
    pub status: RunStatus,
    /// Set iff `status == Waiting`.
    pub wait_kind: Option<WaitKind>,
    /// Promise name or lock key for `waiting/promise` and `waiting/lock`.
    pub wait_ref: Option<String>,
    /// `cancel_requested_at_ms IS NOT NULL`.
    pub cancel_requested: bool,
}

impl RunState {
    /// A state with no wait fields and no cancel request.
    #[must_use]
    pub fn new(status: RunStatus) -> Self {
        Self {
            status,
            wait_kind: None,
            wait_ref: None,
            cancel_requested: false,
        }
    }
}

/// An event of the §7.1 table. Due-ness and fencing are checked by the store before it applies an event.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RunEvent {
    /// `claim` of a due `queued`/`waiting` run or of a `running` run whose lease expired.
    Claim,
    /// Fenced `renew`.
    Renew,
    /// A parking transition: `park_timer` not due, `promise_await` pending, `lock_acquire` contended,
    /// `record_step_retry(park = true)`. Carries the wait kind and the `wait_ref` (promise name / lock key).
    Park {
        /// What the run parks on.
        kind: WaitKind,
        /// Promise name or lock key; `None` for timer and retry.
        wait_ref: Option<String>,
    },
    /// `record_step_started` (fenced; subject to the cancellation fence, spec 01 §5.6).
    StartAtMostOnce,
    /// A promise of this run was settled (resolve, reject, deadline sweep or timeout at resolve).
    PromiseSettled {
        /// Promise name.
        name: String,
    },
    /// A lock was handed to this run.
    LockGranted {
        /// Lock key.
        key: String,
    },
    /// `release_lease` (graceful shutdown).
    ReleaseLease,
    /// `complete`.
    Complete,
    /// `fail`, reclaim limit, input decode failure, panic or `Fatal`.
    Fail,
    /// `finish_cancelled`.
    FinishCancelled,
    /// `cancel_run`.
    Cancel,
    /// Version sweep of a due run whose key is not registered (`mark_version_missing`).
    VersionSweep,
    /// `requeue_version_missing` at worker start.
    RequeueVersionMissing,
    /// Operator `requeue` (`requeue_blocked`) of a `nondeterministic` or `version_missing` run.
    Requeue,
    /// Determinism violation (`block`); with a cancel request the run is finalized `cancelled` instead.
    Block,
}

impl RunEvent {
    /// Stable snake_case name, used in [`ZaaminError::InvalidTransition`].
    #[must_use]
    pub fn name(&self) -> &'static str {
        match self {
            Self::Claim => "claim",
            Self::Renew => "renew",
            Self::Park { .. } => "park",
            Self::StartAtMostOnce => "record_step_started",
            Self::PromiseSettled { .. } => "promise_settled",
            Self::LockGranted { .. } => "lock_granted",
            Self::ReleaseLease => "release_lease",
            Self::Complete => "complete",
            Self::Fail => "fail",
            Self::FinishCancelled => "finish_cancelled",
            Self::Cancel => "cancel_run",
            Self::VersionSweep => "version_sweep",
            Self::RequeueVersionMissing => "requeue_version_missing",
            Self::Requeue => "requeue",
            Self::Block => "block",
        }
    }
}

/// What happens to the lease columns.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LeaseEffect {
    /// New lease: `epoch += 1`, worker and expiry set, `claim_count += 1`.
    Grant,
    /// Expiry extended (renew).
    Extend,
    /// Unchanged.
    Keep,
    /// Worker and expiry cleared (the epoch is never reset).
    Clear,
}

/// What happens to `next_wake_at_ms`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NextWake {
    /// Store now.
    Now,
    /// The new lease expiry (running rows).
    LeaseExpiry,
    /// The due time the caller supplies: timer wake time, retry time, or promise deadline (may be none).
    Due,
    /// `NULL`.
    Clear,
    /// Unchanged.
    Keep,
}

/// Kind of result, beyond the target status.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TransitionOutcome {
    /// The row moves as described.
    Applied,
    /// Nothing changes (for example a promise settled while the run is not parked on it).
    NoChange,
    /// Cancellation fence (spec 01 §5.6): the park or start marker is skipped, the run stays `running` under the
    /// same lease, and the operation returns its `Cancelled` variant.
    CancelFenced,
    /// `cancel_run` on a `running` run: `cancel_requested_at_ms` is set (`CancelOutcome::Requested`).
    CancelRequested,
    /// `cancel_run` on a terminal run (`CancelOutcome::AlreadyTerminal`).
    AlreadyTerminal,
}

/// The decision for one event.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunTransition {
    /// Status after the event.
    pub to: RunStatus,
    /// Wait kind after the event (`Some` iff `to == Waiting`).
    pub wait_kind: Option<WaitKind>,
    /// `wait_ref` after the event.
    pub wait_ref: Option<String>,
    /// Lease columns.
    pub lease: LeaseEffect,
    /// `next_wake_at_ms`.
    pub next_wake: NextWake,
    /// `reclaim_count += 1` (claim of an expired `running` row).
    pub reclaim: bool,
    /// Run the finalize list of spec 01 §7.1 in the same transaction.
    pub finalize: bool,
    /// Emit a wake hint after commit.
    pub hint: bool,
    /// Kind of result.
    pub outcome: TransitionOutcome,
}

impl RunTransition {
    fn stay(state: &RunState, outcome: TransitionOutcome) -> Self {
        Self {
            to: state.status,
            wait_kind: state.wait_kind,
            wait_ref: state.wait_ref.clone(),
            lease: LeaseEffect::Keep,
            next_wake: NextWake::Keep,
            reclaim: false,
            finalize: false,
            hint: false,
            outcome,
        }
    }

    fn to(to: RunStatus, lease: LeaseEffect, next_wake: NextWake) -> Self {
        Self {
            to,
            wait_kind: None,
            wait_ref: None,
            lease,
            next_wake,
            reclaim: false,
            finalize: to.is_terminal(),
            hint: to == RunStatus::Queued,
            outcome: TransitionOutcome::Applied,
        }
    }
}

/// Applies one event of the §7.1 table to `state`.
///
/// Events that the table does not allow in the current status return [`ZaaminError::InvalidTransition`]; stores
/// treat that as a programming error (fenced methods report `LeaseLost{NotRunning}` before reaching it).
pub fn run_transition(state: &RunState, event: &RunEvent) -> Result<RunTransition, ZaaminError> {
    use RunStatus as S;
    let invalid = || ZaaminError::InvalidTransition {
        from: state.status,
        event: event.name(),
    };
    let t = match (state.status, event) {
        (S::Queued | S::Waiting, RunEvent::Claim) => {
            RunTransition::to(S::Running, LeaseEffect::Grant, NextWake::LeaseExpiry)
        }
        (S::Running, RunEvent::Claim) => RunTransition {
            reclaim: true,
            ..RunTransition::to(S::Running, LeaseEffect::Grant, NextWake::LeaseExpiry)
        },
        (S::Running, RunEvent::Renew) => {
            RunTransition::to(S::Running, LeaseEffect::Extend, NextWake::LeaseExpiry)
        }
        (S::Running, RunEvent::Park { .. } | RunEvent::StartAtMostOnce)
            if state.cancel_requested =>
        {
            RunTransition::stay(state, TransitionOutcome::CancelFenced)
        }
        (S::Running, RunEvent::Park { kind, wait_ref }) => RunTransition {
            wait_kind: Some(*kind),
            wait_ref: wait_ref.clone(),
            ..RunTransition::to(
                S::Waiting,
                LeaseEffect::Clear,
                if *kind == WaitKind::Lock {
                    NextWake::Clear
                } else {
                    NextWake::Due
                },
            )
        },
        (S::Running, RunEvent::StartAtMostOnce) => {
            RunTransition::stay(state, TransitionOutcome::NoChange)
        }
        (_, RunEvent::PromiseSettled { name }) => {
            if state.status == S::Waiting
                && state.wait_kind == Some(WaitKind::Promise)
                && state.wait_ref.as_deref() == Some(name.as_str())
            {
                RunTransition::to(S::Queued, LeaseEffect::Keep, NextWake::Now)
            } else {
                RunTransition::stay(state, TransitionOutcome::NoChange)
            }
        }
        (_, RunEvent::LockGranted { key }) => {
            if state.status == S::Waiting
                && state.wait_kind == Some(WaitKind::Lock)
                && state.wait_ref.as_deref() == Some(key.as_str())
            {
                RunTransition::to(S::Queued, LeaseEffect::Keep, NextWake::Now)
            } else {
                RunTransition::stay(state, TransitionOutcome::NoChange)
            }
        }
        (S::Running, RunEvent::ReleaseLease) => {
            RunTransition::to(S::Queued, LeaseEffect::Clear, NextWake::Now)
        }
        (S::Running, RunEvent::Complete) => {
            RunTransition::to(S::Completed, LeaseEffect::Clear, NextWake::Clear)
        }
        (S::Running, RunEvent::Fail) => {
            RunTransition::to(S::Failed, LeaseEffect::Clear, NextWake::Clear)
        }
        (S::Running, RunEvent::FinishCancelled) => {
            RunTransition::to(S::Cancelled, LeaseEffect::Clear, NextWake::Clear)
        }
        (s, RunEvent::Cancel) if s.is_terminal() => {
            RunTransition::stay(state, TransitionOutcome::AlreadyTerminal)
        }
        (S::Running, RunEvent::Cancel) => RunTransition {
            hint: true,
            ..RunTransition::stay(state, TransitionOutcome::CancelRequested)
        },
        (S::Queued | S::Waiting | S::VersionMissing | S::Nondeterministic, RunEvent::Cancel) => {
            RunTransition::to(S::Cancelled, LeaseEffect::Clear, NextWake::Clear)
        }
        (S::Queued | S::Waiting | S::Running, RunEvent::VersionSweep) => {
            RunTransition::to(S::VersionMissing, LeaseEffect::Clear, NextWake::Clear)
        }
        (S::VersionMissing, RunEvent::RequeueVersionMissing)
        | (S::VersionMissing | S::Nondeterministic, RunEvent::Requeue) => {
            RunTransition::to(S::Queued, LeaseEffect::Keep, NextWake::Now)
        }
        // Cancellation fence (spec 01 §5.6): a block that finds a cancel request finalizes the run `cancelled`,
        // the state `cancel_run` would give the blocked run, instead of parking it without a wake time.
        (S::Running, RunEvent::Block) if state.cancel_requested => {
            RunTransition::to(S::Cancelled, LeaseEffect::Clear, NextWake::Clear)
        }
        (S::Running, RunEvent::Block) => {
            RunTransition::to(S::Nondeterministic, LeaseEffect::Clear, NextWake::Clear)
        }
        _ => return Err(invalid()),
    };
    Ok(t)
}

/// `next_wake_at_ms` of a newly enqueued run: `max(now, not_before)` (spec 01 §7.1, §10.9).
#[must_use]
pub fn enqueue_next_wake_at(now_ms: i64, not_before_ms: Option<i64>) -> i64 {
    not_before_ms.map_or(now_ms, |nb| nb.max(now_ms))
}

/// The columns of an existing run that the enqueue identity rules compare.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExistingRun {
    /// Its run id.
    pub run_id: RunId,
    /// Its workflow name.
    pub workflow_name: String,
    /// `canon::digest("run_input", workflow_name, input)`.
    pub input_digest: [u8; 32],
    /// Its idempotency key.
    pub idempotency_key: Option<String>,
    /// Its status.
    pub status: RunStatus,
}

/// Result of the §8 identity table.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EnqueueDecision {
    /// No existing run matches: insert (with the requested id, or a fresh one from the store's `IdGen`).
    Insert,
    /// The matching run has the same name and input digest: `EnqueueOutcome::Existing`.
    Existing {
        /// The existing run.
        run_id: RunId,
        /// Its status.
        status: RunStatus,
    },
    /// `ZaaminError::IdempotencyConflict { existing }`.
    Conflict {
        /// The existing run that blocks the enqueue.
        existing: RunId,
    },
}

/// Applies the run-identity table of spec 01 §8, evaluated atomically with the insert.
///
/// `by_run_id` is the existing run with `run_id = req_run_id` (pass `None` when `req_run_id` is `None`, including
/// when the store generated the id); `by_key` the existing run with `idempotency_key = req_key`.
#[must_use]
pub fn decide_enqueue_identity(
    req_run_id: Option<RunId>,
    req_key: Option<&str>,
    workflow_name: &str,
    input_digest: &[u8; 32],
    by_run_id: Option<&ExistingRun>,
    by_key: Option<&ExistingRun>,
) -> EnqueueDecision {
    let x = match (by_run_id, by_key) {
        (None, None) => return EnqueueDecision::Insert,
        (Some(a), Some(b)) if a.run_id != b.run_id => {
            return EnqueueDecision::Conflict { existing: a.run_id };
        }
        (None, Some(b)) if req_run_id.is_some() => {
            return EnqueueDecision::Conflict { existing: b.run_id };
        }
        (Some(a), None) if req_key.is_some() && a.idempotency_key.as_deref() != req_key => {
            return EnqueueDecision::Conflict { existing: a.run_id };
        }
        (Some(a), _) => a,
        (None, Some(b)) => b,
    };
    if x.workflow_name != workflow_name || &x.input_digest != input_digest {
        EnqueueDecision::Conflict { existing: x.run_id }
    } else {
        EnqueueDecision::Existing {
            run_id: x.run_id,
            status: x.status,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn st(status: RunStatus) -> RunState {
        RunState::new(status)
    }

    fn waiting(kind: WaitKind, r: Option<&str>) -> RunState {
        RunState {
            wait_kind: Some(kind),
            wait_ref: r.map(str::to_owned),
            ..st(RunStatus::Waiting)
        }
    }

    fn cancel_req(mut s: RunState) -> RunState {
        s.cancel_requested = true;
        s
    }

    fn park(kind: WaitKind, r: Option<&str>) -> RunEvent {
        RunEvent::Park {
            kind,
            wait_ref: r.map(str::to_owned),
        }
    }

    #[test]
    fn claim_and_reclaim() {
        for s in [st(RunStatus::Queued), waiting(WaitKind::Timer, None)] {
            let t = run_transition(&s, &RunEvent::Claim).unwrap();
            assert_eq!(
                (t.to, t.lease, t.next_wake, t.reclaim),
                (
                    RunStatus::Running,
                    LeaseEffect::Grant,
                    NextWake::LeaseExpiry,
                    false
                )
            );
            assert_eq!(t.wait_kind, None);
            assert_eq!(t.wait_ref, None);
        }
        let t = run_transition(&st(RunStatus::Running), &RunEvent::Claim).unwrap();
        assert!(t.reclaim);
        for s in [
            RunStatus::VersionMissing,
            RunStatus::Nondeterministic,
            RunStatus::Completed,
            RunStatus::Failed,
            RunStatus::Cancelled,
        ] {
            assert_eq!(
                run_transition(&st(s), &RunEvent::Claim),
                Err(ZaaminError::InvalidTransition {
                    from: s,
                    event: "claim"
                })
            );
        }
    }

    #[test]
    fn renew_only_running() {
        let t = run_transition(&st(RunStatus::Running), &RunEvent::Renew).unwrap();
        assert_eq!(
            (t.lease, t.next_wake),
            (LeaseEffect::Extend, NextWake::LeaseExpiry)
        );
        assert!(run_transition(&st(RunStatus::Queued), &RunEvent::Renew).is_err());
    }

    #[test]
    fn parking() {
        let r = st(RunStatus::Running);
        let t = run_transition(&r, &park(WaitKind::Timer, None)).unwrap();
        assert_eq!(
            (t.to, t.wait_kind, t.lease, t.next_wake),
            (
                RunStatus::Waiting,
                Some(WaitKind::Timer),
                LeaseEffect::Clear,
                NextWake::Due
            )
        );
        assert!(!t.hint);
        let t = run_transition(&r, &park(WaitKind::Promise, Some("p"))).unwrap();
        assert_eq!(
            (t.wait_ref.as_deref(), t.next_wake),
            (Some("p"), NextWake::Due)
        );
        let t = run_transition(&r, &park(WaitKind::Lock, Some("k"))).unwrap();
        assert_eq!(t.next_wake, NextWake::Clear);
        let t = run_transition(&r, &park(WaitKind::Retry, None)).unwrap();
        assert_eq!(t.next_wake, NextWake::Due);
        assert!(run_transition(&st(RunStatus::Queued), &park(WaitKind::Timer, None)).is_err());
    }

    #[test]
    fn cancellation_fence() {
        let r = cancel_req(st(RunStatus::Running));
        for e in [
            park(WaitKind::Timer, None),
            park(WaitKind::Promise, Some("p")),
            park(WaitKind::Lock, Some("k")),
            park(WaitKind::Retry, None),
            RunEvent::StartAtMostOnce,
        ] {
            let t = run_transition(&r, &e).unwrap();
            assert_eq!(t.outcome, TransitionOutcome::CancelFenced, "{e:?}");
            assert_eq!(
                (t.to, t.lease, t.wait_kind),
                (RunStatus::Running, LeaseEffect::Keep, None)
            );
        }
        let t = run_transition(&st(RunStatus::Running), &RunEvent::StartAtMostOnce).unwrap();
        assert_eq!(t.outcome, TransitionOutcome::NoChange);
        assert!(run_transition(&st(RunStatus::Waiting), &RunEvent::StartAtMostOnce).is_err());
    }

    #[test]
    fn settlement_requeues_only_the_parked_promise() {
        let ev = RunEvent::PromiseSettled { name: "p".into() };
        let t = run_transition(&waiting(WaitKind::Promise, Some("p")), &ev).unwrap();
        assert_eq!(
            (t.to, t.next_wake, t.hint, t.wait_kind),
            (RunStatus::Queued, NextWake::Now, true, None)
        );
        for s in [
            waiting(WaitKind::Promise, Some("other")),
            waiting(WaitKind::Timer, None),
            st(RunStatus::Running),
            st(RunStatus::Completed),
        ] {
            let t = run_transition(&s, &ev).unwrap();
            assert_eq!(t.outcome, TransitionOutcome::NoChange);
            assert_eq!(t.to, s.status);
        }
    }

    #[test]
    fn lock_grant_requeues_only_the_waiter() {
        let ev = RunEvent::LockGranted { key: "k".into() };
        let t = run_transition(&waiting(WaitKind::Lock, Some("k")), &ev).unwrap();
        assert_eq!((t.to, t.hint), (RunStatus::Queued, true));
        let t = run_transition(&st(RunStatus::VersionMissing), &ev).unwrap();
        assert_eq!(t.outcome, TransitionOutcome::NoChange);
        let t = run_transition(&waiting(WaitKind::Lock, Some("j")), &ev).unwrap();
        assert_eq!(t.outcome, TransitionOutcome::NoChange);
    }

    #[test]
    fn release_and_terminal() {
        let r = st(RunStatus::Running);
        let t = run_transition(&r, &RunEvent::ReleaseLease).unwrap();
        assert_eq!(
            (t.to, t.lease, t.next_wake),
            (RunStatus::Queued, LeaseEffect::Clear, NextWake::Now)
        );
        for (e, to) in [
            (RunEvent::Complete, RunStatus::Completed),
            (RunEvent::Fail, RunStatus::Failed),
            (RunEvent::FinishCancelled, RunStatus::Cancelled),
        ] {
            let t = run_transition(&r, &e).unwrap();
            assert_eq!(
                (t.to, t.finalize, t.lease, t.next_wake),
                (to, true, LeaseEffect::Clear, NextWake::Clear)
            );
            // Complete and fail commit even after a cancel request (spec 01 §5.6).
            assert_eq!(run_transition(&cancel_req(r.clone()), &e).unwrap().to, to);
            assert!(run_transition(&st(RunStatus::Queued), &e).is_err());
        }
        assert!(run_transition(&st(RunStatus::Waiting), &RunEvent::ReleaseLease).is_err());
    }

    #[test]
    fn cancel_run() {
        for s in [
            st(RunStatus::Queued),
            waiting(WaitKind::Promise, Some("p")),
            st(RunStatus::VersionMissing),
            st(RunStatus::Nondeterministic),
        ] {
            let t = run_transition(&s, &RunEvent::Cancel).unwrap();
            assert_eq!(
                (t.to, t.finalize, t.outcome, t.wait_kind),
                (RunStatus::Cancelled, true, TransitionOutcome::Applied, None)
            );
        }
        let t = run_transition(&st(RunStatus::Running), &RunEvent::Cancel).unwrap();
        assert_eq!(
            (t.to, t.outcome, t.hint, t.finalize),
            (
                RunStatus::Running,
                TransitionOutcome::CancelRequested,
                true,
                false
            )
        );
        for s in [
            RunStatus::Completed,
            RunStatus::Failed,
            RunStatus::Cancelled,
        ] {
            let t = run_transition(&st(s), &RunEvent::Cancel).unwrap();
            assert_eq!((t.to, t.outcome), (s, TransitionOutcome::AlreadyTerminal));
        }
    }

    #[test]
    fn versions_and_blocking() {
        for s in [
            st(RunStatus::Queued),
            waiting(WaitKind::Retry, None),
            st(RunStatus::Running),
        ] {
            let t = run_transition(&s, &RunEvent::VersionSweep).unwrap();
            assert_eq!(
                (t.to, t.lease, t.next_wake, t.wait_kind),
                (
                    RunStatus::VersionMissing,
                    LeaseEffect::Clear,
                    NextWake::Clear,
                    None
                )
            );
        }
        assert!(run_transition(&st(RunStatus::Completed), &RunEvent::VersionSweep).is_err());
        let t = run_transition(
            &st(RunStatus::VersionMissing),
            &RunEvent::RequeueVersionMissing,
        )
        .unwrap();
        assert_eq!((t.to, t.next_wake), (RunStatus::Queued, NextWake::Now));
        assert!(
            run_transition(
                &st(RunStatus::Nondeterministic),
                &RunEvent::RequeueVersionMissing
            )
            .is_err()
        );
        for s in [RunStatus::VersionMissing, RunStatus::Nondeterministic] {
            assert_eq!(
                run_transition(&st(s), &RunEvent::Requeue).unwrap().to,
                RunStatus::Queued
            );
        }
        assert!(run_transition(&st(RunStatus::Running), &RunEvent::Requeue).is_err());
        let t = run_transition(&st(RunStatus::Running), &RunEvent::Block).unwrap();
        assert_eq!(
            (t.to, t.lease, t.next_wake),
            (
                RunStatus::Nondeterministic,
                LeaseEffect::Clear,
                NextWake::Clear
            )
        );
        assert!(run_transition(&st(RunStatus::Queued), &RunEvent::Block).is_err());
        // A block that finds a cancel request finalizes the run instead of parking it.
        let t = run_transition(&cancel_req(st(RunStatus::Running)), &RunEvent::Block).unwrap();
        assert_eq!(
            (t.to, t.finalize, t.next_wake, t.lease),
            (
                RunStatus::Cancelled,
                true,
                NextWake::Clear,
                LeaseEffect::Clear
            )
        );
    }

    #[test]
    fn event_names_are_distinct() {
        let events = [
            RunEvent::Claim,
            RunEvent::Renew,
            park(WaitKind::Timer, None),
            RunEvent::StartAtMostOnce,
            RunEvent::PromiseSettled { name: "p".into() },
            RunEvent::LockGranted { key: "k".into() },
            RunEvent::ReleaseLease,
            RunEvent::Complete,
            RunEvent::Fail,
            RunEvent::FinishCancelled,
            RunEvent::Cancel,
            RunEvent::VersionSweep,
            RunEvent::RequeueVersionMissing,
            RunEvent::Requeue,
            RunEvent::Block,
        ];
        let mut names: Vec<_> = events.iter().map(RunEvent::name).collect();
        names.sort_unstable();
        names.dedup();
        assert_eq!(names.len(), events.len());
    }

    #[test]
    fn next_wake_at_enqueue() {
        assert_eq!(enqueue_next_wake_at(100, None), 100);
        assert_eq!(enqueue_next_wake_at(100, Some(50)), 100);
        assert_eq!(enqueue_next_wake_at(100, Some(150)), 150);
    }

    fn rid(n: u128) -> RunId {
        RunId(uuid::Uuid::from_u128(n))
    }

    fn existing(n: u128, name: &str, digest: u8, key: Option<&str>) -> ExistingRun {
        ExistingRun {
            run_id: rid(n),
            workflow_name: name.into(),
            input_digest: [digest; 32],
            idempotency_key: key.map(str::to_owned),
            status: RunStatus::Queued,
        }
    }

    #[test]
    fn enqueue_identity_table() {
        let d = [7u8; 32];
        // neither A nor B
        assert_eq!(
            decide_enqueue_identity(Some(rid(1)), Some("k"), "w", &d, None, None),
            EnqueueDecision::Insert
        );
        // A and B are different runs
        let a = existing(1, "w", 7, Some("ka"));
        let b = existing(2, "w", 7, Some("k"));
        assert_eq!(
            decide_enqueue_identity(Some(rid(1)), Some("k"), "w", &d, Some(&a), Some(&b)),
            EnqueueDecision::Conflict { existing: rid(1) }
        );
        // only B, req.run_id given
        assert_eq!(
            decide_enqueue_identity(Some(rid(9)), Some("k"), "w", &d, None, Some(&b)),
            EnqueueDecision::Conflict { existing: rid(2) }
        );
        // only B, no req.run_id: same name + digest → Existing
        assert_eq!(
            decide_enqueue_identity(None, Some("k"), "w", &d, None, Some(&b)),
            EnqueueDecision::Existing {
                run_id: rid(2),
                status: RunStatus::Queued
            }
        );
        // only A, key given and A's key differs or is NULL
        assert_eq!(
            decide_enqueue_identity(Some(rid(1)), Some("k"), "w", &d, Some(&a), None),
            EnqueueDecision::Conflict { existing: rid(1) }
        );
        let a_nokey = existing(1, "w", 7, None);
        assert_eq!(
            decide_enqueue_identity(Some(rid(1)), Some("k"), "w", &d, Some(&a_nokey), None),
            EnqueueDecision::Conflict { existing: rid(1) }
        );
        // only A, no key requested → compare name and digest
        assert_eq!(
            decide_enqueue_identity(Some(rid(1)), None, "w", &d, Some(&a), None),
            EnqueueDecision::Existing {
                run_id: rid(1),
                status: RunStatus::Queued
            }
        );
        // A and B are the same run
        let ab = existing(3, "w", 7, Some("k"));
        assert_eq!(
            decide_enqueue_identity(Some(rid(3)), Some("k"), "w", &d, Some(&ab), Some(&ab)),
            EnqueueDecision::Existing {
                run_id: rid(3),
                status: RunStatus::Queued
            }
        );
        // other workflow name or other digest
        assert_eq!(
            decide_enqueue_identity(Some(rid(3)), Some("k"), "other", &d, Some(&ab), Some(&ab)),
            EnqueueDecision::Conflict { existing: rid(3) }
        );
        assert_eq!(
            decide_enqueue_identity(None, Some("k"), "w", &[8u8; 32], None, Some(&ab)),
            EnqueueDecision::Conflict { existing: rid(3) }
        );
    }
}
