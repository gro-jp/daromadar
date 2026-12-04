//! Tool calls and questions (spec 08 §4.3): one event per call-ledger transition, named by the target state (spec
//! 12 §5.2), appended by `LedgerStore::transition_call` in the same transaction; questions through spec 13's
//! `NotificationStore`.

use daromadar_types::{
    ApprovalId, ArtifactId, CallId, GrantId, MessageId, NotificationId, TaintSet, ToolClass, TurnId,
};
use serde::{Deserialize, Serialize};

use super::{Evaluation, PayloadRules, Via, rule};
use crate::{AuditError, HexDigest, payload};

/// `tool_call.requested` (ws/tx, `tool_calls` insert). `args` are the normalised arguments after `tijori-core`
/// stream scrubbing (§3.3 rule 4), a JSON object. The emitter passes them whole, with `args_truncated: false` unless
/// it cut them itself: [`crate::AuditEvent::payload_json`] cuts them to [`ARGS_CAP_BYTES`] and sets
/// `args_truncated` ([`ToolCallRequested::with_capped_args`]).
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct ToolCallRequested {
    pub call_id: CallId,
    pub turn_id: TurnId,
    pub tool: String,
    pub tool_class: ToolClass,
    pub call_digest: HexDigest,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub vendor_call_id: Option<String>,
    /// The resource binding as a string, e.g. an origin or a path.
    pub resource_binding: String,
    pub args: serde_json::Value,
    pub args_truncated: bool,
}

/// `args` are at most 8 KiB of canonical bytes (spec 08 §3.3 rule 4), measured after U+0000 is replaced (rule 3);
/// [`ToolCallRequested::with_capped_args`] cuts larger arguments and sets `args_truncated`.
pub const ARGS_CAP_BYTES: usize = 8 * 1024;

impl ToolCallRequested {
    /// This payload with `args` as spec 08 §3.3 stores them: U+0000 replaced by U+FFFD (rule 3) and, when their
    /// canonical encoding is then larger than [`ARGS_CAP_BYTES`], cut to fit by [`payload::cut_to`] (still an
    /// object) with `args_truncated` set to `true` (rule 4). Arguments that fit keep the emitter's `args_truncated`.
    /// [`crate::AuditEvent::payload_json`] calls it before the row's rules run, so a large call is recorded, not
    /// refused.
    ///
    /// Fails with `PayloadNotCanonical("nul key collision")` from [`payload::normalise`]. `args` that are not an
    /// object are not cut, and the row's rule then rejects them.
    pub fn with_capped_args(&self) -> Result<ToolCallRequested, AuditError> {
        let mut capped = self.clone();
        payload::normalise(&mut capped.args)?;
        if capped.args.is_object() && payload::canonical_len(&capped.args) > ARGS_CAP_BYTES {
            capped.args = payload::cut_to(&capped.args, ARGS_CAP_BYTES).ok_or(
                AuditError::PayloadNotCanonical(
                    "tool_call.requested: args over 8 KiB of canonical bytes",
                ),
            )?;
            capped.args_truncated = true;
        }
        Ok(capped)
    }
}

impl PayloadRules for ToolCallRequested {
    fn check(&self) -> Result<(), AuditError> {
        rule(
            self.args.is_object(),
            "tool_call.requested: args is an object",
        )?;
        rule(
            crate::payload::canonical_len(&self.args) <= ARGS_CAP_BYTES,
            "tool_call.requested: args over 8 KiB of canonical bytes",
        )
    }
}

code_enum! {
    /// Spec 12 `DenySource` in snake_case (`tool_call.denied.reason`).
    pub enum DenySource {
        Policy => "policy",
        Approval => "approval",
        PolicyRecheck => "policy_recheck",
        TurnPaused => "turn_paused",
        SkillScope => "skill_scope",
        /// The audit integrity hold of spec 08 §6.4; checked before policy evaluation, so no `evaluation`.
        AuditIntegrity => "audit_integrity",
        AttemptAbandoned => "attempt_abandoned",
        RunCancelled => "run_cancelled",
    }
}

code_enum! {
    /// What an execution re-check found (`tool_call.denied.recheck`; spec 08 §4.3 re-check table).
    pub enum RecheckResult {
        Blocked => "blocked",
        BindingChanged => "binding_changed",
        DigestMismatch => "digest_mismatch",
    }
}

/// `tool_call.denied` (ws/tx, `tool_calls` → `denied`).
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct ToolCallDenied {
    pub call_id: CallId,
    pub reason: DenySource,
    /// Required with `reason = policy`; also with `policy_recheck` when a policy evaluation ran; never otherwise.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub evaluation: Option<Evaluation>,
    /// Only with `reason = policy_recheck`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recheck: Option<RecheckResult>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub approval_id: Option<ApprovalId>,
    /// Owner feedback (§3.3 rule 4, capped at 1 KiB); only with `reason = approval`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub feedback: Option<String>,
}

