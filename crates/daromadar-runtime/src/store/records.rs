//! Record structs: one field per column of their spec 13 table, same names (spec 13 §12 record rule: NULL →
//! `Option`, `bytea(32)` → `[u8; 32]`, `text` enums → Rust enums, `jsonb` → `serde_json::Value`, `text[]` →
//! `Vec<String>`, `integer` bit sets → `TaintSet`, trace columns → `TraceId` / `SpanId`), and the outcome types that
//! the store methods return.
//!
//! A record that a lookup returns joined with `actors.role` carries that `role` as one extra field (spec 13 §13:
//! the store returns the stored `auth_mac` and the joined role verbatim; the daemon's `AuthStore` verifies them).

use std::collections::BTreeSet;
use std::fmt;

use daromadar_policy::{ApprovalKind, ApprovalState, RunPolicyState};
use daromadar_types::dispatch::TurnBinding;
use daromadar_types::trace::{SpanId, TraceId};
use daromadar_types::usage::UsageSource;
use daromadar_types::{
    ActorId, ApiTokenId, ApprovalId, ArtifactId, CallId, CredentialId, EpochMs, GrantId, MessageId,
    NotificationId, PolicyVersionId, ProviderId, RunId, ScheduleId, SessionId, SkillId, TaintSet,
    ToolClass, TriggerOrigin, TrustLevel, TurnId, WorkspaceId,
};
use serde_json::Value;

use crate::ledger::{CallFailKind, CallState, DenySource, RejectSource};
use crate::store::enums::{
    ActorKind, ActorRole, ApiTokenKind, ArtifactSensitivity, AttemptOutcome, AttemptState,
    BlockedReason, CredentialKind, DecidedVia, DecisionKind, ExecutingFrom, FailKind, LedgerOrigin,
    MessageKind, MessageRole, NotificationKind, NotificationTrust, PauseReason, ReadState,
    ResponseState, RunStatus, SessionMode, Severity, VerdictKind,
};
use crate::store::error::Sha256;
use crate::store::inputs::{RecheckBasis, WaitRef};

/// `daromadar.workspaces`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WorkspaceRecord {
    pub workspace_id: WorkspaceId,
    pub slug: String,
    pub display_name: String,
    /// IANA zone name.
    pub time_zone: String,
    pub created_at_ms: EpochMs,
    pub archived_at_ms: Option<EpochMs>,
}

/// `daromadar.actors`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ActorRecord {
    pub actor_id: ActorId,
    pub workspace_id: WorkspaceId,
    pub kind: ActorKind,
    pub role: ActorRole,
    pub handle: String,
    pub display_name: String,
    pub created_at_ms: EpochMs,
    pub disabled_at_ms: Option<EpochMs>,
}

impl ActorRecord {
    /// The enabled human owner: the only actor that decides approvals and answers questions (INV-08; spec 13's
    /// `is_owner_actor`).
    pub fn is_enabled_owner(&self) -> bool {
        self.kind == ActorKind::Human
            && self.role == ActorRole::Owner
            && self.disabled_at_ms.is_none()
    }
}

/// `daromadar.console_credentials`, with the actor's joined `role`. `Debug` hides the password hash.
#[derive(Clone, PartialEq, Eq)]
pub struct CredentialRecord {
    pub credential_id: CredentialId,
    pub workspace_id: WorkspaceId,
    pub actor_id: ActorId,
    pub kind: CredentialKind,
    pub login_name: String,
    /// The Argon2id PHC string (spec 09 `password_phc`).
    pub phc: String,
    pub created_at_ms: EpochMs,
    pub updated_at_ms: EpochMs,
    pub failed_attempts: u32,
    pub locked_until_ms: Option<EpochMs>,
    /// Spec 13 §6.11, under `K_auth`; verified by the daemon, never by the store.
    pub auth_mac: Sha256,
    /// `actors.role` of `actor_id` (joined).
    pub role: ActorRole,
}

