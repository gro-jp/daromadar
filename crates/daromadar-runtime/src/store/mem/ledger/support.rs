//! Test support for the ledger, orphan and policy tests of `MemControlStore`: a store on a simulated clock with one
//! workspace (its owner and daemon actors and its audit chain), rows set up directly in the tables, and the audit
//! events the runtime would pass.

use std::sync::Arc;

use daromadar_audit::payloads::{
    BlockedBy, ToolCallDenied, ToolCallExecuting, ToolCallFailed, ToolCallIndeterminate,
    ToolCallRequested,
};
use daromadar_audit::{AuditLog, HexDigest, NewAuditEvent, StoredEntry};
use daromadar_policy::{
    ActivationSource, ApprovalKind, ApprovalState, Grant, GrantConstraint, GrantScope,
    NewPolicyVersion, ObligationKind, PolicyAction, PolicyHash,
};
use daromadar_providers::MemProviderStateStore;
use daromadar_types::control_mac::FakeControlMacKey;
use daromadar_types::{
    ActorId, ApprovalId, CallId, EpochMs, GrantId, PolicyVersionId, RunId, SeededIdGen,
    SimulatedClock, TaintSet, ToolClass, TriggerOrigin, TurnId, WorkspaceId,
};
use serde_json::json;

use crate::ledger::{CallFailKind, CallState, DenySource};
use crate::store::contract::{CONTRACT_MAC_KEY, CONTRACT_START_MS};
use crate::store::enums::{ActorKind, ActorRole, DecidedVia, DecisionKind, LedgerOrigin};
use crate::store::fixtures::{self, uuid};
use crate::store::inputs::{CallTransition, NewCall, PolicyStamp, RecheckBasis};
use crate::store::records::{ActorRecord, ApprovalRecord, CallInsert, CallRecord, RunRecord};
use crate::store::{Emit, MemControlStore, RunStatus, StoreError, StoreResult, VerdictKind};

pub(crate) use daromadar_policy::contract::block_on;

/// `StoreError` has no `PartialEq`: results are compared by their `Debug` text.
macro_rules! assert_same {
    ($left:expr, $right:expr $(, $($msg:tt)+)?) => {
        assert_eq!(format!("{:?}", $left), format!("{:?}", $right) $(, $($msg)+)?)
    };
}
pub(crate) use assert_same;

/// The workspace of every test row.
pub(crate) fn ws() -> WorkspaceId {
    fixtures::workspace()
}

/// The workspace's enabled human owner (the actor of [`fixtures::run`]).
pub(crate) fn owner() -> ActorId {
    ActorId::from_uuid(uuid(3))
}

/// The workspace's daemon actor.
pub(crate) fn daemon() -> ActorId {
    ActorId::from_uuid(uuid(5))
}

pub(crate) fn call_id(n: u128) -> CallId {
    CallId::from_uuid(uuid(n))
}

pub(crate) fn grant_id(n: u128) -> GrantId {
    GrantId::from_uuid(uuid(n))
}

/// A store with the workspace, its two actors, its audit chain and an active policy version, and the clock it runs
/// on.
pub(crate) struct Env {
    pub(crate) store: Arc<MemControlStore>,
    pub(crate) key: Arc<FakeControlMacKey>,
    pub(crate) clock: Arc<SimulatedClock>,
    /// The stored policy version that runs, approvals and stamps name (`policy_versions` foreign keys).
    pub(crate) policy: PolicyVersionId,
}

