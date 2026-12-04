//! Input structs of the store methods (spec 13 §12; spec 12 §3.3, §4.2, §7, §8.1).
//!
//! Where spec 13 gives a struct (`RunStatusChange`, `WaitRef`, `CallTransition`, `PolicyStamp`, `VolumeTaint`,
//! `RecheckBasis`, `DecideApproval`, `Settlement`, `QuestionSettlement`), it is reproduced here field for field.
//! The others carry the columns their method inserts and what the method cannot read itself; values the store
//! derives under its own lock (attempt numbers, `seq`, `call_seq`, `change_seq`, deadlines from `db_now`, trust and
//! taint read from `runs.taint`) are not inputs.

use std::fmt;

use daromadar_policy::Decision;
use daromadar_providers::VendorSessionRef;
use daromadar_types::dispatch::TokenHash;
use daromadar_types::trace::{SpanId, TraceId};
use daromadar_types::usage::Usage;
use daromadar_types::{
    ActorId, ApiTokenId, ApprovalId, ArtifactId, CallId, CredentialId, EpochMs, GrantId, MessageId,
    NotificationId, PolicyVersionId, ProviderId, RunId, ScheduleId, SessionId, SkillId, TaintSet,
    ToolClass, TriggerOrigin, TrustLevel, TurnId, WorkspaceId,
};
use serde_json::Value;

use crate::ledger::{CallFailKind, DenySource};
use crate::store::enums::{
    AnnotationVerdict, ApiTokenKind, ArtifactSensitivity, AttemptOutcome, BlockedReason,
    DecidedVia, FailKind, LedgerOrigin, MessageKind, NotificationKind, NotificationTrust,
    RunStatus, SessionMode, Severity, VerdictKind,
};
use crate::store::error::Sha256;

/// Input of `bootstrap_workspace` (spec 13 §13; spec 10 §6 step 6): the workspace, its owner and daemon actors
/// (handles `owner` and `daemon`), the audit chain's genesis, and the owner's console credential when given.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BootstrapWorkspace {
    pub workspace_id: WorkspaceId,
    pub slug: String,
    pub display_name: String,
    /// IANA zone name, validated with `jiff` by the caller.
    pub time_zone: String,
    pub owner_actor_id: ActorId,
    pub owner_display_name: String,
    pub daemon_actor_id: ActorId,
    /// Optional: M2's `init` sets no console password; `m7-console` adds one idempotently.
    pub owner_credential: Option<NewCredential>,
    pub now: EpochMs,
}

/// A console credential to insert (`console_credentials`, kind `password`). `Debug` hides the password hash.
#[derive(Clone, PartialEq, Eq)]
pub struct NewCredential {
    pub credential_id: CredentialId,
    pub login_name: String,
    /// The Argon2id PHC string.
    pub phc: String,
    /// Spec 13 §6.11 MAC over the row, computed by the daemon under `K_auth`.
    pub auth_mac: Sha256,
}

impl fmt::Debug for NewCredential {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("NewCredential")
            .field("credential_id", &self.credential_id)
            .field("login_name", &self.login_name)
            .field("phc", &"<redacted>")
            .finish_non_exhaustive()
    }
}

/// Input of `record_login_attempt`: the new values of the two unMAC'd lockout columns (spec 13 §13), computed by
/// spec 09's login rules.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct LoginAttempt {
    pub failed_attempts: u32,
    pub locked_until_ms: Option<EpochMs>,
}

/// Input of `create_session` (`console_sessions`); `auth_mac` is stored verbatim (spec 13 §6.11).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NewSession {
    pub session_id: SessionId,
    pub workspace_id: WorkspaceId,
    pub actor_id: ActorId,
    /// SHA-256 of the cookie value.
    pub token_hash: Sha256,
    pub created_at_ms: EpochMs,
    pub idle_expires_at_ms: EpochMs,
    pub expires_at_ms: EpochMs,
    pub user_agent: Option<String>,
    pub auth_mac: Sha256,
}

/// Input of `create_api_token` (`api_tokens`); `auth_mac` is stored verbatim (spec 13 §6.11).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NewApiToken {
    pub token_id: ApiTokenId,
    pub workspace_id: WorkspaceId,
    pub actor_id: ActorId,
    pub kind: ApiTokenKind,
    pub name: String,
    /// SHA-256 of the bearer.
    pub token_hash: Sha256,
    pub display_prefix: String,
    pub scopes: Vec<String>,
    pub created_at_ms: EpochMs,
    pub expires_at_ms: Option<EpochMs>,
    pub auth_mac: Sha256,
}