impl fmt::Debug for CredentialRecord {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CredentialRecord")
            .field("credential_id", &self.credential_id)
            .field("workspace_id", &self.workspace_id)
            .field("actor_id", &self.actor_id)
            .field("kind", &self.kind)
            .field("login_name", &self.login_name)
            .field("phc", &"<redacted>")
            .field("failed_attempts", &self.failed_attempts)
            .field("locked_until_ms", &self.locked_until_ms)
            .field("role", &self.role)
            .finish_non_exhaustive()
    }
}

/// `daromadar.console_sessions`, with the actor's joined `role`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SessionRecord {
    pub session_id: SessionId,
    pub workspace_id: WorkspaceId,
    pub actor_id: ActorId,
    /// SHA-256 of the cookie value; the value itself is never stored.
    pub token_hash: Sha256,
    pub created_at_ms: EpochMs,
    pub last_seen_at_ms: EpochMs,
    pub idle_expires_at_ms: EpochMs,
    pub expires_at_ms: EpochMs,
    pub reauth_at_ms: Option<EpochMs>,
    pub revoked_at_ms: Option<EpochMs>,
    pub user_agent: Option<String>,
    pub auth_mac: Sha256,
    /// `actors.role` of `actor_id` (joined).
    pub role: ActorRole,
}

/// `daromadar.api_tokens`, with the actor's joined `role`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ApiTokenRecord {
    pub token_id: ApiTokenId,
    pub workspace_id: WorkspaceId,
    pub actor_id: ActorId,
    pub kind: ApiTokenKind,
    pub name: String,
    /// SHA-256 of the bearer; the bearer itself is never stored.
    pub token_hash: Sha256,
    pub display_prefix: String,
    pub scopes: Vec<String>,
    pub created_at_ms: EpochMs,
    pub last_used_at_ms: Option<EpochMs>,
    pub expires_at_ms: Option<EpochMs>,
    pub revoked_at_ms: Option<EpochMs>,
    pub auth_mac: Sha256,
    /// `actors.role` of `actor_id` (joined).
    pub role: ActorRole,
}

/// What `bootstrap_workspace` created.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WorkspaceBundle {
    pub workspace: WorkspaceRecord,
    /// The human owner actor (handle `owner`).
    pub owner: ActorRecord,
    /// The daemon actor (handle `daemon`).
    pub daemon: ActorRecord,
    /// The owner's console credential, when the input carried one (`m7-console`; M2's `init` sets none).
    pub credential: Option<CredentialRecord>,
}

/// `daromadar.runs`.
#[derive(Clone, Debug, PartialEq)]
pub struct RunRecord {
    pub run_id: RunId,
    pub workspace_id: WorkspaceId,
    pub actor_id: ActorId,
    pub parent_run_id: Option<RunId>,
    pub trigger_origin: TriggerOrigin,
    pub schedule_id: Option<ScheduleId>,
    pub skill_id: Option<SkillId>,
    pub client_request_id: Option<String>,
    pub title: String,
    pub routing_role: String,
    pub workflow_name: String,
    pub workflow_version: u32,
    pub policy_version_id: PolicyVersionId,
    /// B0 rules pinned for the run (spec 12 §11.1).
    pub rules_digest: Option<Sha256>,
    pub status: RunStatus,
    pub status_detail: Value,
    pub wait_key: Option<String>,
    pub wait_deadline_ms: Option<EpochMs>,
    pub blocked_reason: Option<BlockedReason>,
    pub fail_kind: Option<FailKind>,
    pub taint: TaintSet,
    pub tainted_at_ms: Option<EpochMs>,
    pub trusted_origins: Vec<String>,
    pub workspace_origins: Vec<String>,
    pub budget_limits: Value,
    pub tokens_used: u64,
    pub turns_used: u32,
    pub consecutive_tool_errors: u32,
    pub consecutive_unknown_usage: u32,
    pub usage_incomplete: bool,
    pub last_message_seq: u64,
    pub last_change_seq: u64,
    pub current_provider_id: Option<ProviderId>,
    /// Canonical JSON of spec 05's `VendorSessionRef`; written only by `end_turn` (spec 12 §13).
    pub vendor_session: Option<Value>,
    pub trace_id: Option<TraceId>,
    pub created_at_ms: EpochMs,
    pub engine_started_at_ms: Option<EpochMs>,
    pub started_at_ms: Option<EpochMs>,
    pub updated_at_ms: EpochMs,
    pub cancel_requested_at_ms: Option<EpochMs>,
    pub engine_cancelled_at_ms: Option<EpochMs>,
    pub finished_at_ms: Option<EpochMs>,
}

