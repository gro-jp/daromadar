//! The crate error type (spec 00 §11.3, spec 01 §3–§10).
//!
//! Messages never contain payload values, promise values or failure messages: callers may put arbitrary data in
//! those, and errors end up in logs. Names and lock keys are identifiers chosen by the embedding application and
//! must not carry secrets either (spec 01 §2).

use crate::ids::RunId;
use crate::state::RunStatus;

/// Why a fenced write was rejected (spec 01 §8, "Rules for every implementation").
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum LeaseLostReason {
    /// The run row's `lease_epoch` or `lease_worker_id` differs from the token (a newer claim exists).
    EpochMismatch,
    /// The lease has expired by the store's clock.
    Expired,
    /// The run is not `running` (parked, finished, deleted or never claimed).
    NotRunning,
}

impl LeaseLostReason {
    /// Stable snake_case name.
    #[must_use]
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::EpochMismatch => "epoch_mismatch",
            Self::Expired => "expired",
            Self::NotRunning => "not_running",
        }
    }
}

/// A backend failure (spec 01 §8): the database is unreachable, a statement failed, or a commit was ambiguous.
///
/// `transient = true` means a retry may succeed. The message is written by the adapter and must not contain bound
/// values (it may contain a SQLSTATE or a statement name).
#[derive(Debug, Clone, PartialEq, Eq, Hash, thiserror::Error)]
#[error("store error (transient: {transient}): {message}")]
pub struct StoreError {
    /// Whether retrying the operation may succeed.
    pub transient: bool,
    /// Diagnostic text without payload data.
    pub message: String,
}