/// Where a new run's taint and trusted origins come from (spec 12 §3.3, spec 13 §10.3; INV-10).
///
/// Until `m4-runtime` no surface creates a derived run, so `create_run` takes only `None` (a fresh run: taint 0, no
/// inherited origins). `Run(parent_run_id)` (continuations, followups; `m4-runtime`) and `Schedule(schedule_id)`
/// (`m4-vault-wiring`) join this enum with their milestones; the enum is deliberately not `#[non_exhaustive]`, so
/// that every store must handle a new source.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum TaintSource {
    /// A fresh interactive or API run.
    None,
}

/// Input of `create_run` (spec 12 §3.3 step 2). The run starts `queued`; `created_at_ms = updated_at_ms = now`.
#[derive(Clone, Debug, PartialEq)]
pub struct NewRun {
    /// Also the zaamin run id (spec 12 D-2).
    pub run_id: RunId,
    pub workspace_id: WorkspaceId,
    /// The workspace owner actor (spec 12 D-39).
    pub actor_id: ActorId,
    pub trigger_origin: TriggerOrigin,
    pub parent_run_id: Option<RunId>,
    pub schedule_id: Option<ScheduleId>,
    /// The pinned skill's row (from `m4-runtime`).
    pub skill_id: Option<SkillId>,
    /// Dedupe key within the workspace (`sched:<schedule_id>:<tick_ms>` for ticks).
    pub client_request_id: Option<String>,
    pub title: String,
    pub routing_role: String,
    pub workflow_name: String,
    pub workflow_version: u32,
    pub policy_version_id: PolicyVersionId,
    /// B0 rules pinned for the run (spec 12 §11.1).
    pub rules_digest: Option<Sha256>,
    pub taint_source: TaintSource,
    /// Owner-named origins and skill domains (spec 12 §3.3; inherited ones are added by the store).
    pub trusted_origins: Vec<String>,
    pub budget_limits: Value,
    pub trace_id: Option<TraceId>,
    pub now: EpochMs,
}

/// Filter of `list_runs`; `workspace` is required (spec 13 §12). Empty `statuses` = every status.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RunFilter {
    pub workspace: WorkspaceId,
    pub statuses: Vec<RunStatus>,
    pub origin: Option<TriggerOrigin>,
    /// `runs.current_provider_id`.
    pub provider: Option<ProviderId>,
    /// Runs created at or after this time.
    pub since_ms: Option<EpochMs>,
}

impl RunFilter {
    /// Every run of the workspace.
    pub fn workspace(workspace: WorkspaceId) -> Self {
        Self {
            workspace,
            statuses: Vec::new(),
            origin: None,
            provider: None,
            since_ms: None,
        }
    }
}

/// The exact promise or timer name the workflow awaits next (spec 12 §9.1): `approval:{id}`, `answer:{q}`,
/// `unseal:init:{k}`, `unseal:{n}`, `unseal:exec:{id}:{u}`, `provider:{n}`, `resume:{n}`, `quota:{n}`, `backoff:{n}`.
/// Stored verbatim in `runs.wait_key` / `runs.wait_deadline_ms`; wakers resolve exactly the stored key and never
/// derive one from the status (spec 13 §12).
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct WaitRef {
    pub key: String,
    pub deadline_ms: Option<EpochMs>,
}

impl WaitRef {
    /// A wait without a deadline.
    pub fn new(key: impl Into<String>) -> Self {
        Self {
            key: key.into(),
            deadline_ms: None,
        }
    }

    /// A wait with a deadline.
    pub fn until(key: impl Into<String>, deadline_ms: EpochMs) -> Self {
        Self {
            key: key.into(),
            deadline_ms: Some(deadline_ms),
        }
    }

    /// `true` when the key is a breaker wait (`resume:{n}`), the only wait `RunService::resume` resolves (spec 12 §3.3).
    pub fn is_resume(&self) -> bool {
        self.key.starts_with("resume:")
    }
}

/// Input of `set_run_status` (spec 13 §12); spec 12 §3.1's `set_status(run, st, wait)` maps onto it field for field.
#[derive(Clone, Debug, PartialEq)]
pub struct RunStatusChange {
    /// CAS: the current status must be one of these.
    pub from: Vec<RunStatus>,
    pub to: RunStatus,
    /// `Some` iff `to` is a waiting status (runs `CHECK`); else `Constraint`.
    pub wait: Option<WaitRef>,
    /// `Some` iff `to` = `Failed`.
    pub fail_kind: Option<FailKind>,
    pub blocked_reason: Option<BlockedReason>,
    /// A JSON object.
    pub status_detail: Value,
    pub now: EpochMs,
}