impl RunRecord {
    /// The awaited promise or timer name, exactly as stored (spec 12 §3.1); `None` unless the status is waiting.
    pub fn wait(&self) -> Option<WaitRef> {
        self.wait_key.as_ref().map(|key| WaitRef {
            key: key.clone(),
            deadline_ms: self.wait_deadline_ms,
        })
    }

    /// The facts spec 07 reads before each evaluation (spec 13 §8 `RunPolicyState` query).
    pub fn policy_state(&self) -> RunPolicyState {
        RunPolicyState {
            trigger_origin: self.trigger_origin,
            taint: self.taint,
            tainted_at_ms: self.tainted_at_ms,
            trusted_origins: self
                .trusted_origins
                .iter()
                .cloned()
                .collect::<BTreeSet<_>>(),
            workspace_origins: self
                .workspace_origins
                .iter()
                .cloned()
                .collect::<BTreeSet<_>>(),
        }
    }

    /// The compare-and-retry basis of an evaluation over this row (spec 13 §12, spec 12 §7.5 step 4). Both origin
    /// sets only grow, so their lengths serve as versions.
    pub fn recheck_basis(&self, discharged_grant_ids: Vec<GrantId>) -> RecheckBasis {
        RecheckBasis {
            run_taint: self.taint,
            tainted_at_ms: self.tainted_at_ms,
            trusted_origins_len: u32::try_from(self.trusted_origins.len()).unwrap_or(u32::MAX),
            workspace_origins_len: u32::try_from(self.workspace_origins.len()).unwrap_or(u32::MAX),
            discharged_grant_ids,
        }
    }
}

/// The run's taint after a change (`add_run_taint`).
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct TaintState {
    pub taint: TaintSet,
    pub tainted_at_ms: Option<EpochMs>,
}

/// What `request_cancel` closed in its transaction (spec 12 §16 step 1).
#[derive(Clone, Debug, PartialEq)]
pub struct CancelEffects {
    /// The run row after the commit (status `cancelled`).
    pub run: RunRecord,
    /// Approvals moved `pending → cancelled`.
    pub cancelled_approvals: Vec<ApprovalId>,
    /// Calls the transaction closed (`pending_approval` / `approved` → `cancelled`, `requested` →
    /// `denied(run_cancelled)`, `allowed` → `failed(interrupted)`).
    pub closed_calls: Vec<CallId>,
    /// Questions moved `open → cancelled`.
    pub cancelled_questions: Vec<NotificationId>,
}