impl Env {
    pub(crate) fn new() -> Env {
        let clock = Arc::new(SimulatedClock::new(CONTRACT_START_MS));
        let key = Arc::new(FakeControlMacKey::new(CONTRACT_MAC_KEY));
        let store = Arc::new(MemControlStore::new(
            clock.clone(),
            Arc::new(SeededIdGen::new(7)),
            key.clone(),
            Arc::new(MemProviderStateStore::new()),
        ));
        {
            let mut st = store.state();
            st.workspaces.insert(ws(), fixtures::workspace_row(ws()));
            st.actors.insert(owner(), fixtures::owner(ws(), owner()));
            st.actors.insert(
                daemon(),
                ActorRecord {
                    actor_id: daemon(),
                    workspace_id: ws(),
                    kind: ActorKind::Daemon,
                    role: ActorRole::Daemon,
                    handle: "daemon".into(),
                    display_name: "daromadar".into(),
                    created_at_ms: 1,
                    disabled_at_ms: None,
                },
            );
        }
        let mut tx = store.audit_log().begin_tx();
        tx.set_daemon_actor(ws(), daemon());
        tx.ensure_chain(ws()).unwrap();
        tx.commit();
        let policy = block_on(store.policy_record_and_activate(policy_version(false, "env", 4)))
            .unwrap()
            .policy_version_id;
        Env {
            store,
            key,
            clock,
            policy,
        }
    }

    pub(crate) fn now(&self) -> EpochMs {
        self.store.store_now_ms()
    }

    /// A running interactive run with no taint and no origins.
    pub(crate) fn add_run(&self, n: u128) -> RunId {
        let run = fixtures::run_id(n);
        let mut row: RunRecord = fixtures::run(run);
        row.trigger_origin = TriggerOrigin::Interactive;
        row.schedule_id = None;
        row.status = RunStatus::Running;
        row.wait_key = None;
        row.taint = TaintSet::EMPTY;
        row.tainted_at_ms = None;
        row.trusted_origins = Vec::new();
        row.last_message_seq = 0;
        row.last_change_seq = 0;
        row.policy_version_id = self.policy;
        self.store.state().runs.insert(run, row);
        run
    }

    /// Edits a run row directly.
    pub(crate) fn edit_run(&self, run: RunId, f: impl FnOnce(&mut RunRecord)) {
        f(self.store.state().runs.get_mut(&run).unwrap());
    }

    /// A `starting` claude attempt of `run`, with the next `change_seq` of the run.
    pub(crate) fn add_turn(&self, run: RunId, n: u128, turn_no: u32, attempt: u32) -> TurnId {
        let turn = fixtures::turn_id(n);
        let mut st = self.store.state();
        let r = st.runs.get_mut(&run).unwrap();
        r.last_change_seq += 1;
        let mut row = fixtures::turn(run, turn, turn_no, attempt);
        row.change_seq = r.last_change_seq;
        st.turns.insert(turn, row);
        turn
    }

    /// Edits a turn row directly.
    pub(crate) fn edit_turn(&self, turn: TurnId, f: impl FnOnce(&mut crate::store::TurnRecord)) {
        f(self.store.state().turns.get_mut(&turn).unwrap());
    }

    /// The input of a call of `class` in `turn`.
    pub(crate) fn new_call(
        &self,
        n: u128,
        run: RunId,
        turn: TurnId,
        vendor: Option<&str>,
        class: ToolClass,
    ) -> NewCall {
        NewCall {
            call_id: call_id(n),
            run_id: run,
            turn_id: turn,
            origin: LedgerOrigin::Mcp,
            vendor_call_id: vendor.map(str::to_owned),
            tool_name: "dev_effect_append".into(),
            tool_class: class,
            cedar_action: "dev_effect".into(),
            args: json!({"text": "x"}),
            resource_binding: json!({"kind": "dev_log"}),
            call_digest: [9; 32],
            trace_id: None,
            span_id: None,
            now: self.now(),
        }
    }

    /// Inserts a call through `insert_call`, which must insert it.
    pub(crate) fn insert(&self, c: NewCall) -> CallRecord {
        let emit = Emit::audit([requested(&c)]);
        match block_on(self.store.insert_call(c, emit)).unwrap() {
            CallInsert::Inserted { call, .. } => call,
            other => panic!("not inserted: {other:?}"),
        }
    }