/// A transcript row to append (`messages`; spec 12 §12). The role follows from the kind
/// ([`MessageKind::role`]); `seq` comes from the store; `covers_*` only through `put_summary`.
#[derive(Clone, Debug, PartialEq)]
pub struct NewMessage {
    pub message_id: MessageId,
    pub kind: MessageKind,
    pub trust: TrustLevel,
    pub taint: TaintSet,
    /// A JSON object.
    pub content: Value,
    /// SHA-256 of the original content, computed by the caller and kept through redactions.
    pub content_digest: Sha256,
    pub turn_no: Option<u32>,
    pub turn_id: Option<TurnId>,
    pub call_id: Option<CallId>,
    pub artifact_id: Option<ArtifactId>,
    pub provider_id: Option<ProviderId>,
    pub is_final: bool,
    pub provider_visible: bool,
    pub created_at_ms: EpochMs,
}

/// Input of `begin_turn` (spec 12 §4.2 step 6). The store sets `attempt = max + 1`, state `starting`,
/// `mcp_token_expires_at_ms = db_now + mcp_token_ttl_ms` and `runs.current_provider_id`; there is no nonce (D-32).
#[derive(Clone, Debug, PartialEq)]
pub struct NewAttempt {
    pub turn_id: TurnId,
    pub run_id: RunId,
    pub turn_no: u32,
    pub provider: ProviderId,
    pub model: Option<String>,
    pub session_mode: SessionMode,
    /// SHA-256 of the canonical assembled input.
    pub input_digest: Sha256,
    pub context_manifest: Value,
    pub skill_id: Option<SkillId>,
    /// The per-attempt bearer's hash, for CLI providers only (never for `api:*`).
    pub mcp_token_hash: Option<TokenHash>,
    /// `routing.toml defaults.turn_timeout + daromadar.toml mcp.token_grace`, in ms.
    pub mcp_token_ttl_ms: u64,
    pub trace_id: Option<TraceId>,
    pub span_id: Option<SpanId>,
    pub now: EpochMs,
}

/// Store input of `TurnStore::end_turn` (spec 13 §12; spec 12 §4.1, §4.2 steps 7 and 10), field for field. Spec
/// 05's `TurnEnd` stays the harness's enum; the runtime builds this from the `TurnReceipt` and the outcome it derives
/// (spec 12 §4.4).
#[derive(Clone, Debug, PartialEq)]
pub struct AttemptEnd {
    /// `turns.outcome`.
    pub outcome: AttemptOutcome,
    /// A JSON object: the provider error class, `resets_at_ms`, `cached_cap_exceeded`.
    pub outcome_detail: Value,
    /// Spec 00 §15.3, spec 05 §9; stored as unavailable for `NotStarted`.
    pub usage: Usage,
    /// The attempt's own vendor session; `turns.vendor_session_id` is its `vendor_session_id`.
    pub vendor_session: Option<VendorSessionRef>,
    /// `runs.vendor_session` (spec 12 §13), written by `end_turn` under the run lock for every outcome except
    /// `NotStarted`, which must pass `None` and leaves the column unchanged.
    pub run_vendor_session: Option<VendorSessionRef>,
    /// Proven deliveries (spec 12 §11.5 (f)); empty for `NotStarted`.
    pub delivered: Vec<CallId>,
    /// A JSON object, the canonical serde of the `TurnStep` that `turn:{n}` returns; required unless the outcome is
    /// `NotStarted` (else `Constraint`).
    pub step_result: Option<Value>,
    /// The harness's end class (spec 05 `TurnEnd` variant name in snake_case); `None` for `NotStarted`.
    pub end_kind: Option<String>,
    /// Spec 05 `TurnReceipt.prompt_sent`; not stored (an `interrupted` attempt without a prompt is not counted).
    pub prompt_sent: bool,
    pub model: Option<String>,
    pub exit_code: Option<i32>,
    pub ttft_ms: Option<u64>,
    pub latency_ms: Option<u64>,
    pub compacted: bool,
    pub cost_estimate_usd_micros: Option<u64>,
    /// `turns.ended_at_ms`.
    pub now: EpochMs,
}

