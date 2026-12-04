//! The outcome model between a handler and the stored result (spec 16 §6, §7.2, §7.3).
//!
//! A handler returns a [`ToolOutput`] (or a [`ToolError`]); the dispatcher wraps it, or a status of its own
//! (PENDING_APPROVAL, DENIED, …), in an [`Outcome`] and hands it to `ToolRegistry::finish`, which scrubs, shapes
//! and spills it into a [`Finished`]. `finish`, `render` and `render_stored` arrive with the result-shaping
//! package of M2; this module fixes the data they work on.
//!
//! [`StatusResult`] carries the inputs of spec 16 §6.6's fixed texts, and [`FinishCtx`] what `finish` needs to
//! store a spilled field as an artifact. Spec 16 names both without listing their fields; the shapes below
//! follow §6.6 and §9.8 and are recorded for the spec write-back of spec 11 §3.4.

use crate::error::ToolError;
use crate::parse::ArgProblems;
use crate::result::{StoredResult, UntrustedSource};
use crate::services::Trust;
use daromadar_types::dispatch::{ImagePart, TurnEffect};
use daromadar_types::{ApprovalId, CallId, NotificationId, RunId, TaintSet, WorkspaceId};
use std::fmt;

/// What `ToolRegistry::finish` turns into a stored result.
#[derive(Clone, Debug, PartialEq)]
pub enum Outcome {
    /// The handler's output.
    Output(ToolOutput),
    /// The handler's (or binder's) error.
    Failed(ToolError),
    /// A status the dispatcher produced (spec 16 §6.6).
    Status(StatusResult),
}