    /// A call of `class` in `turn`, moved to `state` through the ledger's own transitions where the table has a path
    /// that `transition_call` takes (requested, allowed, executing and the terminal states after them), else forced.
    pub(crate) fn call_in(
        &self,
        n: u128,
        run: RunId,
        turn: TurnId,
        class: ToolClass,
        state: CallState,
    ) -> CallRecord {
        let row = self.insert(self.new_call(n, run, turn, None, class));
        let id = row.call_id;
        match state {
            CallState::Requested => row,
            CallState::Allowed => self.step(id, CallState::Requested, self.allowed()),
            CallState::Executing => {
                self.step(id, CallState::Requested, self.allowed());
                self.step(id, CallState::Allowed, self.executing(run, &[], &[]))
            }
            other => {
                // A row in a state `transition_call` cannot reach from `requested` (or a terminal one): its
                // CHECK columns are set as the state needs them.
                let mut st = self.store.state();
                let r = st.calls.get_mut(&id).unwrap();
                r.state = other;
                if matches!(
                    other,
                    CallState::PendingApproval | CallState::Approved | CallState::Allowed
                ) {
                    r.verdict = Some(VerdictKind::Ask);
                    r.decided_at_ms = Some(1);
                    r.approval_id = Some(ApprovalId::from_uuid(uuid(900 + n)));
                }
                if other.is_terminal() {
                    r.finished_at_ms = Some(1);
                }
                r.clone()
            }
        }
    }

    /// `transition_call` with an empty `Emit`, which must succeed.
    pub(crate) fn step(&self, call: CallId, from: CallState, step: CallTransition) -> CallRecord {
        block_on(
            self.store
                .transition_call(call, from, step, self.now(), Emit::none()),
        )
        .unwrap()
    }

    /// `transition_call` with one event naming the call.
    pub(crate) fn try_step(
        &self,
        call: CallId,
        from: CallState,
        step: CallTransition,
    ) -> StoreResult<CallRecord> {
        let emit = Emit::audit([executing_event(call, ToolClass::Read)]);
        block_on(
            self.store
                .transition_call(call, from, step, self.now(), emit),
        )
    }

    /// An `Executing` step whose basis is the run's current state and `discharged` grants, consuming `consume`.
    pub(crate) fn executing(
        &self,
        run: RunId,
        discharged: &[GrantId],
        consume: &[GrantId],
    ) -> CallTransition {
        CallTransition::Executing {
            consume_once: consume.to_vec(),
            volume_taint: None,
            recheck: None,
            basis: self.basis(run, discharged),
        }
    }

    pub(crate) fn basis(&self, run: RunId, discharged: &[GrantId]) -> RecheckBasis {
        self.store.state().runs[&run].recheck_basis(discharged.to_vec())
    }

    pub(crate) fn row(&self, call: CallId) -> CallRecord {
        self.store.state().calls[&call].clone()
    }

    pub(crate) fn run(&self, run: RunId) -> RunRecord {
        self.store.state().runs[&run].clone()
    }

    /// The chain head's seq.
    pub(crate) fn head(&self) -> u64 {
        block_on(self.store.audit_log().head(ws())).unwrap().seq
    }

    /// Every entry of the chain from `from_seq` on.
    pub(crate) fn entries(&self, from_seq: u64) -> Vec<StoredEntry> {
        block_on(self.store.audit_log().read_range(ws(), from_seq, u32::MAX)).unwrap()
    }

    /// The event types from `from_seq` on.
    pub(crate) fn types_from(&self, from_seq: u64) -> Vec<String> {
        self.entries(from_seq)
            .into_iter()
            .map(|e| e.header.event_type)
            .collect()
    }

    /// An `approved` tool approval of `call` (the source of grants).
    pub(crate) fn approved_approval(&self, n: u128, run: RunId, call: CallId) -> ApprovalId {
        let id = ApprovalId::from_uuid(uuid(n));
        let row = ApprovalRecord {
            approval_id: id,
            workspace_id: ws(),
            run_id: run,
            kind: ApprovalKind::Tool,
            turn_id: None,
            call_id: Some(call),
            call_digest: Some([9; 32]),
            egress_origin: None,
            egress_attempts: 1,
            budget_threshold: None,
            obligations: json!([{"kind": "rule_ask", "rule_id": "dev-effect-ask"}]),
            card: json!({}),
            policy_version_id: self.policy,
            promise_name: Some(format!("approval:{id}")),
            state: ApprovalState::Approved,
            decision: Some(DecisionKind::AllowOnce),
            feedback: None,
            decided_by_actor_id: Some(owner()),
            decided_via: Some(DecidedVia::Cli),
            close_reason: None,
            settled_at_ms: Some(1),
            deadline_ms: 10,
            inline_wait_ms: 0,
            tribunal_advisory: None,
            created_at_ms: 1,
            promise_resolved_at_ms: None,
            control_mac: Some([1; 32]),
        };
        self.store.state().approvals.insert(id, row);
        id
    }

