//! Handler errors: [`ToolError`] and [`ToolErrorKind`] (spec 16 §7.3).
//!
//! A handler or a binder fails with a [`ToolError`]. The kind decides the model-visible status (spec 16 §7.3):
//! `VaultSealed` → VAULT_SEALED; `PinRejected`, `SecretInText` and `EgressRefused` → DENIED (`guardrail`);
//! `Indeterminate` → INDETERMINATE; `TurnHasQuestion` → PAUSED; `BindingChanged` → `ERROR binding_changed`;
//! `AuditUnavailable` → `ERROR audit_unavailable`; `PermitMismatch` and `Internal` → `ERROR internal`; the
//! rest → `ERROR <kind>`. The message never carries secret material (spec 00 §11.3); it is scrubbed again
//! before it reaches the model, the ledger or audit (spec 16 §7.4).

use daromadar_types::NotificationId;
use std::fmt;

/// What went wrong in a binder or handler.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum ToolErrorKind {
    /// The target does not exist (or is not visible from this workspace).
    NotFound,
    /// The target is in a state that conflicts with the call.
    Conflict,
    /// The call matches more than one target.
    Ambiguous,
    /// A backend is unreachable or the call cannot run now.
    Unavailable,
    /// The upstream system answered with an error.
    Upstream,
    /// The call is valid but not supported for this target.
    Unsupported,
    /// The result is too large to return, even after spilling.
    TooLarge,
    /// A rate limit refused the call.
    RateLimited,
    /// The vault is sealed; the call was not run.
    VaultSealed,
    /// A vault pin or field check refused the secret (guardrail `vault_pin`).
    PinRejected,
    /// Typed text contains an active secret (guardrail `secret_in_text`).
    SecretInText,
    /// The egress client refused the address, port or connection (guardrail `egress`).
    EgressRefused,
    /// The handler's own re-verification found a different page, frame or document.
    BindingChanged,
    /// The audit write that must precede a secret use failed; the secret was not used.
    AuditUnavailable,
    /// The permit does not match the call id or the call digest; the handler was not entered.
    PermitMismatch,
    /// The turn already has a question (spec 16 §9.7); the call is answered PAUSED.
    TurnHasQuestion {
        /// The question the turn already asked.
        question_id: NotificationId,
    },
    /// The call started, but its effect is unknown.
    Indeterminate {
        /// A fixed sentence naming the cause (spec 16 §6.6 INDETERMINATE).
        cause: &'static str,
    },
    /// A defect; the model sees only a fixed message.
    Internal,
}

impl ToolErrorKind {
    /// The kind in snake_case, as spec 08's `tool_call.failed.tool_error` and the `ERROR <kind>` line carry it.
    pub const fn as_str(&self) -> &'static str {
        match self {
            ToolErrorKind::NotFound => "not_found",
            ToolErrorKind::Conflict => "conflict",
            ToolErrorKind::Ambiguous => "ambiguous",
            ToolErrorKind::Unavailable => "unavailable",
            ToolErrorKind::Upstream => "upstream",
            ToolErrorKind::Unsupported => "unsupported",
            ToolErrorKind::TooLarge => "too_large",
            ToolErrorKind::RateLimited => "rate_limited",
            ToolErrorKind::VaultSealed => "vault_sealed",
            ToolErrorKind::PinRejected => "pin_rejected",
            ToolErrorKind::SecretInText => "secret_in_text",
            ToolErrorKind::EgressRefused => "egress_refused",
            ToolErrorKind::BindingChanged => "binding_changed",
            ToolErrorKind::AuditUnavailable => "audit_unavailable",
            ToolErrorKind::PermitMismatch => "permit_mismatch",
            ToolErrorKind::TurnHasQuestion { .. } => "turn_has_question",
            ToolErrorKind::Indeterminate { .. } => "indeterminate",
            ToolErrorKind::Internal => "internal",
        }
    }
}

impl fmt::Display for ToolErrorKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// A binder or handler failure.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[error("{kind}: {message}")]
pub struct ToolError {
    /// What went wrong.
    pub kind: ToolErrorKind,
    /// A short sentence for the model; never secret material.
    pub message: String,
    /// `true` when a retry may succeed (adds the retry line to the ERROR text).
    pub retryable: bool,
}

impl ToolError {
    /// An error of `kind` with `message`, not retryable.
    pub fn new(kind: ToolErrorKind, message: impl Into<String>) -> Self {
        Self {
            kind,
            message: message.into(),
            retryable: false,
        }
    }

    /// The same error, marked retryable.
    #[must_use]
    pub fn retryable(mut self) -> Self {
        self.retryable = true;
        self
    }

    /// The permit did not match the call (SEC-DSP-02); rendered as `ERROR internal`.
    pub fn permit_mismatch() -> Self {
        Self::new(
            ToolErrorKind::PermitMismatch,
            "the dispatch permit does not match this call",
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use daromadar_types::SeededIdGen;

    #[test]
    fn kind_names_are_snake_case_of_the_variants() {
        let question_id = NotificationId::generate(&SeededIdGen::new(1));
        let all = [
            (ToolErrorKind::NotFound, "not_found"),
            (ToolErrorKind::Conflict, "conflict"),
            (ToolErrorKind::Ambiguous, "ambiguous"),
            (ToolErrorKind::Unavailable, "unavailable"),
            (ToolErrorKind::Upstream, "upstream"),
            (ToolErrorKind::Unsupported, "unsupported"),
            (ToolErrorKind::TooLarge, "too_large"),
            (ToolErrorKind::RateLimited, "rate_limited"),
            (ToolErrorKind::VaultSealed, "vault_sealed"),
            (ToolErrorKind::PinRejected, "pin_rejected"),
            (ToolErrorKind::SecretInText, "secret_in_text"),
            (ToolErrorKind::EgressRefused, "egress_refused"),
            (ToolErrorKind::BindingChanged, "binding_changed"),
            (ToolErrorKind::AuditUnavailable, "audit_unavailable"),
            (ToolErrorKind::PermitMismatch, "permit_mismatch"),
            (
                ToolErrorKind::TurnHasQuestion { question_id },
                "turn_has_question",
            ),
            (ToolErrorKind::Indeterminate { cause: "c" }, "indeterminate"),
            (ToolErrorKind::Internal, "internal"),
        ];
        for (kind, name) in all {
            assert_eq!(kind.as_str(), name);
            assert_eq!(kind.to_string(), name);
        }
    }

    #[test]
    fn constructors_and_display() {
        let e = ToolError::new(ToolErrorKind::Upstream, "the server said no");
        assert!(!e.retryable);
        assert_eq!(e.to_string(), "upstream: the server said no");
        assert!(e.clone().retryable().retryable);
        let p = ToolError::permit_mismatch();
        assert_eq!(p.kind, ToolErrorKind::PermitMismatch);
        assert!(!p.retryable);
    }
}