/// `daromadar.turns`: one row per turn attempt.
#[derive(Clone, Debug, PartialEq)]
pub struct TurnRecord {
    pub turn_id: TurnId,
    pub workspace_id: WorkspaceId,
    pub run_id: RunId,
    pub turn_no: u32,
    pub attempt: u32,
    pub provider_id: ProviderId,
    pub model: Option<String>,
    pub state: AttemptState,
    pub pause_reason: Option<PauseReason>,
    pub session_mode: SessionMode,
    pub provider_pid: Option<u32>,
    pub outcome: Option<AttemptOutcome>,
    pub outcome_detail: Value,
    pub end_kind: Option<String>,
    /// Canonical serde of the `TurnStep` that `turn:{n}` returns (spec 12 §4.2 step 10).
    pub step_result: Option<Value>,
    /// SHA-256 of the per-attempt MCP bearer; the bearer itself is never stored.
    pub mcp_token_hash: Option<Sha256>,
    pub mcp_token_expires_at_ms: Option<EpochMs>,
    pub mcp_token_revoked_at_ms: Option<EpochMs>,
    pub stop_violation: bool,
    pub stop_refusal: bool,
    pub vendor_session_id: Option<String>,
    pub input_digest: Sha256,
    pub context_manifest: Value,
    pub skill_id: Option<SkillId>,
    pub last_call_seq: u32,
    pub change_seq: u64,
    pub input_tokens: Option<u64>,
    pub cache_read_input_tokens: Option<u64>,
    pub cache_write_input_tokens: Option<u64>,
    pub output_tokens: Option<u64>,
    pub reasoning_output_tokens: Option<u64>,
    pub usage_source: UsageSource,
    pub usage_field_sources: Value,
    pub usage_raw: Option<Value>,
    pub cost_estimate_usd_micros: Option<u64>,
    pub compacted: bool,
    pub exit_code: Option<i32>,
    pub ttft_ms: Option<u64>,
    pub latency_ms: Option<u64>,
    pub trace_id: Option<TraceId>,
    pub span_id: Option<SpanId>,
    pub started_at_ms: EpochMs,
    pub running_at_ms: Option<EpochMs>,
    pub paused_at_ms: Option<EpochMs>,
    pub ended_at_ms: Option<EpochMs>,
}

/// The row of spec 13 §8's `turn_by_mcp_token` query.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TurnAuth {
    pub workspace_id: WorkspaceId,
    /// `runs.actor_id`: the workspace owner (spec 12 D-39).
    pub actor_id: ActorId,
    pub run_id: RunId,
    pub turn_id: TurnId,
    pub turn_no: u32,
    pub attempt: u32,
    /// `turns.provider_id`.
    pub provider: ProviderId,
    /// Starting, running or paused.
    pub state: AttemptState,
    pub skill_id: Option<SkillId>,
    /// `turns.mcp_token_expires_at_ms` (store clock).
    pub expires_at_ms: EpochMs,
    pub trigger_origin: TriggerOrigin,
    pub run_status: RunStatus,
    /// `runs.taint` at lookup time.
    pub run_taint: TaintSet,
}

impl TurnAuth {
    /// Spec 16 §4.2's `TurnBinding`, from which the runtime's `TurnCredentials` builds `AuthenticatedTurn`.
    pub fn binding(&self) -> TurnBinding {
        TurnBinding {
            workspace_id: self.workspace_id,
            actor_id: self.actor_id,
            run_id: self.run_id,
            turn_id: self.turn_id,
            turn_no: self.turn_no,
            attempt: self.attempt,
            provider: self.provider.clone(),
        }
    }
}

/// What a recovery transaction repaired (`abandon_turn`, `repair_orphan_executing`). Empty when nothing was written.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct AbandonReport {
    /// The calls the transaction moved, in their new state.
    pub repaired: Vec<CallRecord>,
    /// The approvals of `requested` calls it cancelled.
    pub cancelled_approvals: Vec<ApprovalId>,
    /// `true` when a `stop_violation` made the provider `uncertified` in this transaction (spec 12 §10.1 step 1).
    pub provider_uncertified: bool,
}