/// A handler's raw result, before scrubbing and shaping (spec 16 §7.3).
///
/// [`ToolOutput::default`] and [`ToolOutput::fields`] mark spilled artifacts [`Trust::Untrusted`]: a handler whose
/// output is daemon-generated sets [`Trust::Trusted`] itself, so forgetting it only adds a wrapper (INV-12) and
/// never stores untrusted text as trusted.
#[derive(Clone, Debug, PartialEq)]
pub struct ToolOutput {
    /// The top-level fields of `structured`, in any order (the map sorts them).
    pub fields: Vec<(&'static str, OutNode)>,
    /// Raw images (only `browser_screenshot`).
    pub images: Vec<RawImage>,
    /// The taint the result adds to the run.
    pub taint: TaintSet,
    /// What the result does to the turn.
    pub turn_effect: Option<TurnEffect>,
    /// The trust of artifacts spilled from this output.
    pub artifacts_trust: Trust,
}

impl Default for ToolOutput {
    fn default() -> Self {
        Self {
            fields: Vec::new(),
            images: Vec::new(),
            taint: TaintSet::EMPTY,
            turn_effect: None,
            artifacts_trust: Trust::Untrusted,
        }
    }
}

impl ToolOutput {
    /// An output with these fields and nothing else (artifacts untrusted).
    pub fn fields(fields: Vec<(&'static str, OutNode)>) -> Self {
        Self {
            fields,
            ..Self::default()
        }
    }
}

/// One value of a handler's output.
#[derive(Clone, Debug, PartialEq)]
pub enum OutNode {
    /// JSON `null`.
    Null,
    /// A boolean.
    Bool(bool),
    /// An integer.
    Int(i64),
    /// A float (outputs are never hashed, so floats are allowed here).
    Float(f64),
    /// Trusted text.
    Str(String),
    /// Untrusted text; recorded as an [`crate::UntrustedSpan`] and wrapped on the way out.
    Untrusted {
        /// The text.
        text: String,
        /// Where it came from.
        source: UntrustedSource,
    },
    /// An array.
    Array(Vec<OutNode>),
    /// An object.
    Object(Vec<(&'static str, OutNode)>),
}

/// An image as a handler captured it, before re-encoding (spec 16 §6.5).
#[derive(Clone, PartialEq, Eq)]
pub struct RawImage {
    /// The media type of `bytes` (`image/png` or `image/jpeg`).
    pub media_type: &'static str,
    /// The encoded image.
    pub bytes: Vec<u8>,
}

impl fmt::Debug for RawImage {
    /// Prints the size, not the bytes.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RawImage")
            .field("media_type", &self.media_type)
            .field("len", &self.bytes.len())
            .finish()
    }
}

/// The inputs of a fixed status text (spec 16 §6.6). Every string is scrubbed again by `finish`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum StatusResult {
    /// PENDING_APPROVAL (`turn_effect = PausedForApproval`).
    PendingApproval {
        /// The tool name.
        tool: String,
        /// The ledger row.
        call_id: CallId,
        /// The pending approval.
        approval_id: ApprovalId,
        /// The obligation texts joined by `"; "` (spec 07).
        reason: String,
    },
    /// PAUSED: the attempt is paused, the call was not run.
    Paused {
        /// The tool name.
        tool: String,
        /// The ledger row of this call.
        call_id: CallId,
        /// Why the attempt is paused.
        paused_by: PausedBy,
    },
    /// DENIED.
    Denied {
        /// The tool name.
        tool: String,
        /// The ledger row.
        call_id: CallId,
        /// The `reason_code` (stored in `tool_calls.deny_reason`).
        reason_code: DenyCode,
        /// The `{reason}` sentence of the code (spec 16 §6.6 table, spec 07 §13.6).
        reason: String,
        /// The owner's feedback, if the owner gave some.
        feedback: Option<String>,
    },
    /// INDETERMINATE.
    Indeterminate {
        /// The tool name.
        tool: String,
        /// The ledger row.
        call_id: CallId,
        /// The `{cause}` sentence.
        cause: String,
    },
    /// TIMED_OUT (Read class only).
    TimedOut {
        /// The tool name.
        tool: String,
        /// The ledger row.
        call_id: CallId,
        /// The whole seconds the call ran.
        seconds: u64,
    },
    /// QUESTION_SENT (`turn_effect = AskedUser`).
    QuestionSent {
        /// The question.
        question_id: NotificationId,
    },
    /// VAULT_SEALED.
    VaultSealed {
        /// The tool name.
        tool: String,
        /// The ledger row.
        call_id: CallId,
    },
    /// INVALID_ARGUMENTS: rejected before the ledger insert, so no call id.
    InvalidArguments {
        /// The tool name as the client sent it.
        tool: String,
        /// The problems (at most 20 are rendered).
        problems: ArgProblems,
    },
    /// ERROR.
    Error {
        /// The tool name.
        tool: String,
        /// The ledger row; `None` for an error without a row of its own (gate, live-attempt, bind, rate-limit,
        /// self-test, duplicate mismatch).
        call_id: Option<CallId>,
        /// The `ERROR <kind>` word.
        kind: ErrorCode,
        /// The message (fixed for `internal`).
        message: String,
        /// Adds the retry line.
        retryable: bool,
    },
}

/// Why an attempt is paused (`paused_by`, spec 12's `PauseReason`).
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
pub enum PausedBy {
    /// Another call of the attempt waits for the owner's approval.
    Approval {
        /// The waiting call.
        call_id: CallId,
        /// Its approval.
        approval_id: ApprovalId,
    },
    /// The attempt asked the owner a question.
    Question {
        /// The question.
        question_id: NotificationId,
    },
    /// A call needed the vault, which is sealed.
    VaultSealed,
}

impl PausedBy {
    /// The `paused_by` word.
    pub const fn as_str(self) -> &'static str {
        match self {
            PausedBy::Approval { .. } => "approval",
            PausedBy::Question { .. } => "question",
            PausedBy::VaultSealed => "vault_sealed",
        }
    }
}

/// The DENIED `reason_code` values (spec 16 §6.6).
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
pub enum DenyCode {
    /// A guardrail forbids it (`guard-*`, `vault_pin`, `secret_in_text`, `egress`).
    Guardrail,
    /// A policy rule forbids it.
    PolicyForbid,
    /// No policy rule permits it.
    NoPermit,
    /// The policy could not be evaluated (also stale re-check basis and unverifiable control rows).
    PolicyError,
    /// No valid policy is loaded.
    PolicyUnavailable,
    /// A hard budget is used up.
    Budget,
    /// The audit integrity hold blocks Effect tools.
    AuditIntegrity,
    /// The active skill does not allow the tool.
    SkillScope,
    /// The binding changed while the call waited for approval.
    BindingChanged,
    /// The owner denied it.
    Owner,
    /// Duplicate of a call whose approval expired.
    Expired,
    /// Duplicate of a call cancelled with its run.
    Cancelled,
}

impl DenyCode {
    /// Every code, in spec 16 §6.6 table order.
    pub const ALL: [DenyCode; 12] = [
        DenyCode::Guardrail,
        DenyCode::PolicyForbid,
        DenyCode::NoPermit,
        DenyCode::PolicyError,
        DenyCode::PolicyUnavailable,
        DenyCode::Budget,
        DenyCode::AuditIntegrity,
        DenyCode::SkillScope,
        DenyCode::BindingChanged,
        DenyCode::Owner,
        DenyCode::Expired,
        DenyCode::Cancelled,
    ];

    /// The `reason_code` word.
    pub const fn as_str(self) -> &'static str {
        match self {
            DenyCode::Guardrail => "guardrail",
            DenyCode::PolicyForbid => "policy_forbid",
            DenyCode::NoPermit => "no_permit",
            DenyCode::PolicyError => "policy_error",
            DenyCode::PolicyUnavailable => "policy_unavailable",
            DenyCode::Budget => "budget",
            DenyCode::AuditIntegrity => "audit_integrity",
            DenyCode::SkillScope => "skill_scope",
            DenyCode::BindingChanged => "binding_changed",
            DenyCode::Owner => "owner",
            DenyCode::Expired => "expired",
            DenyCode::Cancelled => "cancelled",
        }
    }
}

