//! Row builders for this crate's unit tests: valid rows with fixed ids, which a test edits field by field.

use daromadar_types::usage::UsageSource;
use daromadar_types::{
    ActorId, CallId, MessageId, PolicyVersionId, ProviderId, RunId, ScheduleId, TaintSet,
    ToolClass, TriggerOrigin, TrustLevel, TurnId, WorkspaceId,
};
use serde_json::json;
use uuid::Uuid;

use crate::ledger::CallState;
use crate::store::{
    ActorKind, ActorRecord, ActorRole, AttemptState, CallRecord, LedgerOrigin, MessageKind,
    MessageRecord, RunRecord, RunStatus, SessionMode, TurnRecord, WorkspaceRecord,
};

pub(crate) fn uuid(n: u128) -> Uuid {
    Uuid::from_u128(n)
}

pub(crate) fn workspace() -> WorkspaceId {
    WorkspaceId::from_uuid(uuid(1))
}

pub(crate) fn run_id(n: u128) -> RunId {
    RunId::from_uuid(uuid(n))
}

pub(crate) fn turn_id(n: u128) -> TurnId {
    TurnId::from_uuid(uuid(n))
}

/// The workspace row of `ws`.
pub(crate) fn workspace_row(ws: WorkspaceId) -> WorkspaceRecord {
    WorkspaceRecord {
        workspace_id: ws,
        slug: format!("ws-{ws}"),
        display_name: "Workspace".into(),
        time_zone: "UTC".into(),
        created_at_ms: 1,
        archived_at_ms: None,
    }
}

/// The enabled human owner `id` of `ws` (the runs of [`run`] act for `uuid(3)`).
pub(crate) fn owner(ws: WorkspaceId, id: ActorId) -> ActorRecord {
    ActorRecord {
        actor_id: id,
        workspace_id: ws,
        kind: ActorKind::Human,
        role: ActorRole::Owner,
        handle: "owner".into(),
        display_name: "Owner".into(),
        created_at_ms: 1,
        disabled_at_ms: None,
    }
}

/// A scheduled run waiting on `resume:3`, tainted `WEB`, with two trusted origins.
pub(crate) fn run(run: RunId) -> RunRecord {
    RunRecord {
        run_id: run,
        workspace_id: workspace(),
        actor_id: ActorId::from_uuid(uuid(3)),
        parent_run_id: None,
        trigger_origin: TriggerOrigin::Scheduled,
        schedule_id: Some(ScheduleId::from_uuid(uuid(9))),
        skill_id: None,
        client_request_id: None,
        title: "t".into(),
        routing_role: "default".into(),
        workflow_name: "agent_run".into(),
        workflow_version: 1,
        policy_version_id: PolicyVersionId::from_uuid(uuid(4)),
        rules_digest: None,
        status: RunStatus::WaitingUser,
        status_detail: json!({}),
        wait_key: Some("resume:3".into()),
        wait_deadline_ms: None,
        blocked_reason: None,
        fail_kind: None,
        taint: TaintSet::WEB,
        tainted_at_ms: Some(5),
        trusted_origins: vec!["https://b.example".into(), "https://a.example".into()],
        workspace_origins: vec![],
        budget_limits: json!({}),
        tokens_used: 0,
        turns_used: 0,
        consecutive_tool_errors: 0,
        consecutive_unknown_usage: 0,
        usage_incomplete: false,
        last_message_seq: 1,
        last_change_seq: 0,
        current_provider_id: None,
        vendor_session: None,
        trace_id: None,
        created_at_ms: 1,
        engine_started_at_ms: None,
        started_at_ms: None,
        updated_at_ms: 1,
        cancel_requested_at_ms: None,
        engine_cancelled_at_ms: None,
        finished_at_ms: None,
    }
}