/// `daromadar.messages`.
#[derive(Clone, Debug, PartialEq)]
pub struct MessageRecord {
    pub workspace_id: WorkspaceId,
    pub run_id: RunId,
    pub seq: u64,
    pub message_id: MessageId,
    pub turn_no: Option<u32>,
    pub turn_id: Option<TurnId>,
    pub call_id: Option<CallId>,
    pub kind: MessageKind,
    pub role: MessageRole,
    pub trust: TrustLevel,
    pub taint: TaintSet,
    pub content: Value,
    /// SHA-256 of the original content; kept through redactions.
    pub content_digest: Sha256,
    pub artifact_id: Option<ArtifactId>,
    pub provider_id: Option<ProviderId>,
    pub is_final: bool,
    pub covers_from_turn: Option<u32>,
    pub covers_to_turn: Option<u32>,
    pub provider_visible: bool,
    pub created_at_ms: EpochMs,
    pub redacted_at_ms: Option<EpochMs>,
    pub redaction_reason: Option<String>,
    pub redaction_no: u32,
}

impl MessageRecord {
    /// The reference of this row.
    pub fn message_ref(&self) -> MessageRef {
        MessageRef {
            run_id: self.run_id,
            seq: self.seq,
            message_id: self.message_id,
        }
    }
}

/// A transcript row by key.
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
pub struct MessageRef {
    pub run_id: RunId,
    /// `messages.seq` (gapless per run).
    pub seq: u64,
    pub message_id: MessageId,
}

/// `daromadar.tool_calls`: one ledger row.
#[derive(Clone, Debug, PartialEq)]
pub struct CallRecord {
    pub call_id: CallId,
    pub workspace_id: WorkspaceId,
    pub run_id: RunId,
    pub turn_id: TurnId,
    pub turn_no: u32,
    pub attempt: u32,
    pub call_seq: u32,
    pub change_seq: u64,
    pub vendor_call_id: Option<String>,
    pub origin: LedgerOrigin,
    pub tool_name: String,
    pub tool_class: ToolClass,
    pub cedar_action: String,
    /// Normalised arguments (spec 16), scrubbed, redactable.
    pub args: Value,
    pub resource_binding: Value,
    pub call_digest: Sha256,
    pub state: CallState,
    pub deny_source: Option<DenySource>,
    pub deny_reason: Option<String>,
    pub reject_source: Option<RejectSource>,
    pub fail_kind: Option<CallFailKind>,
    pub reason_text: Option<String>,
    pub approval_id: Option<ApprovalId>,
    pub verdict: Option<VerdictKind>,
    pub obligations: Value,
    pub determining_policy_ids: Vec<String>,
    pub policy_version_id: Option<PolicyVersionId>,
    pub taint_at_request: TaintSet,
    pub taint_added: TaintSet,
    /// Scrubbed result content (stored form of spec 16 §7.4), redactable.
    pub result: Option<Value>,
    pub result_artifact_id: Option<ArtifactId>,
    pub result_trust: Option<TrustLevel>,
    pub is_error: Option<bool>,
    pub execution_ms: Option<u64>,
    pub receipt_required: bool,
    pub receipt_turn_no: Option<u32>,
    pub owner_annotation: Option<Value>,
    pub owner_annotated_at_ms: Option<EpochMs>,
    pub requested_at_ms: EpochMs,
    pub decided_at_ms: Option<EpochMs>,
    pub executing_at_ms: Option<EpochMs>,
    pub executing_from: Option<ExecutingFrom>,
    pub finished_at_ms: Option<EpochMs>,
    pub redacted_at_ms: Option<EpochMs>,
    pub redaction_no: u32,
    pub trace_id: Option<TraceId>,
    pub span_id: Option<SpanId>,
}

/// The result of `insert_call` (spec 13 §12).
#[derive(Clone, Debug, PartialEq)]
pub enum CallInsert {
    /// The row was inserted `requested`; `attempt_state` is the attempt's state for the paused check (step 4).
    Inserted {
        call: CallRecord,
        attempt_state: AttemptState,
    },
    /// A row of this attempt has the same `vendor_call_id`; nothing was written.
    Duplicate { call: CallRecord },
}