/// Every error of zaamin-core and its adapters.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum ZaaminError {
    /// A fenced write was rejected; nothing was written (G6).
    #[error("lease lost ({})", reason.as_str())]
    LeaseLost {
        /// Why the fence check failed.
        reason: LeaseLostReason,
    },
    /// A serialized payload exceeds `payload_max_bytes` (spec 01 §3).
    #[error("{what} is {size} bytes, more than the limit of {max} bytes")]
    PayloadTooLarge {
        /// Which payload (`input`, `output`, `promise_value`, `failure`, …).
        what: &'static str,
        /// Serialized size in bytes.
        size: u64,
        /// The configured limit.
        max: u64,
    },
    /// A payload (input, output, promise value, labels, …) contains U+0000 in a string or an object key.
    ///
    /// PostgreSQL `JSONB` and `TEXT` cannot hold it, so every store refuses it the same way (spec 01 §3).
    #[error("{what} contains a NUL character (U+0000), which stores cannot hold")]
    NulCharacter {
        /// Which payload (`input`, `labels`, `output`, `step_output`, `promise_value`, …).
        what: &'static str,
    },
    /// A payload nests more than `limits::MAX_JSON_DEPTH` JSON containers: it could be written but not read back
    /// (the JSON parser has a recursion limit), so every store refuses it the same way (spec 01 §3).
    #[error("{what} nests more than {max} JSON containers")]
    PayloadTooDeep {
        /// Which payload (`input`, `labels`, `output`, `step_output`, `promise_value`, …).
        what: &'static str,
        /// The limit.
        max: usize,
    },
    /// A name, key or label breaks its length or character rules (spec 01 §3).
    #[error("invalid {what}")]
    InvalidName {
        /// Which kind of name (`step_name`, `promise_name`, `lock_key`, `workflow_name`, …).
        what: &'static str,
    },
    /// A promise name uses an engine-reserved prefix (`zaamin:` or `child:`), or an idempotency key the one of cron
    /// tick runs (`cron:`) or, outside `enqueue_child`, of child runs (`child:`).
    #[error("name or key uses a reserved prefix")]
    ReservedName,
    /// The nil UUID was given as a run id (spec 01 §8).
    #[error("the nil UUID is not a valid run id")]
    InvalidRunId,
    /// An enqueue matched an existing run with a different identity (spec 01 §8 identity table).
    #[error("idempotency conflict with run {existing}")]
    IdempotencyConflict {
        /// The existing run that blocks the enqueue.
        existing: RunId,
    },
    /// A journal row at `seq` already exists and differs from the one being written (spec 01 §8).
    #[error("journal conflict at seq {seq}")]
    JournalConflict {
        /// Journal position.
        seq: u32,
    },
    /// The run awaited a promise, slept or contended for a lock while holding a lock (spec 01 §5.2, §5.3, §8).
    #[error("suspending while holding a lock")]
    LockHeldAcrossSuspend,
    /// The run tried to acquire a key it already holds (spec 01 §5.5).
    #[error("lock re-entry")]
    LockReentry,
    /// The run released a key it does not hold (spec 01 §5.5).
    #[error("lock not held")]
    LockNotHeld,
    /// The run acquired a key that does not sort after every key it holds (spec 01 §5.5).
    #[error("lock order violation")]
    LockOrderViolation,
    /// No workflow with this name is registered (spec 01 §8 `RunAdmin::start`).
    #[error("unknown workflow {name}")]
    UnknownWorkflow {
        /// Workflow name.
        name: String,
    },
    /// A workflow key was registered twice (spec 01 §4).
    #[error("workflow {name} version {version} is already registered")]
    DuplicateWorkflow {
        /// Workflow name.
        name: String,
        /// Workflow version.
        version: u32,
    },
    /// `Registry::set_current` named a version that is not registered.
    #[error("workflow {name} version {version} is not registered")]
    VersionNotRegistered {
        /// Workflow name.
        name: String,
        /// Workflow version.
        version: u32,
    },
    /// A `WorkerConfig` field is out of range (spec 01 §9.1).
    #[error("invalid worker config field {field}")]
    InvalidConfig {
        /// Field name as in the struct.
        field: &'static str,
    },
    /// A `RetryPolicy` field is out of range (spec 01 §6).
    #[error("invalid retry policy field {field}")]
    InvalidRetryPolicy {
        /// Field name as in the struct.
        field: &'static str,
    },
    /// A `RunFailure` or `StepFailure` code is not `[a-z0-9_]{1,64}`.
    #[error("invalid failure code")]
    InvalidFailureCode,
    /// A schedule field is out of range (spec 01 §12, DDL checks of `zaamin.schedules`), or a caller set
    /// `EnqueueRequest::schedule` (field `schedule`), which only cron materialization may set.
    #[error("invalid schedule field {field}")]
    InvalidSchedule {
        /// Field name as in `ScheduleSpec` (`schedule` for `EnqueueRequest::schedule`).
        field: &'static str,
    },
    /// A cron expression does not parse (spec 01 §12).
    #[error("invalid cron expression")]
    InvalidCron,
    /// A time-zone name is not in the tz database (spec 01 §12).
    #[error("invalid time zone")]
    InvalidTimeZone,
    /// The run does not exist (never enqueued, or deleted by retention).
    #[error("run {run_id} not found")]
    RunNotFound {
        /// The missing run.
        run_id: RunId,
    },
    /// The run is terminal, so the operation (for example a promise settlement) is refused (spec 01 §7.2).
    #[error("run {run_id} is terminal")]
    RunTerminal {
        /// The terminal run.
        run_id: RunId,
    },
    /// The schedule does not exist.
    #[error("schedule not found")]
    ScheduleNotFound,
    /// An operation is not allowed in the run's current status (state machine of spec 01 §7.1).
    #[error("{event} is not allowed in status {}", from.as_str())]
    InvalidTransition {
        /// Current status.
        from: RunStatus,
        /// The rejected event, as a snake_case name.
        event: &'static str,
    },
    /// A journal entry state change outside spec 01 §7.4.
    #[error("journal entry transition not allowed")]
    InvalidEntryTransition,
    /// A simulated clock was asked to move backwards (spec 01 §13.1).
    #[error("clock cannot move backwards")]
    ClockBackwards,
    /// Serializing or deserializing a value failed. Only the category is kept (serde messages can quote data).
    #[error("{what}: {category}")]
    Codec {
        /// What was being encoded or decoded (`input`, `output`, `promise_value`, …).
        what: &'static str,
        /// `serde_json` error category (`io`, `syntax`, `data`, `eof`).
        category: &'static str,
    },
    /// Stored data has an unexpected shape (unknown enum string, missing column, …).
    #[error("corrupt stored data: {what}")]
    Corrupt {
        /// What was malformed.
        what: &'static str,
    },
    /// A backend failure.
    #[error(transparent)]
    Store(#[from] StoreError),
}

impl ZaaminError {
    /// Builds a [`ZaaminError::Codec`] from a serde_json error without keeping its message.
    #[must_use]
    pub fn codec(what: &'static str, e: &serde_json::Error) -> Self {
        let category = match e.classify() {
            serde_json::error::Category::Io => "io",
            serde_json::error::Category::Syntax => "syntax",
            serde_json::error::Category::Data => "data",
            serde_json::error::Category::Eof => "eof",
        };
        Self::Codec { what, category }
    }