/// A `starting` claude attempt.
pub(crate) fn turn(run: RunId, turn: TurnId, turn_no: u32, attempt: u32) -> TurnRecord {
    TurnRecord {
        turn_id: turn,
        workspace_id: workspace(),
        run_id: run,
        turn_no,
        attempt,
        provider_id: ProviderId::claude(),
        model: None,
        state: AttemptState::Starting,
        pause_reason: None,
        session_mode: SessionMode::Replay,
        provider_pid: None,
        outcome: None,
        outcome_detail: json!({}),
        end_kind: None,
        step_result: None,
        mcp_token_hash: None,
        mcp_token_expires_at_ms: None,
        mcp_token_revoked_at_ms: None,
        stop_violation: false,
        stop_refusal: false,
        vendor_session_id: None,
        input_digest: [0; 32],
        context_manifest: json!({}),
        skill_id: None,
        last_call_seq: 0,
        change_seq: 1,
        input_tokens: None,
        cache_read_input_tokens: None,
        cache_write_input_tokens: None,
        output_tokens: None,
        reasoning_output_tokens: None,
        usage_source: UsageSource::Unavailable,
        usage_field_sources: json!({}),
        usage_raw: None,
        cost_estimate_usd_micros: None,
        compacted: false,
        exit_code: None,
        ttft_ms: None,
        latency_ms: None,
        trace_id: None,
        span_id: None,
        started_at_ms: 1,
        running_at_ms: None,
        paused_at_ms: None,
        ended_at_ms: None,
    }
}

/// A `requested` MCP call of `notify_user`.
pub(crate) fn call(
    call: CallId,
    run: RunId,
    turn: TurnId,
    vendor_call_id: Option<&str>,
) -> CallRecord {
    CallRecord {
        call_id: call,
        workspace_id: workspace(),
        run_id: run,
        turn_id: turn,
        turn_no: 1,
        attempt: 1,
        call_seq: 1,
        change_seq: 1,
        vendor_call_id: vendor_call_id.map(str::to_owned),
        origin: LedgerOrigin::Mcp,
        tool_name: "notify_user".into(),
        tool_class: ToolClass::IdempotentWrite,
        cedar_action: "notify".into(),
        args: json!({}),
        resource_binding: json!({}),
        call_digest: [1; 32],
        state: CallState::Requested,
        deny_source: None,
        deny_reason: None,
        reject_source: None,
        fail_kind: None,
        reason_text: None,
        approval_id: None,
        verdict: None,
        obligations: json!([]),
        determining_policy_ids: vec![],
        policy_version_id: None,
        taint_at_request: TaintSet::EMPTY,
        taint_added: TaintSet::EMPTY,
        result: None,
        result_artifact_id: None,
        result_trust: None,
        is_error: None,
        execution_ms: None,
        receipt_required: false,
        receipt_turn_no: None,
        owner_annotation: None,
        owner_annotated_at_ms: None,
        requested_at_ms: 1,
        decided_at_ms: None,
        executing_at_ms: None,
        executing_from: None,
        finished_at_ms: None,
        redacted_at_ms: None,
        redaction_no: 0,
        trace_id: None,
        span_id: None,
    }
}

/// A daemon notice of `run` at `seq`.
pub(crate) fn message(run: RunId, seq: u64) -> MessageRecord {
    MessageRecord {
        workspace_id: workspace(),
        run_id: run,
        seq,
        message_id: MessageId::from_uuid(uuid(100 + u128::from(seq))),
        turn_no: None,
        turn_id: None,
        call_id: None,
        kind: MessageKind::Notice,
        role: MessageKind::Notice.role(),
        trust: TrustLevel::Daemon,
        taint: TaintSet::EMPTY,
        content: json!({}),
        content_digest: [0; 32],
        artifact_id: None,
        provider_id: None,
        is_final: false,
        covers_from_turn: None,
        covers_to_turn: None,
        provider_visible: true,
        created_at_ms: 1,
        redacted_at_ms: None,
        redaction_reason: None,
        redaction_no: 0,
    }
}