/// A turn or call row with its `change_seq` (spec 13 §9.5).
#[derive(Clone, Debug, PartialEq)]
pub enum RunChange {
    Turn(TurnRecord),
    Call(CallRecord),
}

impl RunChange {
    /// The row version.
    pub fn change_seq(&self) -> u64 {
        match self {
            RunChange::Turn(t) => t.change_seq,
            RunChange::Call(c) => c.change_seq,
        }
    }
}

/// `daromadar.approvals`.
#[derive(Clone, Debug, PartialEq)]
pub struct ApprovalRecord {
    pub approval_id: ApprovalId,
    pub workspace_id: WorkspaceId,
    pub run_id: RunId,
    pub kind: ApprovalKind,
    pub turn_id: Option<TurnId>,
    pub call_id: Option<CallId>,
    pub call_digest: Option<Sha256>,
    pub egress_origin: Option<String>,
    pub egress_attempts: u32,
    pub budget_threshold: Option<u64>,
    pub obligations: Value,
    /// The scrubbed `ApprovalSummary` (spec 07 §13.2).
    pub card: Value,
    pub policy_version_id: PolicyVersionId,
    /// `approval:<approval_id>` for kinds `tool` and `budget`.
    pub promise_name: Option<String>,
    pub state: ApprovalState,
    pub decision: Option<DecisionKind>,
    pub feedback: Option<String>,
    pub decided_by_actor_id: Option<ActorId>,
    pub decided_via: Option<DecidedVia>,
    pub close_reason: Option<String>,
    /// For a decision: `DecideApproval.now`, field 11 of the §6.10 digest (never the store clock).
    pub settled_at_ms: Option<EpochMs>,
    /// Store clock (spec 13 §2).
    pub deadline_ms: EpochMs,
    pub inline_wait_ms: u64,
    pub tribunal_advisory: Option<Value>,
    pub created_at_ms: EpochMs,
    pub promise_resolved_at_ms: Option<EpochMs>,
    /// Spec 13 §6.10 approval-decision MAC, Allow* decisions only; returned unchanged for the runtime to verify.
    pub control_mac: Option<Sha256>,
}

/// The result of `decide_approval` (spec 13 §12).
#[derive(Clone, Debug, PartialEq)]
pub enum DecideOutcome {
    /// The decision was stored, with the grants it created.
    Applied {
        approval: ApprovalRecord,
        grants: Vec<GrantId>,
    },
    /// An identical retry: the first decision's receipt.
    AlreadyApplied { approval: ApprovalRecord },
    /// A different decision is already stored.
    Conflict { approval: ApprovalRecord },
    /// The store clock passed the deadline; the approval is settled as expired.
    Expired { approval: ApprovalRecord },
}

/// The result of `park_call_for_approval` (spec 13 §12).
#[derive(Clone, Debug, PartialEq)]
#[allow(
    clippy::large_enum_variant,
    reason = "spec 13 §12's shape; returned once per call, never stored"
)]
pub enum ParkOutcome {
    /// The call is `pending_approval` and the attempt paused.
    Parked { call: CallRecord, turn: TurnRecord },
    /// The approval was settled first; nothing was written.
    AlreadyDecided { approval: ApprovalRecord },
}

/// The result of `settle_approval` (spec 13 §12).
#[derive(Clone, Debug, PartialEq)]
#[allow(
    clippy::large_enum_variant,
    reason = "spec 13 §12's shape; returned once per call, never stored"
)]
pub enum SettleOutcome {
    /// The ledger row moved according to the approval row.
    Settled {
        approval: ApprovalRecord,
        call: Option<CallRecord>,
    },
    /// `Expire` lost to a decision committed in time.
    DecidedFirst { approval: ApprovalRecord },
}

