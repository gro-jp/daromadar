//! Seeded stores for the unit tests of the turn, question, notification and artifact methods of
//! `MemControlStore`. The rows that other groups' methods create (workspaces, actors, runs, calls) are inserted
//! straight into `MemState`, so each test checks the methods of its own group only.

use std::sync::Arc;

use daromadar_audit::payloads::{
    AuditUsage, AuthMode, GateOutcome, QuestionAnswered, QuestionAsked, QuestionExpired,
    SessionMode as AuditSessionMode, ToolCallDone, Transport, TurnEnd, TurnFinished, TurnStarted,
    Via,
};
use daromadar_audit::{AuditLog, HexDigest, NewAuditEvent};
use daromadar_providers::MemProviderStateStore;
use daromadar_types::control_mac::FakeControlMacKey;
use daromadar_types::dispatch::TokenHash;
use daromadar_types::{
    ActorId, CallId, MessageId, NotificationId, ProviderId, RunId, SeededIdGen, SimulatedClock,
    TaintSet, ToolClass, TriggerOrigin, TurnId, WorkspaceId,
};
use serde_json::json;

use crate::ledger::CallState;
use crate::store::contract::{CONTRACT_MAC_KEY, CONTRACT_START_MS};
use crate::store::fixtures::{self, uuid};
use crate::store::{
    ActorKind, ActorRole, AttemptEnd, AttemptOutcome, AttemptState, CallRecord, ExecutingFrom,
    MemControlStore, NewAttempt, NewQuestion, PauseReason, RunRecord, RunStatus, SessionMode,
    TurnRecord, VerdictKind,
};

/// The store clock's start.
pub(crate) const START: i64 = CONTRACT_START_MS;

/// A store and the clock it reads (`db_now_ms`, token expiry, question deadlines).
pub(crate) struct Seeded {
    pub(crate) store: MemControlStore,
    pub(crate) clock: Arc<SimulatedClock>,
}

/// Workspace 1 (the fixtures' workspace).
pub(crate) fn ws() -> WorkspaceId {
    fixtures::workspace()
}

/// Workspace 2, with an owner of its own.
pub(crate) fn ws2() -> WorkspaceId {
    WorkspaceId::from_uuid(uuid(2))
}

/// The owner of workspace 1 (the actor of every seeded run).
pub(crate) fn owner() -> ActorId {
    ActorId::from_uuid(uuid(3))
}

/// The owner of workspace 2.
pub(crate) fn owner2() -> ActorId {
    ActorId::from_uuid(uuid(4))
}

/// The daemon actor of workspace 1.
pub(crate) fn daemon() -> ActorId {
    ActorId::from_uuid(uuid(5))
}

/// Run `n` (`uuid(n)`).
pub(crate) fn run_id(n: u128) -> RunId {
    fixtures::run_id(n)
}

/// Attempt `n`.
pub(crate) fn turn_id(n: u128) -> TurnId {
    fixtures::turn_id(n)
}

/// Call `n`.
pub(crate) fn call_id(n: u128) -> CallId {
    CallId::from_uuid(uuid(n))
}

/// Notification `n`.
pub(crate) fn note_id(n: u128) -> NotificationId {
    NotificationId::from_uuid(uuid(n))
}

/// Message `n`.
pub(crate) fn message_id(n: u128) -> MessageId {
    MessageId::from_uuid(uuid(n))
}

/// The token hash `[n; 32]`.
pub(crate) fn token(n: u8) -> TokenHash {
    TokenHash([n; 32])
}

/// The run every test uses.
pub(crate) const RUN: u128 = 50;

/// An empty store whose clock stands at [`START`], with workspaces 1 and 2, their owners, the daemon actor of
/// workspace 1, both audit chains, and the live run [`RUN`] of workspace 1.
pub(crate) fn seeded() -> Seeded {
    let clock = Arc::new(SimulatedClock::new(START));
    let store = MemControlStore::new(
        clock.clone(),
        Arc::new(SeededIdGen::new(0)),
        Arc::new(FakeControlMacKey::new(CONTRACT_MAC_KEY)),
        Arc::new(MemProviderStateStore::new()),
    );
    {
        let mut st = store.state();
        for w in [ws(), ws2()] {
            st.workspaces.insert(w, fixtures::workspace_row(w));
        }
        st.actors.insert(owner(), fixtures::owner(ws(), owner()));
        st.actors.insert(owner2(), fixtures::owner(ws2(), owner2()));
        let mut daemon_row = fixtures::owner(ws(), daemon());
        daemon_row.kind = ActorKind::Daemon;
        daemon_row.role = ActorRole::Daemon;
        daemon_row.handle = "daemon".into();
        st.actors.insert(daemon(), daemon_row);
    }
    let mut tx = store.audit_log().begin_tx();
    tx.ensure_chain(ws()).unwrap();
    tx.ensure_chain(ws2()).unwrap();
    tx.commit();
    put_run(&store, live_run(run_id(RUN)));
    Seeded { store, clock }
}

