//! State machines of spec 01 §7: run, promise, per-key lock and journal entry.
//!
//! Everything here is pure: the functions take the current state and an event and return the decision. Both
//! `MemJournal` and `zaamin-pg` apply these decisions so that the two stores agree; the SQL of spec 01 §10 is the
//! set-based form of the same tables.

mod entry;
mod lock;
mod promise;
mod run;

pub use entry::{
    entry_transition_allowed, require_entry, require_step_result, validate_entry_transition,
};
pub use lock::{
    AcquireDecision, KeyLock, ReleaseDecision, check_lock_order, decide_acquire, decide_release,
};
pub use promise::{
    AwaitDecision, PromiseView, ResolveDecision, RunPresence, decide_await, decide_resolve,
    merge_deadline, promise_expired,
};
pub use run::{
    EnqueueDecision, ExistingRun, LeaseEffect, NextWake, RunEvent, RunState, RunTransition,
    TransitionOutcome, decide_enqueue_identity, enqueue_next_wake_at, run_transition,
};

use crate::error::ZaaminError;

/// Implements `as_str` and `parse` (the stored snake_case spelling) for a field-less enum.
macro_rules! str_enum {
    ($ty:ident, $what:literal, { $($variant:ident => $s:literal),+ $(,)? }) => {
        impl $ty {
            /// Every variant, in declaration order.
            pub const ALL: &'static [$ty] = &[$($ty::$variant),+];

            /// The stored snake_case spelling (the DDL `CHECK` values of spec 01 §10.1).
            #[must_use]
            pub fn as_str(&self) -> &'static str {
                match self { $($ty::$variant => $s),+ }
            }

            /// Parses the stored spelling; an unknown string is `ZaaminError::Corrupt`.
            pub fn parse(s: &str) -> Result<Self, ZaaminError> {
                match s {
                    $($s => Ok($ty::$variant),)+
                    _ => Err(ZaaminError::Corrupt { what: $what }),
                }
            }
        }

        impl std::fmt::Display for $ty {
            fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str(self.as_str())
            }
        }
    };
}
pub(crate) use str_enum;

/// Run status (spec 01 §7.1). `waiting` carries a [`WaitKind`] in a separate field.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, serde::Serialize, serde::Deserialize,
)]
#[serde(rename_all = "snake_case")]
pub enum RunStatus {
    /// Claimable at or after `next_wake_at_ms`.
    Queued,
    /// Leased by a worker.
    Running,
    /// Parked on a timer, promise, lock or retry.
    Waiting,
    /// No registered handler for its (name, version); parked until requeued.
    VersionMissing,
    /// Parked after a determinism violation; operator requeue or cancel.
    Nondeterministic,
    /// Terminal: finished with an output.
    Completed,
    /// Terminal: finished with a failure.
    Failed,
    /// Terminal: cancelled.
    Cancelled,
}

str_enum!(RunStatus, "run_status", {
    Queued => "queued", Running => "running", Waiting => "waiting", VersionMissing => "version_missing",
    Nondeterministic => "nondeterministic", Completed => "completed", Failed => "failed", Cancelled => "cancelled",
});

impl RunStatus {
    /// `completed`, `failed` or `cancelled`.
    #[must_use]
    pub fn is_terminal(&self) -> bool {
        matches!(self, Self::Completed | Self::Failed | Self::Cancelled)
    }
}

/// What a `waiting` run is parked on (spec 01 §7.1).
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, serde::Serialize, serde::Deserialize,
)]
#[serde(rename_all = "snake_case")]
pub enum WaitKind {
    /// Durable timer; `next_wake_at_ms` = wake time.
    Timer,
    /// Named promise; `next_wake_at_ms` = deadline or none; `wait_ref` = promise name.
    Promise,
    /// Keyed lock; `next_wake_at_ms` none; `wait_ref` = lock key.
    Lock,
    /// Step retry backoff; `next_wake_at_ms` = retry time.
    Retry,
}

str_enum!(WaitKind, "wait_kind", { Timer => "timer", Promise => "promise", Lock => "lock", Retry => "retry" });

/// Journal entry kind (spec 01 §5.8).
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, serde::Serialize, serde::Deserialize,
)]
#[serde(rename_all = "snake_case")]
pub enum EntryKind {
    /// `step` (at-least-once attempts).
    Step,
    /// `step_at_most_once`.
    StepAmo,
    /// Journaled `now_ms`.
    Now,
    /// Journaled `random_u64`.
    Random,
    /// Journaled `new_id`.
    NewId,
    /// Durable timer.
    Timer,
    /// `promise` (create).
    PromiseCreate,
    /// `await_promise` / `await_child`.
    PromiseAwait,
    /// `peek_promise`.
    PromisePeek,
    /// `lock`.
    LockAcquire,
    /// `unlock`.
    LockRelease,
    /// `enqueue_child`.
    Child,
}