impl AttemptEnd {
    /// The end of an attempt whose budget reservation was rejected before the spawn (spec 12 §4.2 step 7): outcome
    /// `NotStarted`, every usage field unavailable, no vendor session (so `runs.vendor_session` stays), no end kind,
    /// no step result, nothing delivered and no prompt sent.
    pub fn not_started(now: EpochMs) -> Self {
        AttemptEnd {
            outcome: AttemptOutcome::NotStarted,
            outcome_detail: Value::Object(serde_json::Map::new()),
            usage: Usage::default(),
            vendor_session: None,
            run_vendor_session: None,
            delivered: Vec::new(),
            step_result: None,
            end_kind: None,
            prompt_sent: false,
            model: None,
            exit_code: None,
            ttft_ms: None,
            latency_ms: None,
            compacted: false,
            cost_estimate_usd_micros: None,
            now,
        }
    }
}

/// Input of `insert_call` (spec 12 §6.2 step 3). `turn_no` and `attempt` are copied from the attempt row,
/// `taint_at_request` from `runs.taint`, `call_seq` and `change_seq` allocated under the run lock.
#[derive(Clone, Debug, PartialEq)]
pub struct NewCall {
    pub call_id: CallId,
    pub run_id: RunId,
    pub turn_id: TurnId,
    pub origin: LedgerOrigin,
    /// The dedupe key within the attempt; `None` when the client sends none (nothing is deduplicated).
    pub vendor_call_id: Option<String>,
    pub tool_name: String,
    pub tool_class: ToolClass,
    pub cedar_action: String,
    /// Normalised arguments, scrubbed.
    pub args: Value,
    pub resource_binding: Value,
    pub call_digest: Sha256,
    pub trace_id: Option<TraceId>,
    pub span_id: Option<SpanId>,
    pub now: EpochMs,
}

/// The policy decision stored on a ledger row (spec 13 §12). A stamp overwrites verdict, obligations,
/// determining policy ids and policy version; `decided_at_ms` keeps the first decision time.
#[derive(Clone, Debug, PartialEq)]
pub struct PolicyStamp {
    pub verdict: VerdictKind,
    /// A JSON array of spec 07 obligations.
    pub obligations: Value,
    pub determining_policy_ids: Vec<String>,
    pub policy_version_id: PolicyVersionId,
}

/// The taint an `Effect` writes into a project volume (spec 06 §12.2), in the `executing` transaction.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VolumeTaint {
    pub volume_name: String,
    pub bits: TaintSet,
}

/// Compare-and-retry basis of the claiming transaction (spec 13 §12, spec 07 §13.4 step 3, spec 12 §7.5 step 4).
/// Under the run lock the store compares it with the `runs` row and checks every listed grant; on any difference it
/// writes nothing and returns `StaleState { entity: "recheck_basis" }`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RecheckBasis {
    pub run_taint: TaintSet,
    pub tainted_at_ms: Option<EpochMs>,
    pub trusted_origins_len: u32,
    pub workspace_origins_len: u32,
    /// Every grant that discharged an obligation in that evaluation.
    pub discharged_grant_ids: Vec<GrantId>,
}

/// One move of a ledger row (spec 13 §12; checked against table 5.2 of spec 12 before any write).
#[derive(Clone, Debug, PartialEq)]
pub enum CallTransition {
    /// To `denied`. `receipt`: an in-turn MCP call, a gate rule or a fence (spec 12 §11.5 (f)).
    Denied {
        source: DenySource,
        /// The spec 16 §6.6 `reason_code` of the DENIED answer.
        reason: Option<String>,
        /// The scrubbed text shown to the model.
        text: String,
        stamp: Option<PolicyStamp>,
        receipt: bool,
    },
    /// To `allowed`. The inline path passes the re-check stamp; `None` keeps the current stamp.
    Allowed { stamp: Option<PolicyStamp> },
    /// To `executing`, the start marker: consumes the listed once-grants and writes the volume taint in the same
    /// transaction, after the fences and the `basis` comparison.
    Executing {
        consume_once: Vec<GrantId>,
        volume_taint: Option<VolumeTaint>,
        /// From `approved`: the `exec:{id}` re-check stamp (`Proceed`).
        recheck: Option<PolicyStamp>,
        basis: RecheckBasis,
    },
    /// To `done`: also extends `runs.taint` and updates the breaker counters.
    Done {
        result: Option<Value>,
        artifact: Option<ArtifactId>,
        result_trust: TrustLevel,
        is_error: bool,
        taint_added: TaintSet,
        execution_ms: u64,
        receipt: bool,
    },
    /// To `failed`. `receipt: true` sets `receipt_required`; `false` leaves it.
    Failed {
        kind: CallFailKind,
        result: Option<Value>,
        text: Option<String>,
        execution_ms: Option<u64>,
        receipt: bool,
        /// From `approved`: the `ReevalBlocked` / `BindingChanged` re-check stamp; from `allowed`: `ReevalBlocked`
        /// after a refused `Executing` CAS.
        recheck: Option<PolicyStamp>,
    },
    /// To `indeterminate` (recovery only; `Effect` only).
    Indeterminate,
}