    /// A once grant for `call` of `run`, inserted through the store.
    pub(crate) fn once_grant(&self, n: u128, run: RunId, call: CallId) -> Grant {
        let approval = self.approved_approval(n + 10_000, run, call);
        let g = grant(
            n,
            GrantScope::Once {
                run_id: run,
                call_id: call,
            },
            approval,
        );
        block_on(self.store.grants_insert(std::slice::from_ref(&g))).unwrap();
        g
    }

    /// A run grant of `run`, inserted through the store.
    pub(crate) fn run_grant(&self, n: u128, run: RunId, call: CallId) -> Grant {
        let approval = self.approved_approval(n + 10_000, run, call);
        let g = grant(n, GrantScope::Run { run_id: run }, approval);
        block_on(self.store.grants_insert(std::slice::from_ref(&g))).unwrap();
        g
    }

    /// The plain-Allow step of the dispatcher, with its stamp.
    pub(crate) fn allowed(&self) -> CallTransition {
        CallTransition::Allowed {
            stamp: Some(self.stamp(VerdictKind::Allow)),
        }
    }

    /// A stamp of `verdict` that names the environment's policy version.
    pub(crate) fn stamp(&self, verdict: VerdictKind) -> PolicyStamp {
        PolicyStamp {
            verdict,
            obligations: json!([]),
            determining_policy_ids: vec!["bal-default".into()],
            policy_version_id: self.policy,
        }
    }
}

/// A policy version of the `balanced` preset loaded by the owner at startup, with Cedar `text` and hash bytes `hash`.
pub(crate) fn policy_version(builtin: bool, text: &str, hash: u8) -> NewPolicyVersion {
    NewPolicyVersion {
        hash: PolicyHash([hash; 32]),
        source_toml: "preset = \"balanced\"\n".into(),
        cedar_files: Vec::new(),
        cedar_text: text.into(),
        warnings: Vec::new(),
        loaded_by: owner(),
        at_ms: 1,
        preset: "balanced".into(),
        source: ActivationSource::Startup,
        builtin,
    }
}

/// A RuleAsk grant of the workspace's owner for `http_mutate`; a once grant covers the call digest `[9; 32]`.
pub(crate) fn grant(n: u128, scope: GrantScope, approval: ApprovalId) -> Grant {
    let once = matches!(scope, GrantScope::Once { .. });
    Grant {
        id: grant_id(n),
        workspace_id: ws(),
        actor_id: owner(),
        scope,
        obligation: ObligationKind::RuleAsk {
            rule_id: "dev-effect-ask".into(),
        },
        action: PolicyAction::HttpMutate,
        constraint: if once {
            GrantConstraint::CallDigest([9; 32])
        } else {
            GrantConstraint::AnyResource
        },
        soft_threshold: None,
        taint_snapshot: None,
        uses_remaining: once.then_some(1),
        created_from_approval: approval,
        created_by: owner(),
        created_at_ms: CONTRACT_START_MS,
        expires_at_ms: None,
        revoked_at_ms: None,
        policy_hash_at_creation: PolicyHash([3; 32]),
    }
}

pub(crate) fn done(receipt: bool) -> CallTransition {
    CallTransition::Done {
        result: Some(json!({"content": [{"type": "text", "text": "ok"}]})),
        artifact: None,
        result_trust: daromadar_types::TrustLevel::TrustedTool,
        is_error: false,
        taint_added: TaintSet::EMPTY,
        execution_ms: 3,
        receipt,
    }
}

pub(crate) fn failed(kind: CallFailKind, receipt: bool) -> CallTransition {
    CallTransition::Failed {
        kind,
        result: None,
        text: Some("interrupted".into()),
        execution_ms: None,
        receipt,
        recheck: None,
    }
}