impl PayloadRules for ToolCallDenied {
    fn check(&self) -> Result<(), AuditError> {
        match self.reason {
            DenySource::Policy => rule(
                self.evaluation.is_some(),
                "tool_call.denied: policy needs evaluation",
            )?,
            DenySource::PolicyRecheck => {}
            _ => rule(
                self.evaluation.is_none(),
                "tool_call.denied: evaluation only with policy or policy_recheck",
            )?,
        }
        rule(
            self.recheck.is_none() || self.reason == DenySource::PolicyRecheck,
            "tool_call.denied: recheck only with policy_recheck",
        )?;
        rule(
            self.feedback.is_none() || self.reason == DenySource::Approval,
            "tool_call.denied: feedback only with approval",
        )
    }
}

/// `tool_call.allowed` (ws/tx, `tool_calls` → `allowed`).
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct ToolCallAllowed {
    pub call_id: CallId,
    /// The step-5 evaluation, or the inline re-check when decided within the inline wait.
    pub evaluation: Evaluation,
    /// Decided within the inline wait.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub approval_id: Option<ApprovalId>,
}

code_enum! {
    /// The state a call moves to `pending_approval` from (`tool_call.pending_approval.from`).
    pub enum PendingFrom {
        Requested => "requested",
        Approved => "approved",
    }
}

code_enum! {
    /// Why a call waits for an approval (`tool_call.pending_approval.reason`).
    pub enum PendingReason {
        InlineWaitElapsed => "inline_wait_elapsed",
        ClientCancelled => "client_cancelled",
        SiblingPaused => "sibling_paused",
        NeedsNewApproval => "needs_new_approval",
        /// The attempt's gate closed during the inline wait (spec 12 §7.2); only with `from = requested`.
        AttemptEnded => "attempt_ended",
    }
}

/// `tool_call.pending_approval` (ws/tx, `tool_calls` → `pending_approval`).
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct ToolCallPendingApproval {
    pub call_id: CallId,
    /// For `from = approved`: the new approval.
    pub approval_id: ApprovalId,
    pub from: PendingFrom,
    pub reason: PendingReason,
    /// Only with `needs_new_approval`: the re-check that raised the new obligations.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub evaluation: Option<Evaluation>,
    /// Exactly when `from = approved`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub previous_approval_id: Option<ApprovalId>,
}

impl PayloadRules for ToolCallPendingApproval {
    fn check(&self) -> Result<(), AuditError> {
        rule(
            self.previous_approval_id.is_some() == (self.from == PendingFrom::Approved),
            "tool_call.pending_approval: previous_approval_id exactly with from approved",
        )?;
        rule(
            self.reason != PendingReason::AttemptEnded || self.from == PendingFrom::Requested,
            "tool_call.pending_approval: attempt_ended only with from requested",
        )?;
        rule(
            self.evaluation.is_none() || self.reason == PendingReason::NeedsNewApproval,
            "tool_call.pending_approval: evaluation only with needs_new_approval",
        )
    }
}

/// `tool_call.approved` (ws/tx, `settle_approval`). No `evaluation`: settling runs no policy evaluation.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct ToolCallApproved {
    pub call_id: CallId,
    pub approval_id: ApprovalId,
}

code_enum! {
    /// Spec 12 `RejectSource` (`tool_call.rejected.reason`): only the owner rejects.
    pub enum RejectSource {
        Owner => "owner",
    }
}

/// `tool_call.rejected` (ws/tx, `settle_approval`).
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct ToolCallRejected {
    pub call_id: CallId,
    pub approval_id: ApprovalId,
    pub reason: RejectSource,
}

/// `tool_call.expired` (ws/tx, `tool_calls` → `expired`).
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct ToolCallExpired {
    pub call_id: CallId,
    pub approval_id: ApprovalId,
}

/// `tool_call.cancelled` (ws/tx, `tool_calls` → `cancelled`).
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct ToolCallCancelled {
    pub call_id: CallId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub approval_id: Option<ApprovalId>,
}

/// `tool_call.executing` (ws/tx, committed before the effect). `tool_class` comes from the ledger row; the
/// appender reads it for the integrity hold (§6.4 rule 3).
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct ToolCallExecuting {
    pub call_id: CallId,
    pub tool_class: ToolClass,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub approval_id: Option<ApprovalId>,
    pub consumed_grant_ids: Vec<GrantId>,
    /// The `Proceed` re-check of an approved intent in `exec:{id}`; absent on the dispatcher path.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub evaluation: Option<Evaluation>,
}