/// A fresh interactive run of workspace 1 in status `running`: no wait, no taint, no messages, no row versions.
pub(crate) fn live_run(id: RunId) -> RunRecord {
    RunRecord {
        trigger_origin: TriggerOrigin::Interactive,
        schedule_id: None,
        status: RunStatus::Running,
        wait_key: None,
        taint: TaintSet::EMPTY,
        tainted_at_ms: None,
        trusted_origins: Vec::new(),
        last_message_seq: 0,
        ..fixtures::run(id)
    }
}

/// Inserts a run row.
pub(crate) fn put_run(store: &MemControlStore, run: RunRecord) {
    store.state().runs.insert(run.run_id, run);
}

/// Changes a stored run.
pub(crate) fn edit_run(store: &MemControlStore, id: RunId, edit: impl FnOnce(&mut RunRecord)) {
    let mut st = store.state();
    edit(st.runs.get_mut(&id).unwrap());
}

/// A stored copy of an attempt of `run` in `state`, with the columns that state needs (a finished attempt has
/// outcome `completed` and a step result; an ended one has its end time and a revoked token).
pub(crate) fn attempt_in(
    run: RunId,
    turn: TurnId,
    turn_no: u32,
    attempt: u32,
    state: AttemptState,
) -> TurnRecord {
    let mut row = fixtures::turn(run, turn, turn_no, attempt);
    row.state = state;
    match state {
        AttemptState::Starting => {}
        AttemptState::Running => {
            row.provider_pid = Some(77);
            row.running_at_ms = Some(2);
        }
        AttemptState::Paused => {
            row.pause_reason = Some(PauseReason::Approval);
            row.paused_at_ms = Some(3);
        }
        AttemptState::Finished | AttemptState::Abandoned => {
            if state == AttemptState::Finished {
                row.outcome = Some(AttemptOutcome::Completed);
                row.step_result = Some(json!({"seeded": true}));
            }
            row.ended_at_ms = Some(4);
            row.mcp_token_revoked_at_ms = Some(4);
        }
    }
    row
}

/// Inserts an attempt row.
pub(crate) fn put_turn(store: &MemControlStore, row: TurnRecord) -> TurnRecord {
    store.state().turns.insert(row.turn_id, row.clone());
    row
}

/// A stored copy of an `ask_user` call of attempt `turn` in `state` (`executing` from the in-turn path, `done` with
/// a result and an owed receipt).
pub(crate) fn call_in(id: CallId, turn: &TurnRecord, state: CallState) -> CallRecord {
    let mut row = fixtures::call(id, turn.run_id, turn.turn_id, Some("toolu"));
    row.vendor_call_id = Some(format!("toolu_{}", id.as_uuid().as_u128()));
    row.turn_no = turn.turn_no;
    row.attempt = turn.attempt;
    row.tool_name = "ask_user".into();
    row.tool_class = ToolClass::Read;
    row.cedar_action = "ask_user".into();
    row.state = state;
    if state != CallState::Requested {
        row.verdict = Some(VerdictKind::Allow);
        row.decided_at_ms = Some(2);
    }
    if matches!(state, CallState::Executing | CallState::Done) {
        row.executing_at_ms = Some(START - 40);
        row.executing_from = Some(ExecutingFrom::Allowed);
    }
    if state == CallState::Done {
        row.result = Some(json!({"status": "ok"}));
        row.result_trust = Some(daromadar_types::TrustLevel::TrustedTool);
        row.is_error = Some(false);
        row.finished_at_ms = Some(5);
        row.receipt_required = true;
    }
    row
}

/// Inserts a call row.
pub(crate) fn put_call(store: &MemControlStore, row: CallRecord) -> CallRecord {
    store.state().calls.insert(row.call_id, row.clone());
    row
}

/// A claude attempt of turn `turn_no` of `run` with token `[token_byte; 32]` and a ttl of 60 s.
pub(crate) fn new_attempt(run: RunId, turn: TurnId, turn_no: u32, token_byte: u8) -> NewAttempt {
    NewAttempt {
        turn_id: turn,
        run_id: run,
        turn_no,
        provider: ProviderId::claude(),
        model: Some("claude-sonnet".into()),
        session_mode: SessionMode::Replay,
        input_digest: [9; 32],
        context_manifest: json!({"items": []}),
        skill_id: None,
        mcp_token_hash: Some(token(token_byte)),
        mcp_token_ttl_ms: 60_000,
        trace_id: None,
        span_id: None,
        now: START + 1,
    }
}

/// The end of a started attempt with this outcome: a step result, reported usage, no vendor session.
pub(crate) fn end_with(outcome: AttemptOutcome) -> AttemptEnd {
    use daromadar_types::usage::{Usage, UsageField};
    AttemptEnd {
        outcome,
        outcome_detail: json!({}),
        usage: Usage {
            input_tokens: UsageField::reported(100),
            output_tokens: UsageField::reported(20),
            raw: json!({"input_tokens": 100, "output_tokens": 20}),
            ..Usage::default()
        },
        vendor_session: None,
        run_vendor_session: None,
        delivered: Vec::new(),
        step_result: Some(json!({"Turn": {"outcome": outcome.as_str()}})),
        end_kind: Some(outcome.as_str().to_owned()),
        prompt_sent: true,
        model: None,
        exit_code: Some(0),
        ttft_ms: Some(30),
        latency_ms: Some(900),
        compacted: false,
        cost_estimate_usd_micros: Some(42),
        now: START + 100,
    }
}