/// The owner's note on an `indeterminate` call (`tool_calls.owner_annotation`, spec 12 §5.2).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OwnerAnnotation {
    pub verdict: AnnotationVerdict,
    pub note: Option<String>,
}

/// What an approval is about. M2 has the tool form only (spec 13 §12 "By milestone"); the egress form joins with
/// `m5-egress` and the budget form with `m4-policy`, together with their store paths and contract cases.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ApprovalTarget {
    /// One tool call, still `requested`; `create_approval` sets its `approval_id` and the `ask` stamp.
    Tool {
        turn_id: TurnId,
        call_id: CallId,
        call_digest: Sha256,
    },
}

/// Input of `create_approval` and `reapprove_call` (spec 12 §7.1). The store sets `deadline_ms = db_now + ttl_ms`,
/// `promise_name = approval:<approval_id>` and state `pending`.
#[derive(Clone, Debug, PartialEq)]
pub struct NewApproval {
    pub approval_id: ApprovalId,
    pub run_id: RunId,
    pub target: ApprovalTarget,
    /// A non-empty JSON array of spec 07 obligations.
    pub obligations: Value,
    /// The scrubbed `ApprovalSummary` (spec 07 §13.2).
    pub card: Value,
    /// The `ask` stamp written on the call row.
    pub stamp: PolicyStamp,
    /// `ttl_interactive` or `ttl_unattended` of spec 07 §13.3, in ms.
    pub ttl_ms: u64,
    pub inline_wait_ms: u64,
    pub now: EpochMs,
}

/// Input of `decide_approval` (spec 13 §12).
#[derive(Clone, Debug, PartialEq)]
pub struct DecideApproval {
    pub workspace: WorkspaceId,
    pub approval: ApprovalId,
    /// `Some` for kind `tool`.
    pub expected_call_digest: Option<Sha256>,
    /// Brief §4: `AllowOnce | AllowForRun | AlwaysAllowScoped | Deny { feedback }`.
    pub decision: Decision,
    /// Must be the workspace's enabled owner actor, else `Forbidden`.
    pub actor: ActorId,
    pub via: DecidedVia,
    /// Stored as `approvals.settled_at_ms`; field 11 of the §6.10 digest.
    pub now: EpochMs,
    /// `grants_for_decision` (spec 07 §11.4); empty for `Deny`.
    pub grants: Vec<daromadar_policy::Grant>,
    /// The §6.10 approval-decision MAC; `Some` iff Allow*.
    pub control_mac: Option<Sha256>,
}

/// How `settle_approval` moves the ledger row; no variant evaluates policy (spec 12 §7.4 step 2).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Settlement {
    /// Approval `approved` → call `pending_approval → approved`.
    Execute,
    /// Approval `rejected` → call `rejected(owner)`.
    OwnerRejected,
    /// Approval pending and `db_now >= deadline` → approval and call `expired`.
    Expire,
    /// Approval pending → approval and call `cancelled`.
    Cancel { reason_code: String },
}

/// Input of `insert_artifact` (`artifacts`; the file is written and fsynced before the row). The store derives
/// `path` from `sha256` ([`artifact_path`](crate::store::artifact_path)).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NewArtifact {
    pub artifact_id: ArtifactId,
    pub workspace_id: WorkspaceId,
    pub run_id: Option<RunId>,
    pub source_call_id: Option<CallId>,
    pub sha256: Sha256,
    pub size_bytes: u64,
    pub mime: String,
    pub sensitivity: ArtifactSensitivity,
    pub taint: TaintSet,
    pub label: Option<String>,
    pub expires_at_ms: Option<EpochMs>,
    pub now: EpochMs,
}