/// `tool_call.done` (ws/tx, `tool_calls` → `done`).
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct ToolCallDone {
    pub call_id: CallId,
    pub is_error: bool,
    pub result_digest: HexDigest,
    pub result_chars: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub artifact_id: Option<ArtifactId>,
    pub exec_ms: u64,
    pub taint_after: TaintSet,
    /// `vault://` handles the call used, never values.
    pub vault_handles: Vec<String>,
}

code_enum! {
    /// Spec 12 `CallFailKind` in snake_case (`tool_call.failed.error_class`).
    pub enum CallFailKind {
        Handler => "handler",
        Timeout => "timeout",
        ClientCancelled => "client_cancelled",
        Interrupted => "interrupted",
        InterruptedIdempotent => "interrupted_idempotent",
        VaultSealed => "vault_sealed",
        BindingChanged => "binding_changed",
        ReevalBlocked => "reeval_blocked",
    }
}

code_enum! {
    /// The step that blocked an execution (`tool_call.failed.blocked_by`; spec 08 §4.3 table).
    pub enum BlockedBy {
        Policy => "policy",
        ControlMac => "control_mac",
        AuditIntegrity => "audit_integrity",
        GrantUnavailable => "grant_unavailable",
    }
}

/// `tool_call.failed` (ws/tx, `tool_calls` → `failed`).
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct ToolCallFailed {
    pub call_id: CallId,
    pub error_class: CallFailKind,
    /// Spec 16 `ToolErrorKind` in snake_case; only with `error_class = handler`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_error: Option<String>,
    /// Exactly with `error_class = reeval_blocked`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub blocked_by: Option<BlockedBy>,
    /// Exactly with `blocked_by = policy`: the re-check.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub evaluation: Option<Evaluation>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub result_digest: Option<HexDigest>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exec_ms: Option<u64>,
    pub taint_after: TaintSet,
    pub vault_handles: Vec<String>,
}

impl PayloadRules for ToolCallFailed {
    fn check(&self) -> Result<(), AuditError> {
        rule(
            self.tool_error.is_none() || self.error_class == CallFailKind::Handler,
            "tool_call.failed: tool_error only with handler",
        )?;
        rule(
            self.blocked_by.is_some() == (self.error_class == CallFailKind::ReevalBlocked),
            "tool_call.failed: blocked_by exactly with reeval_blocked",
        )?;
        rule(
            self.evaluation.is_some() == (self.blocked_by == Some(BlockedBy::Policy)),
            "tool_call.failed: evaluation exactly with blocked_by policy",
        )
    }
}

/// `tool_call.indeterminate` (ws/tx, `tool_calls` → `indeterminate`).
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct ToolCallIndeterminate {
    pub call_id: CallId,
    pub detected_in_attempt: u16,
}

/// `tool_call.annotated` (ws/tx, `annotate_call`). `annotation` is the spec 12 `OwnerAnnotation` kind.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct ToolCallAnnotated {
    pub call_id: CallId,
    pub annotation: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note_digest: Option<HexDigest>,
}

/// `question.asked` (ws/tx, `NotificationStore::record_question`). `notification_id` is the question id; `call_id`
/// the `ask_user` call. The question text is never stored here, only its digest.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct QuestionAsked {
    pub notification_id: NotificationId,
    pub call_id: CallId,
    pub turn_id: TurnId,
    pub text_digest: HexDigest,
    pub options: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub deadline_ms: Option<i64>,
}

/// `question.answered` (ws/tx, `NotificationStore::answer_question`).
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct QuestionAnswered {
    pub notification_id: NotificationId,
    pub call_id: CallId,
    pub message_id: MessageId,
    pub via: Via,
    pub answer_digest: HexDigest,
}

/// `question.expired` (ws/tx, `QuestionSettlement::Expired`).
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct QuestionExpired {
    pub notification_id: NotificationId,
    pub call_id: CallId,
    pub deadline_ms: i64,
}

code_enum! {
    /// Why an open question closed unanswered (`question.cancelled.reason_code`).
    pub enum QuestionCancelReason {
        RunCancelled => "run_cancelled",
        RunFinished => "run_finished",
    }
}

/// `question.cancelled` (ws/tx, `QuestionSettlement::Cancelled`).
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct QuestionCancelled {
    pub notification_id: NotificationId,
    pub call_id: CallId,
    pub reason_code: QuestionCancelReason,
}

no_conditional_rules!(
    ToolCallAllowed,
    ToolCallApproved,
    ToolCallRejected,
    ToolCallExpired,
    ToolCallCancelled,
    ToolCallExecuting,
    ToolCallDone,
    ToolCallIndeterminate,
    ToolCallAnnotated,
    QuestionAsked,
    QuestionAnswered,
    QuestionExpired,
    QuestionCancelled,
);