/// `daromadar.notifications` (questions included).
#[derive(Clone, Debug, PartialEq)]
pub struct NotificationRecord {
    pub notification_id: NotificationId,
    pub workspace_id: WorkspaceId,
    pub recipient_actor_id: ActorId,
    pub run_id: Option<RunId>,
    pub kind: NotificationKind,
    pub severity: Severity,
    pub trust: NotificationTrust,
    pub source_taint: TaintSet,
    pub title: String,
    pub body: String,
    pub options: Vec<String>,
    pub r#ref: Value,
    pub source_call_id: Option<CallId>,
    pub read_state: ReadState,
    pub response_state: Option<ResponseState>,
    pub response_message_seq: Option<u64>,
    pub responded_by_actor_id: Option<ActorId>,
    /// Store clock; `None` = no expiry.
    pub deadline_ms: Option<EpochMs>,
    pub promise_resolved_at_ms: Option<EpochMs>,
    pub created_at_ms: EpochMs,
    pub read_at_ms: Option<EpochMs>,
    pub responded_at_ms: Option<EpochMs>,
    pub redacted_at_ms: Option<EpochMs>,
    pub redaction_reason: Option<String>,
    pub redaction_no: u32,
}

/// The result of `record_question` (spec 13 §12).
#[derive(Clone, Debug, PartialEq)]
pub enum QuestionInsert {
    /// The question, its message, the pause and the call's `done` were committed.
    Created(NotificationRecord),
    /// A question of this source call exists (a replay); nothing was written.
    Existing(NotificationRecord),
    /// Another question of the same `(run_id, turn_no)` exists; nothing was written.
    TurnHasQuestion(NotificationId),
}

/// The result of `answer_question` (spec 13 §12).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AnswerOutcome {
    /// The answer was stored.
    Answered { message: MessageRef },
    /// The question was answered before; the first answer.
    AlreadyAnswered { message: MessageRef },
    /// The question is not open (its `response_state`), or its run is terminal (the run's status); nothing written.
    Closed { state: String },
}

/// `daromadar.artifacts`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ArtifactRecord {
    pub artifact_id: ArtifactId,
    pub workspace_id: WorkspaceId,
    pub run_id: Option<RunId>,
    pub source_call_id: Option<CallId>,
    pub sha256: Sha256,
    pub size_bytes: u64,
    pub mime: String,
    /// `<hex of sha256[0]>/<hex of sha256>`, relative to `<data>/artifacts/`.
    pub path: String,
    pub sensitivity: ArtifactSensitivity,
    pub taint: TaintSet,
    pub label: Option<String>,
    pub created_at_ms: EpochMs,
    pub expires_at_ms: Option<EpochMs>,
    pub deleted_at_ms: Option<EpochMs>,
}

/// The path of an artifact file under `<data>/artifacts/` (spec 13 §6.3's `artifacts.path` `CHECK`).
pub fn artifact_path(sha256: &Sha256) -> String {
    let hex: String = sha256.iter().map(|b| format!("{b:02x}")).collect();
    format!("{}/{hex}", &hex[..2])
}