    /// Stable snake_case code, used as `RunFailure::code` when a `Fatal` interrupt fails a run (spec 01 §9.2).
    #[must_use]
    pub fn code(&self) -> &'static str {
        match self {
            Self::LeaseLost { .. } => "lease_lost",
            Self::PayloadTooLarge { .. } => "payload_too_large",
            Self::NulCharacter { .. } => "nul_character",
            Self::PayloadTooDeep { .. } => "payload_too_deep",
            Self::InvalidName { .. } => "invalid_name",
            Self::ReservedName => "reserved_name",
            Self::InvalidRunId => "invalid_run_id",
            Self::IdempotencyConflict { .. } => "idempotency_conflict",
            Self::JournalConflict { .. } => "journal_conflict",
            Self::LockHeldAcrossSuspend => "lock_held_across_suspend",
            Self::LockReentry => "lock_reentry",
            Self::LockNotHeld => "lock_not_held",
            Self::LockOrderViolation => "lock_order_violation",
            Self::UnknownWorkflow { .. } => "unknown_workflow",
            Self::DuplicateWorkflow { .. } => "duplicate_workflow",
            Self::VersionNotRegistered { .. } => "version_not_registered",
            Self::InvalidConfig { .. } => "invalid_config",
            Self::InvalidRetryPolicy { .. } => "invalid_retry_policy",
            Self::InvalidFailureCode => "invalid_failure_code",
            Self::InvalidSchedule { .. } => "invalid_schedule",
            Self::InvalidCron => "invalid_cron",
            Self::InvalidTimeZone => "invalid_time_zone",
            Self::RunNotFound { .. } => "run_not_found",
            Self::RunTerminal { .. } => "run_terminal",
            Self::ScheduleNotFound => "schedule_not_found",
            Self::InvalidTransition { .. } => "invalid_transition",
            Self::InvalidEntryTransition => "invalid_entry_transition",
            Self::ClockBackwards => "clock_backwards",
            Self::Codec { .. } => "codec",
            Self::Corrupt { .. } => "corrupt",
            Self::Store(_) => "store",
        }
    }

    /// True for [`ZaaminError::Store`] errors marked transient.
    #[must_use]
    pub fn is_transient(&self) -> bool {
        matches!(
            self,
            Self::Store(StoreError {
                transient: true,
                ..
            })
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn codec_keeps_only_the_category() {
        let e = serde_json::from_str::<u64>("\"secret-value\"").unwrap_err();
        let z = ZaaminError::codec("input", &e);
        assert_eq!(
            z,
            ZaaminError::Codec {
                what: "input",
                category: "data"
            }
        );
        assert!(!z.to_string().contains("secret"));
        let e = serde_json::from_str::<u64>("").unwrap_err();
        assert_eq!(
            ZaaminError::codec("x", &e),
            ZaaminError::Codec {
                what: "x",
                category: "eof"
            }
        );
        let e = serde_json::from_str::<u64>("}").unwrap_err();
        assert_eq!(
            ZaaminError::codec("x", &e),
            ZaaminError::Codec {
                what: "x",
                category: "syntax"
            }
        );
    }

    #[test]
    fn codes_are_snake_case_and_messages_render() {
        let rid = RunId(uuid::Uuid::from_u128(1));
        let all = [
            ZaaminError::LeaseLost {
                reason: LeaseLostReason::EpochMismatch,
            },
            ZaaminError::LeaseLost {
                reason: LeaseLostReason::Expired,
            },
            ZaaminError::LeaseLost {
                reason: LeaseLostReason::NotRunning,
            },
            ZaaminError::PayloadTooLarge {
                what: "input",
                size: 2,
                max: 1,
            },
            ZaaminError::InvalidName { what: "lock_key" },
            ZaaminError::ReservedName,
            ZaaminError::InvalidRunId,
            ZaaminError::IdempotencyConflict { existing: rid },
            ZaaminError::JournalConflict { seq: 3 },
            ZaaminError::LockHeldAcrossSuspend,
            ZaaminError::LockReentry,
            ZaaminError::LockNotHeld,
            ZaaminError::LockOrderViolation,
            ZaaminError::UnknownWorkflow { name: "w".into() },
            ZaaminError::DuplicateWorkflow {
                name: "w".into(),
                version: 1,
            },
            ZaaminError::VersionNotRegistered {
                name: "w".into(),
                version: 1,
            },
            ZaaminError::InvalidConfig { field: "lease_ms" },
            ZaaminError::InvalidRetryPolicy {
                field: "max_attempts",
            },
            ZaaminError::InvalidFailureCode,
            ZaaminError::InvalidSchedule { field: "name" },
            ZaaminError::InvalidCron,
            ZaaminError::InvalidTimeZone,
            ZaaminError::RunNotFound { run_id: rid },
            ZaaminError::RunTerminal { run_id: rid },
            ZaaminError::ScheduleNotFound,
            ZaaminError::InvalidTransition {
                from: RunStatus::Completed,
                event: "claim",
            },
            ZaaminError::InvalidEntryTransition,
            ZaaminError::ClockBackwards,
            ZaaminError::Codec {
                what: "input",
                category: "data",
            },
            ZaaminError::Corrupt { what: "status" },
            ZaaminError::Store(StoreError {
                transient: true,
                message: "down".into(),
            }),
            ZaaminError::NulCharacter { what: "input" },
            ZaaminError::PayloadTooDeep {
                what: "input",
                max: 100,
            },
        ];
        for e in &all {
            let code = e.code();
            assert!(
                !code.is_empty() && code.bytes().all(|b| b.is_ascii_lowercase() || b == b'_'),
                "{code}"
            );
            assert!(!e.to_string().is_empty());
        }
        assert!(all[30].is_transient());
        assert!(!all[0].is_transient());
        assert_eq!(all[0].to_string(), "lease lost (epoch_mismatch)");
    }
}