/// A notification to insert (`Emit.notifications`, `insert_notification`; spec 12 §17.2). Questions are created by
/// `record_question` instead.
#[derive(Clone, Debug, PartialEq)]
pub struct NewNotification {
    pub notification_id: NotificationId,
    pub workspace_id: WorkspaceId,
    pub recipient_actor_id: ActorId,
    pub run_id: Option<RunId>,
    pub kind: NotificationKind,
    pub severity: Severity,
    /// `untrusted` exactly when `source_taint` is non-zero (spec 12 §8.1).
    pub trust: NotificationTrust,
    pub source_taint: TaintSet,
    pub title: String,
    /// Plain text, scrubbed.
    pub body: String,
    pub r#ref: Value,
    /// `notify_user`: the call (idempotency).
    pub source_call_id: Option<CallId>,
    pub now: EpochMs,
}

/// Input of `record_question` (spec 12 §8.1). `id` is minted by the runtime and is the question id; the store reads
/// `trust` and `source_taint` from `runs.taint`, sets `deadline_ms = db_now + ttl_ms` and writes the question
/// message, the pause and the call's `executing → done` with `result` in one transaction.
#[derive(Clone, Debug, PartialEq)]
pub struct NewQuestion {
    pub id: NotificationId,
    pub run_id: RunId,
    pub turn_id: TurnId,
    /// The `ask_user` call (`notifications.source_call_id`, `messages.call_id`).
    pub source_call_id: CallId,
    pub title: String,
    pub text: String,
    pub options: Vec<String>,
    /// `None` = no deadline (`questions.ttl_*` = `"0"`).
    pub ttl_ms: Option<u64>,
    /// The stored QUESTION_SENT result (spec 16 §9.7).
    pub result: Value,
    /// The `messages` row of kind `question`.
    pub message_id: MessageId,
    pub content: Value,
    pub content_digest: Sha256,
    pub now: EpochMs,
}

/// Filter of `list_notifications`. Empty `kinds` = every kind.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct NotificationFilter {
    pub run: Option<RunId>,
    pub unread_only: bool,
    pub kinds: Vec<NotificationKind>,
}

/// Input of `answer_question` (spec 12 §8.1): the owner check, the deadline against `db_now`, the `answer` message
/// and `response_state = answered`, one transaction.
#[derive(Clone, Debug, PartialEq)]
pub struct AnswerQuestion {
    pub workspace: WorkspaceId,
    pub question: NotificationId,
    pub actor: ActorId,
    pub via: DecidedVia,
    /// The `messages` row of kind `answer`.
    pub message_id: MessageId,
    pub content: Value,
    pub content_digest: Sha256,
    pub now: EpochMs,
}

/// How `settle_question` closes an open question (spec 13 §12).
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum QuestionSettlement {
    /// The deadline passed (`question.expired`).
    Expired,
    /// The run was cancelled or ended (`question.cancelled`).
    Cancelled,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wait_ref_constructors() {
        let a = WaitRef::new("resume:2");
        assert!(a.is_resume());
        assert_eq!(a.deadline_ms, None);
        let b = WaitRef::until("answer:x", 9);
        assert!(!b.is_resume());
        assert_eq!(b.deadline_ms, Some(9));
        assert!(!WaitRef::new("resumes:2").is_resume());
    }

    #[test]
    fn run_filter_for_a_workspace() {
        let ws = WorkspaceId::from_uuid(uuid::Uuid::from_u128(1));
        let f = RunFilter::workspace(ws);
        assert_eq!(f.workspace, ws);
        assert!(
            f.statuses.is_empty()
                && f.origin.is_none()
                && f.provider.is_none()
                && f.since_ms.is_none()
        );
    }

    #[test]
    fn not_started_end_carries_nothing() {
        let end = AttemptEnd::not_started(7);
        assert_eq!(end.outcome, AttemptOutcome::NotStarted);
        assert_eq!(end.outcome_detail, serde_json::json!({}));
        assert_eq!(
            end.usage.source(),
            daromadar_types::usage::UsageSource::Unavailable
        );
        assert!(end.usage.is_consistent());
        assert!(end.vendor_session.is_none() && end.run_vendor_session.is_none());
        assert!(end.step_result.is_none() && end.end_kind.is_none());
        assert!(end.delivered.is_empty() && !end.prompt_sent && !end.compacted);
        assert_eq!(end.now, 7);
    }

    #[test]
    fn credential_debug_hides_the_hash() {
        let c = NewCredential {
            credential_id: CredentialId::from_uuid(uuid::Uuid::from_u128(1)),
            login_name: "owner".into(),
            phc: "$argon2id$v=19$secret".into(),
            auth_mac: [0; 32],
        };
        let text = format!("{c:?}");
        assert!(
            !text.contains("argon2id") && text.contains("<redacted>"),
            "{text}"
        );
    }
}