/// One row of `daromadar._migrations` (spec 13 §3.2), for `MaintenanceStore::schema_status`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SchemaStatusRow {
    pub version: i32,
    pub name: String,
    /// SHA-256 of the file bytes with CRLF turned into LF.
    pub checksum: Sha256,
    pub applied_at_ms: EpochMs,
    pub execution_ms: u64,
    /// `CARGO_PKG_VERSION` of the `daromadar-store-pg` that applied it.
    pub binary_version: String,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::fixtures::{self, run_id, turn_id, uuid};

    #[test]
    fn run_record_views() {
        let run = fixtures::run(run_id(1));
        assert_eq!(run.wait(), Some(WaitRef::new("resume:3")));
        let state = run.policy_state();
        assert!(state.unattended());
        assert_eq!(state.taint, TaintSet::WEB);
        assert_eq!(state.trusted_origins.len(), 2);
        let basis = run.recheck_basis(vec![GrantId::from_uuid(uuid(7))]);
        assert_eq!(
            (basis.trusted_origins_len, basis.workspace_origins_len),
            (2, 0)
        );
        assert_eq!(basis.tainted_at_ms, Some(5));
        assert_eq!(basis.discharged_grant_ids.len(), 1);
        let mut running = run;
        running.wait_key = None;
        assert_eq!(running.wait(), None);
    }

    #[test]
    fn turn_auth_binding() {
        let auth = TurnAuth {
            workspace_id: fixtures::workspace(),
            actor_id: ActorId::from_uuid(uuid(2)),
            run_id: run_id(3),
            turn_id: turn_id(4),
            turn_no: 2,
            attempt: 3,
            provider: ProviderId::claude(),
            state: AttemptState::Starting,
            skill_id: None,
            expires_at_ms: 10,
            trigger_origin: TriggerOrigin::Interactive,
            run_status: RunStatus::Running,
            run_taint: TaintSet::EMPTY,
        };
        let b = auth.binding();
        assert_eq!(
            (b.workspace_id, b.actor_id),
            (auth.workspace_id, auth.actor_id)
        );
        assert_eq!((b.run_id, b.turn_id), (auth.run_id, auth.turn_id));
        assert_eq!((b.turn_no, b.attempt), (2, 3));
        assert_eq!(b.provider, ProviderId::claude());
    }

    #[test]
    fn credential_debug_hides_the_hash() {
        let rec = CredentialRecord {
            credential_id: CredentialId::from_uuid(uuid(1)),
            workspace_id: fixtures::workspace(),
            actor_id: ActorId::from_uuid(uuid(3)),
            kind: CredentialKind::Password,
            login_name: "owner".into(),
            phc: "$argon2id$v=19$m=65536,t=3,p=1$c2FsdA$aGFzaA".into(),
            created_at_ms: 1,
            updated_at_ms: 1,
            failed_attempts: 0,
            locked_until_ms: None,
            auth_mac: [7; 32],
            role: ActorRole::Owner,
        };
        let text = format!("{rec:?}");
        assert!(!text.contains("argon2id"), "{text}");
        assert!(text.contains("<redacted>"));
    }

    #[test]
    fn owner_check_and_paths() {
        let mut actor = ActorRecord {
            actor_id: ActorId::from_uuid(uuid(1)),
            workspace_id: fixtures::workspace(),
            kind: ActorKind::Human,
            role: ActorRole::Owner,
            handle: "owner".into(),
            display_name: "Owner".into(),
            created_at_ms: 1,
            disabled_at_ms: None,
        };
        assert!(actor.is_enabled_owner());
        actor.disabled_at_ms = Some(2);
        assert!(!actor.is_enabled_owner());
        actor.disabled_at_ms = None;
        actor.kind = ActorKind::Daemon;
        actor.role = ActorRole::Daemon;
        assert!(!actor.is_enabled_owner());
        let mut sha = [0u8; 32];
        sha[0] = 0xab;
        sha[31] = 0x01;
        let path = artifact_path(&sha);
        assert_eq!(path.len(), 2 + 1 + 64);
        assert!(path.starts_with("ab/ab00") && path.ends_with("01"));
    }

    #[test]
    fn message_ref_and_change_seq() {
        let msg = fixtures::message(run_id(2), 4);
        let r = msg.message_ref();
        assert_eq!(
            (r.run_id, r.seq, r.message_id),
            (msg.run_id, 4, msg.message_id)
        );
        let mut turn = fixtures::turn(run_id(2), turn_id(5), 1, 1);
        turn.change_seq = 9;
        assert_eq!(RunChange::Turn(turn).change_seq(), 9);
        let mut call = fixtures::call(CallId::from_uuid(uuid(6)), run_id(2), turn_id(5), None);
        call.change_seq = 11;
        assert_eq!(RunChange::Call(call).change_seq(), 11);
    }
}