str_enum!(EntryKind, "entry_kind", {
    Step => "step", StepAmo => "step_amo", Now => "now", Random => "random", NewId => "new_id", Timer => "timer",
    PromiseCreate => "promise_create", PromiseAwait => "promise_await", PromisePeek => "promise_peek",
    LockAcquire => "lock_acquire", LockRelease => "lock_release", Child => "child",
});

impl EntryKind {
    /// True for the kinds the context buffers as local entries (spec 01 §5.4).
    #[must_use]
    pub fn is_local(&self) -> bool {
        matches!(self, Self::Now | Self::Random | Self::NewId)
    }
}

/// Journal entry state (spec 01 §7.4).
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, serde::Serialize, serde::Deserialize,
)]
#[serde(rename_all = "snake_case")]
pub enum EntryState {
    /// Result recorded (or value / settlement / grant recorded).
    Completed,
    /// Terminal step failure recorded.
    Failed,
    /// A step attempt failed and the next one is due at `retry_at_ms`.
    RetryWait,
    /// At-most-once start marker, no result yet.
    Started,
    /// At-most-once step whose outcome is unknown.
    Indeterminate,
    /// Timer, promise await or lock acquire not yet satisfied.
    Waiting,
    /// Timer elapsed.
    Fired,
}

str_enum!(EntryState, "entry_state", {
    Completed => "completed", Failed => "failed", RetryWait => "retry_wait", Started => "started",
    Indeterminate => "indeterminate", Waiting => "waiting", Fired => "fired",
});

/// Promise state (spec 01 §7.2).
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, serde::Serialize, serde::Deserialize,
)]
#[serde(rename_all = "snake_case")]
pub enum PromiseState {
    /// Not settled.
    Pending,
    /// Settled with a value.
    Resolved,
    /// Settled with a rejection.
    Rejected,
    /// Settled by its deadline.
    TimedOut,
    /// Settled because the run reached a terminal state.
    Cancelled,
}

str_enum!(PromiseState, "promise_state", {
    Pending => "pending", Resolved => "resolved", Rejected => "rejected", TimedOut => "timed_out",
    Cancelled => "cancelled",
});

impl PromiseState {
    /// Every state except `pending`.
    #[must_use]
    pub fn is_settled(&self) -> bool {
        !matches!(self, Self::Pending)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn roundtrip<T: Copy + PartialEq + std::fmt::Debug + serde::Serialize>(
        all: &[T],
        as_str: fn(&T) -> &'static str,
        parse: fn(&str) -> Result<T, ZaaminError>,
    ) {
        for v in all {
            assert_eq!(parse(as_str(v)).unwrap(), *v);
            assert_eq!(
                serde_json::to_value(v).unwrap(),
                serde_json::Value::String(as_str(v).to_owned())
            );
        }
        assert!(parse("nope").is_err());
    }

    #[test]
    fn spellings_roundtrip() {
        roundtrip(RunStatus::ALL, RunStatus::as_str, RunStatus::parse);
        roundtrip(WaitKind::ALL, WaitKind::as_str, WaitKind::parse);
        roundtrip(EntryKind::ALL, EntryKind::as_str, EntryKind::parse);
        roundtrip(EntryState::ALL, EntryState::as_str, EntryState::parse);
        roundtrip(PromiseState::ALL, PromiseState::as_str, PromiseState::parse);
        assert_eq!(RunStatus::ALL.len(), 8);
        assert_eq!(EntryKind::ALL.len(), 12);
        assert_eq!(EntryState::ALL.len(), 7);
        assert_eq!(RunStatus::VersionMissing.to_string(), "version_missing");
        assert_eq!(
            RunStatus::parse("bogus"),
            Err(ZaaminError::Corrupt { what: "run_status" })
        );
    }

    #[test]
    fn predicates() {
        let terminal: Vec<_> = RunStatus::ALL.iter().filter(|s| s.is_terminal()).collect();
        assert_eq!(
            terminal,
            [
                &RunStatus::Completed,
                &RunStatus::Failed,
                &RunStatus::Cancelled
            ]
        );
        let local: Vec<_> = EntryKind::ALL.iter().filter(|k| k.is_local()).collect();
        assert_eq!(
            local,
            [&EntryKind::Now, &EntryKind::Random, &EntryKind::NewId]
        );
        assert!(!PromiseState::Pending.is_settled());
        assert!(PromiseState::TimedOut.is_settled());
    }
}
