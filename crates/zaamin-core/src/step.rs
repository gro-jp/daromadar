//! Step options, attempt errors and step outcomes (spec 01 §5.1).

use serde::{Deserialize, Serialize};

use crate::cancel::CancelSignal;
use crate::ids::RunId;
use crate::retry::RetryPolicy;

/// Options of an at-least-once `step`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct StepOptions {
    /// Retry policy for `AttemptError::Retryable`.
    pub retry: RetryPolicy,
    /// Per-attempt timeout via the injected `Sleeper`; a timeout is `Retryable { code: "timeout" }`.
    pub attempt_timeout_ms: Option<u64>,
}

/// Options of a `step_at_most_once`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct AmoOptions {
    /// Timeout of the single invocation; a timeout records the step `indeterminate`.
    pub timeout_ms: Option<u64>,
}

/// Error returned by one step attempt.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum AttemptError {
    /// May succeed on retry. `retry_after_ms` replaces the computed backoff (capped at `max_backoff_ms`).
    Retryable {
        /// `[a-z0-9_]{1,64}`.
        code: String,
        /// At most 4 KiB, no secrets.
        message: String,
        /// Callee-requested delay.
        retry_after_ms: Option<u64>,
    },
    /// Will not succeed on retry; recorded as the step's failure.
    Terminal {
        /// `[a-z0-9_]{1,64}`.
        code: String,
        /// At most 4 KiB, no secrets.
        message: String,
    },
}

impl AttemptError {
    /// A retryable error without a callee-requested delay.
    #[must_use]
    pub fn retryable(code: impl Into<String>, message: impl Into<String>) -> Self {
        Self::Retryable {
            code: code.into(),
            message: message.into(),
            retry_after_ms: None,
        }
    }

    /// A terminal error.
    #[must_use]
    pub fn terminal(code: impl Into<String>, message: impl Into<String>) -> Self {
        Self::Terminal {
            code: code.into(),
            message: message.into(),
        }
    }

    /// The error code.
    #[must_use]
    pub fn code(&self) -> &str {
        match self {
            Self::Retryable { code, .. } | Self::Terminal { code, .. } => code,
        }
    }

    /// The error message.
    #[must_use]
    pub fn message(&self) -> &str {
        match self {
            Self::Retryable { message, .. } | Self::Terminal { message, .. } => message,
        }
    }
}

/// A committed step failure (terminal error, or retries exhausted). Stored as the entry's `failure` JSON.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct StepFailure {
    /// Code of the last attempt error.
    pub code: String,
    /// Message of the last attempt error.
    pub message: String,
    /// Number of attempts made.
    pub attempts: u32,
}

impl StepFailure {
    /// The failure as stores keep it: a valid code ([`crate::limits::sanitize_failure_code`]), U+0000 removed from
    /// the message and the message truncated to 4 KiB ([`crate::limits::truncate_message`]). The engine applies it before it returns a failure to the
    /// workflow, so live execution and replay observe the same value.
    #[must_use]
    pub fn storable(self) -> Self {
        Self {
            code: crate::limits::sanitize_failure_code(&self.code),
            message: crate::limits::truncate_message(&self.message),
            attempts: self.attempts,
        }
    }
}

/// Outcome of a `step_at_most_once` that is not a value.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum StepError {
    /// The closure returned an error (either variant).
    Failed(StepFailure),
    /// The outcome is unknown: the start marker was committed but no result (crash, timeout or panic). Never
    /// retried by the engine (G3).
    Indeterminate(StepIndeterminate),
}

/// Details of an indeterminate at-most-once step.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct StepIndeterminate {
    /// Step name.
    pub step: String,
    /// Journal position.
    pub seq: u32,
    /// When the start marker was committed.
    pub started_at_ms: i64,
}

/// What a step closure receives for one attempt.
#[derive(Debug, Clone)]
pub struct StepCtx {
    /// The run.
    pub run_id: RunId,
    /// Journal position of the step.
    pub seq: u32,
    /// Step name.
    pub name: String,
    /// Attempt number, 1-based.
    pub attempt: u32,
    /// `"zmn-{run_id}-{seq}"`, identical for every attempt and worker (G2).
    pub idempotency_key: String,
    /// Fires on cancel request, lease loss or shutdown.
    pub cancel: CancelSignal,
}

/// The idempotency key of the step at `seq`: `zmn-{run_id}-{seq}`.
#[must_use]
pub fn idempotency_key(run_id: &RunId, seq: u32) -> String {
    format!("zmn-{run_id}-{seq}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn attempt_error_accessors() {
        let r = AttemptError::retryable("http_503", "busy");
        assert_eq!((r.code(), r.message()), ("http_503", "busy"));
        let t = AttemptError::terminal("bad", "no");
        assert_eq!((t.code(), t.message()), ("bad", "no"));
        assert_eq!(serde_json::to_value(&t).unwrap()["kind"], "terminal");
        let f = StepFailure {
            code: "a\0".into(),
            message: "m\0n".into(),
            attempts: 2,
        }
        .storable();
        assert_eq!(
            f,
            StepFailure {
                code: "a".into(),
                message: "mn".into(),
                attempts: 2
            }
        );
    }

    #[test]
    fn defaults_and_key() {
        let o = StepOptions::default();
        assert_eq!(o.retry, RetryPolicy::default());
        assert_eq!(o.attempt_timeout_ms, None);
        assert_eq!(AmoOptions::default().timeout_ms, None);
        let id = RunId(uuid::Uuid::from_u128(0xab));
        assert_eq!(
            idempotency_key(&id, 4),
            "zmn-00000000-0000-0000-0000-0000000000ab-4"
        );
    }
}