/// An `ask_user` question of `call` of attempt `turn` of `run`, with a deadline 1 s after the store clock.
pub(crate) fn new_question(id: u128, run: RunId, turn: TurnId, call: CallId) -> NewQuestion {
    NewQuestion {
        id: note_id(id),
        run_id: run,
        turn_id: turn,
        source_call_id: call,
        title: "Which colour?".into(),
        text: "Blue or green?".into(),
        options: vec!["blue".into(), "green".into()],
        ttl_ms: Some(1_000),
        result: json!({"status": "question_sent", "question_id": note_id(id).to_string()}),
        message_id: message_id(id + 1000),
        content: json!({"text": "Blue or green?"}),
        content_digest: [7; 32],
        now: START + 10,
    }
}

/// `turn.started` of an attempt.
pub(crate) fn turn_started(turn: TurnId, turn_no: u32, attempt: u16) -> NewAuditEvent {
    event(TurnStarted {
        turn_id: turn,
        turn_no,
        attempt,
        provider_id: ProviderId::claude(),
        provider_version: "2.1.332".into(),
        transport: Transport::Cli,
        auth_mode: AuthMode::Subscription,
        model: None,
        session_mode: AuditSessionMode::Replay,
        receipts_injected: 0,
    })
}

/// `turn.finished` of an attempt; `not_started` with the gate and usage that end requires.
pub(crate) fn turn_finished(turn: TurnId, end: TurnEnd) -> NewAuditEvent {
    let not_started = end == TurnEnd::NotStarted;
    event(TurnFinished {
        turn_id: turn,
        end,
        provider_error_class: None,
        gate: if not_started {
            GateOutcome::NotApplicable
        } else {
            GateOutcome::Passed
        },
        usage: AuditUsage::UNAVAILABLE,
        duration_ms: 5,
        compactions: 0,
        native_denials: 0,
        vendor_session_id_digest: None,
        resets_at_ms: None,
    })
}

/// `question.asked`.
pub(crate) fn question_asked(id: NotificationId, call: CallId, turn: TurnId) -> NewAuditEvent {
    event(QuestionAsked {
        notification_id: id,
        call_id: call,
        turn_id: turn,
        text_digest: HexDigest([1; 32]),
        options: 2,
        deadline_ms: None,
    })
}

/// `tool_call.done`.
pub(crate) fn tool_call_done(call: CallId) -> NewAuditEvent {
    event(ToolCallDone {
        call_id: call,
        is_error: false,
        result_digest: HexDigest([2; 32]),
        result_chars: 13,
        artifact_id: None,
        exec_ms: 40,
        taint_after: TaintSet::EMPTY,
        vault_handles: Vec::new(),
    })
}

/// `question.answered`.
pub(crate) fn question_answered(id: NotificationId, call: CallId, msg: MessageId) -> NewAuditEvent {
    event(QuestionAnswered {
        notification_id: id,
        call_id: call,
        message_id: msg,
        via: Via::Cli,
        answer_digest: HexDigest([3; 32]),
    })
}

/// `question.expired`.
pub(crate) fn question_expired(
    id: NotificationId,
    call: CallId,
    deadline_ms: i64,
) -> NewAuditEvent {
    event(QuestionExpired {
        notification_id: id,
        call_id: call,
        deadline_ms,
    })
}

/// A ws-scoped event of run [`RUN`] by the owner.
fn event(payload: impl Into<daromadar_audit::AuditEvent>) -> NewAuditEvent {
    NewAuditEvent {
        event: payload.into(),
        run_id: Some(run_id(RUN)),
        actor_id: Some(owner()),
    }
}

/// The event types on `ws`'s chain after its genesis, in order.
pub(crate) async fn events(store: &MemControlStore, ws: WorkspaceId) -> Vec<String> {
    let entries = store.audit_log().read_range(ws, 2, 1_000).await.unwrap();
    entries
        .into_iter()
        .map(|e| e.header.event_type.as_str().to_owned())
        .collect()
}

/// `StoreError` has no `PartialEq`: results are compared by their `Debug` text.
macro_rules! assert_same {
    ($left:expr, $right:expr $(, $($msg:tt)+)?) => {
        assert_eq!(format!("{:?}", $left), format!("{:?}", $right) $(, $($msg)+)?)
    };
}
pub(crate) use assert_same;

/// `Constraint` with this name.
pub(crate) fn constraint<T>(name: &str) -> Result<T, crate::store::StoreError> {
    Err(crate::store::StoreError::Constraint {
        name: name.to_owned(),
    })
}