pub(crate) fn denied(source: DenySource, receipt: bool) -> CallTransition {
    CallTransition::Denied {
        source,
        reason: (source == DenySource::Policy).then(|| "policy_forbid".to_owned()),
        text: "DENIED".into(),
        stamp: None,
        receipt,
    }
}

/// A step that moves a row to `to` (one of the six targets `transition_call` takes).
pub(crate) fn step_to(env: &Env, run: RunId, to: CallState) -> CallTransition {
    match to {
        CallState::Denied => denied(DenySource::AttemptAbandoned, true),
        CallState::Allowed => env.allowed(),
        CallState::Executing => env.executing(run, &[], &[]),
        CallState::Done => done(true),
        CallState::Failed => failed(CallFailKind::Interrupted, true),
        CallState::Indeterminate => CallTransition::Indeterminate,
        other => panic!("{other} is not a transition_call target"),
    }
}

/// The six states `transition_call` moves a row to.
pub(crate) const TARGETS: [CallState; 6] = [
    CallState::Denied,
    CallState::Allowed,
    CallState::Executing,
    CallState::Done,
    CallState::Failed,
    CallState::Indeterminate,
];

pub(crate) const CLASSES: [ToolClass; 3] = [
    ToolClass::Read,
    ToolClass::IdempotentWrite,
    ToolClass::Effect,
];

fn event(e: impl Into<daromadar_audit::AuditEvent>, run: Option<RunId>) -> NewAuditEvent {
    NewAuditEvent {
        event: e.into(),
        run_id: run,
        actor_id: Some(daemon()),
    }
}

/// `tool_call.requested` of an insert.
pub(crate) fn requested(c: &NewCall) -> NewAuditEvent {
    event(
        ToolCallRequested {
            call_id: c.call_id,
            turn_id: c.turn_id,
            tool: c.tool_name.clone(),
            tool_class: c.tool_class,
            call_digest: HexDigest(c.call_digest),
            vendor_call_id: c.vendor_call_id.clone(),
            resource_binding: "dev_log".into(),
            args: c.args.clone(),
            args_truncated: false,
        },
        Some(c.run_id),
    )
}

pub(crate) fn executing_event(call: CallId, class: ToolClass) -> NewAuditEvent {
    event(
        ToolCallExecuting {
            call_id: call,
            tool_class: class,
            approval_id: None,
            consumed_grant_ids: Vec::new(),
            evaluation: None,
        },
        None,
    )
}

pub(crate) fn denied_event(call: CallId) -> NewAuditEvent {
    event(
        ToolCallDenied {
            call_id: call,
            reason: daromadar_audit::payloads::DenySource::AttemptAbandoned,
            evaluation: None,
            recheck: None,
            approval_id: None,
            feedback: None,
        },
        None,
    )
}

pub(crate) fn failed_event(
    call: CallId,
    kind: daromadar_audit::payloads::CallFailKind,
) -> NewAuditEvent {
    let reeval = kind == daromadar_audit::payloads::CallFailKind::ReevalBlocked;
    event(
        ToolCallFailed {
            call_id: call,
            error_class: kind,
            tool_error: None,
            blocked_by: reeval.then_some(BlockedBy::GrantUnavailable),
            evaluation: None,
            result_digest: None,
            exec_ms: None,
            taint_after: TaintSet::EMPTY,
            vault_handles: Vec::new(),
        },
        None,
    )
}

pub(crate) fn indeterminate_event(call: CallId) -> NewAuditEvent {
    event(
        ToolCallIndeterminate {
            call_id: call,
            detected_in_attempt: 1,
        },
        None,
    )
}

/// `StoreError::StaleState` of `entity`?
pub(crate) fn is_stale<T: std::fmt::Debug>(r: &StoreResult<T>, entity: &str) -> bool {
    matches!(r, Err(e) if e.is_stale(entity))
}

/// `StoreError::Constraint` named `name`?
pub(crate) fn is_constraint<T>(r: &StoreResult<T>, want: &str) -> bool {
    matches!(r, Err(StoreError::Constraint { name }) if name == want)
}