/// The `ERROR <kind>` words (spec 16 §6.6).
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
pub enum ErrorCode {
    /// `not_found`.
    NotFound,
    /// `conflict`.
    Conflict,
    /// `ambiguous`.
    Ambiguous,
    /// `unavailable`.
    Unavailable,
    /// `upstream`.
    Upstream,
    /// `unsupported`.
    Unsupported,
    /// `too_large`.
    TooLarge,
    /// `rate_limited`.
    RateLimited,
    /// `binding_changed`.
    BindingChanged,
    /// `audit_unavailable`.
    AuditUnavailable,
    /// `internal`.
    Internal,
}

impl ErrorCode {
    /// Every kind, in spec 16 §6.6 order.
    pub const ALL: [ErrorCode; 11] = [
        ErrorCode::NotFound,
        ErrorCode::Conflict,
        ErrorCode::Ambiguous,
        ErrorCode::Unavailable,
        ErrorCode::Upstream,
        ErrorCode::Unsupported,
        ErrorCode::TooLarge,
        ErrorCode::RateLimited,
        ErrorCode::BindingChanged,
        ErrorCode::AuditUnavailable,
        ErrorCode::Internal,
    ];

    /// The `kind` word.
    pub const fn as_str(self) -> &'static str {
        match self {
            ErrorCode::NotFound => "not_found",
            ErrorCode::Conflict => "conflict",
            ErrorCode::Ambiguous => "ambiguous",
            ErrorCode::Unavailable => "unavailable",
            ErrorCode::Upstream => "upstream",
            ErrorCode::Unsupported => "unsupported",
            ErrorCode::TooLarge => "too_large",
            ErrorCode::RateLimited => "rate_limited",
            ErrorCode::BindingChanged => "binding_changed",
            ErrorCode::AuditUnavailable => "audit_unavailable",
            ErrorCode::Internal => "internal",
        }
    }
}

/// What `finish` needs besides the outcome: where a spilled field is stored (spec 16 §6.4, §9.8).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FinishCtx {
    /// The tool name as the client sent it.
    pub tool: String,
    /// The run's workspace.
    pub workspace_id: WorkspaceId,
    /// The run.
    pub run_id: RunId,
    /// The ledger row, `None` for a result without one.
    pub call_id: Option<CallId>,
}

/// A finished result: the stored form plus the images of the live response.
#[derive(Clone, Debug, PartialEq)]
pub struct Finished {
    /// What the ledger stores.
    pub stored: StoredResult,
    /// The re-encoded images of the live response (never stored inline).
    pub images: Vec<ImagePart>,
}

#[cfg(test)]
mod tests {
    use super::*;
    use daromadar_types::SeededIdGen;

    #[test]
    fn code_words() {
        let deny: Vec<_> = DenyCode::ALL.iter().map(|c| c.as_str()).collect();
        assert_eq!(
            deny,
            [
                "guardrail",
                "policy_forbid",
                "no_permit",
                "policy_error",
                "policy_unavailable",
                "budget",
                "audit_integrity",
                "skill_scope",
                "binding_changed",
                "owner",
                "expired",
                "cancelled"
            ]
        );
        let error: Vec<_> = ErrorCode::ALL.iter().map(|c| c.as_str()).collect();
        assert_eq!(
            error,
            [
                "not_found",
                "conflict",
                "ambiguous",
                "unavailable",
                "upstream",
                "unsupported",
                "too_large",
                "rate_limited",
                "binding_changed",
                "audit_unavailable",
                "internal"
            ]
        );
        let ids = SeededIdGen::new(9);
        let approval = PausedBy::Approval {
            call_id: CallId::generate(&ids),
            approval_id: ApprovalId::generate(&ids),
        };
        let question = PausedBy::Question {
            question_id: NotificationId::generate(&ids),
        };
        assert_eq!(
            [
                approval.as_str(),
                question.as_str(),
                PausedBy::VaultSealed.as_str()
            ],
            ["approval", "question", "vault_sealed"]
        );
    }

    #[test]
    fn output_constructor_and_image_debug() {
        let out = ToolOutput::fields(vec![("created", OutNode::Bool(true))]);
        assert_eq!(out.fields.len(), 1);
        assert!(out.images.is_empty() && out.taint.is_empty() && out.turn_effect.is_none());
        assert_eq!(out.artifacts_trust, Trust::Untrusted);
        let image = RawImage {
            media_type: "image/png",
            bytes: vec![0; 3],
        };
        assert_eq!(
            format!("{image:?}"),
            "RawImage { media_type: \"image/png\", len: 3 }"
        );
    }
}
