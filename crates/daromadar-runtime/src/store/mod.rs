//! Spec 13's `ControlStore`: the one definition of the control-plane store traits, compiled in this crate (spec 13
//! §12, spec 12 §18). `MemControlStore` (module [`mem`]) and `daromadar-store-pg`'s `PgControlStore` implement them;
//! `contract` holds `assert_control_store_contract!`, which runs the same cases against both (feature `test-util`).
//!
//! The blanket [`ControlStore`] has its M2 shape (spec 13 §12 "By milestone"): `ScheduleStore`
//! (`m4-vault-wiring`), `SkillStore` (`m4-runtime`), `VolumeTrustStore` (`m5-sandbox`) and `HousekeepingStore` (M4)
//! join it in the worktree that builds their feature, as do `ApprovalStore::expire_stale_egress_cards`,
//! `RunStore::record_workspace_connection` and the egress and budget forms of `create_approval` (`m5-egress`,
//! `m4-policy`). Every method takes its time as an argument from the injected `Clock`, except the store-clock reads
//! of spec 13 §2 (token expiry, approval and question deadlines), which use `db_now_ms()`.
//!
//! Every method with an [`Emit`] argument commits the audit events, outbox rows and notifications in the same
//! transaction as its state change; a replay that writes nothing applies no `Emit`.

use async_trait::async_trait;
use daromadar_providers::StopFacts;
use daromadar_types::{
    ActorId, ApiTokenId, ApprovalId, ArtifactId, CallId, CredentialId, EpochMs, NotificationId,
    ProviderId, RunId, SessionId, TaintSet, TurnId, WorkspaceId,
};

use crate::ledger::CallState;

pub mod control_digest;
pub mod conventions;
pub mod enums;
pub mod error;
pub mod inputs;
pub mod mem;
pub mod records;

#[cfg(any(test, feature = "test-util"))]
pub mod contract;
#[cfg(test)]
pub(crate) mod fixtures;

pub use enums::*;
pub use error::{SchemaMismatch, Sha256, StoreError, StoreResult};
pub use inputs::*;
pub use mem::MemControlStore;
pub use records::*;

/// Side effects committed atomically with the state change of the method they are passed to (spec 13 §12).
/// `outbox` exists from M2 and the store inserts what it is given; the runtime passes no record until
/// `m4-telemetry` (spec 12 §17.2).
#[derive(Debug, Default, Clone)]
pub struct Emit {
    /// Event types from spec 08 §4 only.
    pub audit: Vec<daromadar_audit::NewAuditEvent>,
    /// `telemetry_outbox` rows (spec 08 §15.1).
    pub outbox: Vec<daromadar_otel::outbox::OutboxRecord>,
    /// `notifications` rows.
    pub notifications: Vec<NewNotification>,
}

impl Emit {
    /// No side effect.
    pub fn none() -> Self {
        Self::default()
    }

    /// Only these audit events.
    pub fn audit(events: impl IntoIterator<Item = daromadar_audit::NewAuditEvent>) -> Self {
        Self {
            audit: events.into_iter().collect(),
            ..Self::default()
        }
    }

    /// Adds a notification.
    pub fn with_notification(mut self, n: NewNotification) -> Self {
        self.notifications.push(n);
        self
    }

    /// `true` when there is nothing to apply.
    pub fn is_empty(&self) -> bool {
        self.audit.is_empty() && self.outbox.is_empty() && self.notifications.is_empty()
    }
}

/// An insert that deduplicates: the row it made, or the row that already existed (a replay; its `Emit` was not
/// applied).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Created<T> {
    /// Inserted now.
    Created(T),
    /// Found; nothing was written.
    Existing(T),
}

impl<T> Created<T> {
    /// The row, either way.
    pub fn into_inner(self) -> T {
        match self {
            Created::Created(t) | Created::Existing(t) => t,
        }
    }

    /// The row, either way.
    pub fn get(&self) -> &T {
        match self {
            Created::Created(t) | Created::Existing(t) => t,
        }
    }

    /// `true` when this call inserted the row.
    pub fn is_created(&self) -> bool {
        matches!(self, Created::Created(_))
    }
}

/// A keyset position: the sort key of the last row seen and its id (spec 13 §8). The console carries it as an
/// opaque base64url string (spec 09 §7).
#[derive(Copy, Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Cursor {
    /// E.g. `created_at_ms` of the last row.
    pub sort_key: i64,
    /// The last row's id, to break ties.
    pub id: uuid::Uuid,
}

/// A page request. `limit` is clamped to `1..=200`.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct PageReq {
    pub limit: u32,
    pub after: Option<Cursor>,
}

impl PageReq {
    /// The largest page.
    pub const MAX_LIMIT: u32 = 200;

    /// The first page of at most `limit` rows.
    pub fn first(limit: u32) -> Self {
        Self { limit, after: None }
    }

    /// `limit` clamped to `1..=200`, as the stores apply it.
    pub fn effective_limit(&self) -> u32 {
        self.limit.clamp(1, Self::MAX_LIMIT)
    }
}

/// One page of rows and the cursor of the next page (`None` at the end).
#[derive(Clone, Debug, PartialEq)]
pub struct Page<T> {
    pub items: Vec<T>,
    pub next: Option<Cursor>,
}

/// Workspaces, actors and the three authentication tables (spec 13 §6.1, §6.11).
#[async_trait]
pub trait TenancyStore: Send + Sync {
    /// The workspace, its owner and daemon actors, the audit chain's genesis (`audit.chain_created`, seq 1) and,
    /// when the input carries one, the owner's credential with its `auth_mac`. A taken slug → `AlreadyExists`.
    async fn bootstrap_workspace(
        &self,
        req: BootstrapWorkspace,
        emit: Emit,
    ) -> StoreResult<WorkspaceBundle>;
    async fn workspace(&self, id: WorkspaceId) -> StoreResult<WorkspaceRecord>;
    async fn workspace_by_slug(&self, slug: &str) -> StoreResult<WorkspaceRecord>;
    async fn actor(&self, ws: WorkspaceId, id: ActorId) -> StoreResult<ActorRecord>;
    async fn owner_actor(&self, ws: WorkspaceId) -> StoreResult<ActorRecord>;
    async fn daemon_actor(&self, ws: WorkspaceId) -> StoreResult<ActorRecord>;
    /// The row with its stored `auth_mac` and the actor's joined `role`; the caller verifies (spec 13 §6.11).
    async fn credential_by_login(
        &self,
        ws: WorkspaceId,
        login: &str,
    ) -> StoreResult<Option<CredentialRecord>>;
    /// Writes `failed_attempts` and `locked_until_ms` (not MAC'd).
    async fn record_login_attempt(
        &self,
        id: CredentialId,
        a: LoginAttempt,
        emit: Emit,
    ) -> StoreResult<()>;
    /// `phc`, `updated_at_ms = now` and the caller's `auth_mac` over the new row, one update (spec 13 §6.11).
    async fn update_password(
        &self,
        id: CredentialId,
        phc: String,
        auth_mac: Sha256,
        now: EpochMs,
        emit: Emit,
    ) -> StoreResult<()>;
    /// `NewSession.auth_mac` is stored verbatim.
    async fn create_session(&self, s: NewSession, emit: Emit) -> StoreResult<SessionRecord>;
    /// Not revoked, `expires_at_ms > now` and `idle_expires_at_ms > now`; with the stored `auth_mac` and the
    /// actor's joined `role`, for the caller to verify.
    async fn session_by_token_hash(
        &self,
        h: &Sha256,
        now: EpochMs,
    ) -> StoreResult<Option<SessionRecord>>;
    async fn touch_session(
        &self,
        id: SessionId,
        now: EpochMs,
        idle_expires_at: EpochMs,
    ) -> StoreResult<()>;
    /// `reauth_at_ms = now` and the new `auth_mac` over the row with that value, one update.
    async fn mark_session_reauth(
        &self,
        id: SessionId,
        now: EpochMs,
        auth_mac: Sha256,
        emit: Emit,
    ) -> StoreResult<()>;
    async fn revoke_session(&self, id: SessionId, now: EpochMs, emit: Emit) -> StoreResult<()>;
    /// `NewApiToken.auth_mac` is stored verbatim; at most one live `local_cli` token per workspace.
    async fn create_api_token(&self, t: NewApiToken, emit: Emit) -> StoreResult<ApiTokenRecord>;
    /// Not revoked and not expired; with the stored `auth_mac` and the actor's joined `role`.
    async fn api_token_by_hash(
        &self,
        h: &Sha256,
        now: EpochMs,
    ) -> StoreResult<Option<ApiTokenRecord>>;
    /// Sets `last_used_at_ms = now` (not MAC'd). A revoked or unknown token: nothing written, `Ok(())`.
    async fn touch_api_token(&self, id: ApiTokenId, now: EpochMs) -> StoreResult<()>;
    async fn revoke_api_token(
        &self,
        ws: WorkspaceId,
        id: ApiTokenId,
        now: EpochMs,
        emit: Emit,
    ) -> StoreResult<()>;
    async fn list_api_tokens(&self, ws: WorkspaceId) -> StoreResult<Vec<ApiTokenRecord>>;
}

/// Runs (spec 13 §6.3, §10; spec 12 §3).
#[async_trait]
pub trait RunStore: Send + Sync {
    /// Dedupe by `run_id`, then `(workspace, client_request_id)` (→ `Existing`, `emit` not applied); applies the
    /// taint inheritance of `r.taint_source` in the same transaction (spec 13 §10.3). The trusted origins are stored
    /// without duplicates.
    async fn create_run(
        &self,
        r: NewRun,
        initial: Vec<NewMessage>,
        emit: Emit,
    ) -> StoreResult<Created<RunRecord>>;
    /// Sets `engine_started_at_ms`; no-op when set.
    async fn mark_engine_started(&self, run: RunId, now: EpochMs) -> StoreResult<()>;
    /// `engine_started_at_ms IS NULL AND cancel_requested_at_ms IS NULL`, created before `older_than`.
    async fn runs_missing_engine_start(
        &self,
        older_than: EpochMs,
        limit: u32,
    ) -> StoreResult<Vec<RunRecord>>;
    /// `cancel_requested_at_ms IS NOT NULL AND engine_cancelled_at_ms IS NULL`; no lock.
    async fn runs_cancel_undelivered(&self, limit: u32) -> StoreResult<Vec<RunRecord>>;
    /// Sets `engine_cancelled_at_ms` after zaamin's `cancel_run` returned; no-op when set.
    async fn mark_engine_cancelled(&self, run: RunId, now: EpochMs) -> StoreResult<()>;
    async fn run(&self, ws: WorkspaceId, run: RunId) -> StoreResult<RunRecord>;
    /// Newest first, keyset `(created_at_ms, run_id)`.
    async fn list_runs(&self, f: RunFilter, page: PageReq) -> StoreResult<Page<RunRecord>>;
    /// CAS on `c.from`; writes status, `wait_key` / `wait_deadline_ms` from `c.wait`, `fail_kind`,
    /// `blocked_reason`, `status_detail`. `wait` must be `Some` iff `c.to` is waiting (else `Constraint`, nothing
    /// written); an identical change is a replay without `emit`. A change to `failed` also closes the run's pending
    /// approvals, the calls waiting for one and its open questions (spec 12 §3.2).
    async fn set_run_status(
        &self,
        run: RunId,
        c: RunStatusChange,
        emit: Emit,
    ) -> StoreResult<RunRecord>;
    /// `taint |= bits`, `tainted_at_ms` if first; taint only grows.
    async fn add_run_taint(
        &self,
        run: RunId,
        bits: TaintSet,
        now: EpochMs,
        emit: Emit,
    ) -> StoreResult<TaintState>;
    /// `trusted_origins ∪= origins`; the set only grows and holds no duplicate, so its length is the version that
    /// [`RecheckBasis`] compares.
    async fn add_trusted_origins(
        &self,
        run: RunId,
        origins: Vec<String>,
        now: EpochMs,
    ) -> StoreResult<()>;
    /// `runs.current_provider_id`. There is no vendor-session setter: `end_turn` writes `runs.vendor_session`.
    async fn set_current_provider(
        &self,
        run: RunId,
        p: ProviderId,
        now: EpochMs,
        emit: Emit,
    ) -> StoreResult<()>;
    /// Spec 12 §16 step 1 in one transaction: status `cancelled`, `cancel_requested_at_ms`; approvals pending →
    /// cancelled; ledger `pending_approval` / `approved` → cancelled, `requested` → `denied(run_cancelled)`,
    /// `allowed` → `failed(interrupted)`, receipts owed; every open question → cancelled; `promise_resolved_at_ms =
    /// now` on every approval and question it closes. `executing` rows stay untouched.
    async fn request_cancel(
        &self,
        ws: WorkspaceId,
        run: RunId,
        by: ActorId,
        now: EpochMs,
        emit: Emit,
    ) -> StoreResult<CancelEffects>;
}

/// Turn attempts (spec 13 §6.3, §7.2; spec 12 §4).
#[async_trait]
pub trait TurnStore: Send + Sync {
    /// `attempt = max + 1` under the run lock, the token hash and `expires = db_now + ttl`, state `starting`,
    /// `runs.current_provider_id`. A run with a cancel request or a terminal status → `Closed`, nothing written.
    async fn begin_turn(&self, t: NewAttempt, emit: Emit) -> StoreResult<TurnRecord>;
    /// Store clock; only `starting | running | paused`, unrevoked and unexpired tokens (spec 13 §8).
    async fn turn_by_mcp_token(&self, h: &Sha256) -> StoreResult<Option<TurnAuth>>;
    async fn turn(&self, turn: TurnId) -> StoreResult<TurnRecord>;
    /// Ordered by attempt.
    async fn list_attempts(&self, run: RunId, turn_no: u32) -> StoreResult<Vec<TurnRecord>>;
    async fn list_turns(&self, run: RunId) -> StoreResult<Vec<TurnRecord>>;
    /// `starting → running`. On a `paused` attempt only `provider_pid` and `running_at_ms` (new `change_seq`), state
    /// stays `paused`; on `finished` / `abandoned` a no-op returning the record.
    async fn mark_turn_running(
        &self,
        turn: TurnId,
        pid: Option<u32>,
        now: EpochMs,
    ) -> StoreResult<TurnRecord>;
    /// `starting | running → paused`; the first reason wins and is returned to every caller.
    async fn set_turn_paused(
        &self,
        turn: TurnId,
        reason: PauseReason,
        now: EpochMs,
        emit: Emit,
    ) -> StoreResult<PauseReason>;
    /// Every stop of every provider (`api:*` too), after its first signal and retried until it commits (spec 12
    /// §4.3): `mcp_token_revoked_at_ms = now` (also without a token hash), and `facts` ORed into `stop_violation` and
    /// `stop_refusal`, which are never cleared, so a second call may add a flag. Under the run lock; idempotent; a
    /// `finished` or `abandoned` attempt is unchanged.
    async fn revoke_turn_token(
        &self,
        turn: TurnId,
        facts: StopFacts,
        now: EpochMs,
    ) -> StoreResult<()>;
    /// Ends the attempt in one transaction under the run lock (spec 13 §12, §13; spec 12 §4.2 steps 7 and 10): state
    /// `finished`, outcome, usage, timings, `vendor_session_id`, `end_kind` and `step_result` (absent for an outcome
    /// other than `NotStarted` → `Constraint`, nothing written); the token revoked; `runs.vendor_session` from
    /// `end.run_vendor_session` for every outcome but `NotStarted`; `turns_used + 1` unless the outcome is
    /// `NotStarted`, or `Interrupted` without a sent prompt, or another attempt of the same `turn_no` already counted;
    /// the receipts of spec 12 §11.5 (d) and (f); `receipt_turn_no` cleared after a failed outcome. An attempt already
    /// `finished` returns the stored record unchanged and writes nothing. `NotStarted` only from `starting` (else
    /// `StaleState { entity: "turn" }`), with `run_vendor_session = None` and no `llm_turns` outbox record (else
    /// `Constraint`).
    async fn end_turn(&self, turn: TurnId, end: AttemptEnd, emit: Emit) -> StoreResult<TurnRecord>;
    /// Recovery (spec 12 §10.1 steps 1 and 3): `abandoned`, token revoked and the ledger repair in one transaction;
    /// with `stop_violation` also the provider's `uncertified`, its audit events and the owner notification. A
    /// `provider` row already `uncertified` for a violation keeps its state and class and only its `observed_at_ms`
    /// moves to `now`, which is no state change: no `provider.status_changed` and no outbox row for it (spec 05
    /// §10.3). An attempt already ended: nothing written (an empty report).
    async fn abandon_turn(
        &self,
        turn: TurnId,
        now: EpochMs,
        emit: Emit,
    ) -> StoreResult<AbandonReport>;
}

/// The transcript (spec 13 §6.3; spec 12 §11.5, §12).
#[async_trait]
pub trait TranscriptStore: Send + Sync {
    /// Gapless `seq` under the run lock.
    async fn append_messages(
        &self,
        run: RunId,
        m: Vec<NewMessage>,
        emit: Emit,
    ) -> StoreResult<Vec<MessageRef>>;
    /// Idempotent per `(run, turn_no)`; sets `receipt_turn_no = turn_no` on `receipts` in the same transaction. A
    /// replay returns the first row, and marks its still-owed receipts again when the newest attempt of `turn_no`
    /// ended `not_started`.
    async fn put_turn_input(
        &self,
        run: RunId,
        turn_no: u32,
        m: NewMessage,
        receipts: Vec<CallId>,
        emit: Emit,
    ) -> StoreResult<Created<MessageRecord>>;
    async fn turn_input(&self, run: RunId, turn_no: u32) -> StoreResult<Option<MessageRecord>>;
    /// Idempotent per covered range.
    async fn put_summary(
        &self,
        run: RunId,
        covers: (u32, u32),
        m: NewMessage,
        emit: Emit,
    ) -> StoreResult<Created<MessageRecord>>;
    async fn messages_since(
        &self,
        run: RunId,
        after_seq: u64,
        limit: u32,
    ) -> StoreResult<Vec<MessageRecord>>;
    /// Replaces `content`, sets `redacted_at_ms` / `redaction_reason`, `redaction_no + 1`; repeatable.
    async fn redact_message(
        &self,
        run: RunId,
        seq: u64,
        reason: String,
        now: EpochMs,
        emit: Emit,
    ) -> StoreResult<()>;
}

/// The call ledger (spec 13 §6.4, §7.1; spec 12 §5, §6).
#[async_trait]
pub trait LedgerStore: Send + Sync {
    /// `requested`, `taint_at_request = runs.taint`, returning the attempt state (spec 12 §6.2 step 4). Under the
    /// run lock, before the dedupe: the run fence (`run_cancelled`) and the attempt fence (a finished, abandoned or
    /// revoked attempt: `attempt_ended`). Then the dedupe on `(turn_id, vendor_call_id)` → `Duplicate` with the
    /// stored row, nothing written, whatever its tool or arguments.
    async fn insert_call(&self, c: NewCall, emit: Emit) -> StoreResult<CallInsert>;
    /// This attempt's row with this vendor call id; a plain read without a lock.
    async fn call_by_vendor_id(
        &self,
        turn: TurnId,
        vendor_call_id: &str,
    ) -> StoreResult<Option<CallRecord>>;
    /// CAS on `from`, checked with [`can_transition`](crate::ledger::can_transition) before any write. `Allowed` /
    /// `Executing` pass the cancellation and attempt fences, then the `RecheckBasis` comparison; an `Effect` marker
    /// whose audit append detects a head mismatch is not committed (`StaleState { entity: "audit_chain" }`).
    async fn transition_call(
        &self,
        call: CallId,
        from: CallState,
        step: CallTransition,
        now: EpochMs,
        emit: Emit,
    ) -> StoreResult<CallRecord>;
    async fn call(&self, call: CallId) -> StoreResult<CallRecord>;
    /// Ordered by `(attempt, call_seq)`.
    async fn calls_for_turn_no(&self, run: RunId, turn_no: u32) -> StoreResult<Vec<CallRecord>>;
    async fn calls_for_run(&self, run: RunId) -> StoreResult<Vec<CallRecord>>;
    /// `receipt_required AND receipt_turn_no IS NULL`.
    async fn owed_receipts(&self, run: RunId) -> StoreResult<Vec<CallRecord>>;
    /// Indeterminate calls only, by the owner; makes the receipt owed again.
    async fn annotate_call(
        &self,
        ws: WorkspaceId,
        call: CallId,
        a: OwnerAnnotation,
        by: ActorId,
        now: EpochMs,
        emit: Emit,
    ) -> StoreResult<CallRecord>;
    /// Replaces `args` / `result`, `redaction_no + 1`; expires the call's receipt artifacts in the same transaction.
    async fn redact_call(
        &self,
        call: CallId,
        reason: String,
        now: EpochMs,
        emit: Emit,
    ) -> StoreResult<()>;
    /// `executing` rows of terminal runs, and those with `executing_from = 'allowed'` whose attempt ended, ordered
    /// by `(run_id, call_id)`.
    async fn orphan_executing_calls(&self, limit: u32) -> StoreResult<Vec<CallRecord>>;
    /// The spec 12 §10.1 step 1 class mapping for exactly the listed calls that qualify and are still `executing`,
    /// one transaction; a listed call that does not qualify → `StaleState { entity: "orphan_call" }`. Idempotent.
    async fn repair_orphan_executing(
        &self,
        run: RunId,
        calls: &[CallId],
        now: EpochMs,
        emit: Emit,
    ) -> StoreResult<AbandonReport>;
    /// Turn and call rows of the run with `change_seq > after`, ordered by it (spec 13 §9.5).
    async fn rows_changed_since(
        &self,
        run: RunId,
        after_change_seq: u64,
        limit: u32,
    ) -> StoreResult<Vec<RunChange>>;
}

/// Approvals of kind `tool` at M2 (spec 13 §6.4; spec 12 §7).
#[async_trait]
pub trait ApprovalStore: Send + Sync {
    /// `pending`, `deadline = db_now + ttl`; the call must be `requested`, gets `approval_id` and the `ask` stamp.
    /// Run fence first (`run_cancelled`). A second pending approval of the call → `AlreadyExists`.
    async fn create_approval(
        &self,
        a: NewApproval,
        emit: Emit,
    ) -> StoreResult<Created<ApprovalRecord>>;
    /// `requested → pending_approval` and the attempt `starting | running → paused`, one transaction; a settled
    /// approval → `AlreadyDecided`, nothing written. Accepted after the attempt's token was revoked.
    async fn park_call_for_approval(
        &self,
        call: CallId,
        approval: ApprovalId,
        now: EpochMs,
        emit: Emit,
    ) -> StoreResult<ParkOutcome>;
    /// Approvals and grants only, never the ledger. `settled_at_ms = d.now`, actor and via verbatim, the MAC stored;
    /// the deadline compared with `db_now`; Allow* on a cancelled or terminal run → `Closed`; Allow* while sealed →
    /// `KeyUnavailable`, nothing written.
    async fn decide_approval(&self, d: DecideApproval, emit: Emit) -> StoreResult<DecideOutcome>;
    /// Step `approval_settle:{id}`: moves the ledger row by the approval row; no policy evaluation; idempotent.
    async fn settle_approval(
        &self,
        id: ApprovalId,
        s: Settlement,
        now: EpochMs,
        emit: Emit,
    ) -> StoreResult<SettleOutcome>;
    /// `exec:{id}` after `NeedsNewApproval`: inserts `next`, CAS `approved → pending_approval`, `approval_id = next`,
    /// one transaction; replay with the same id → `Existing`. Run fence first.
    async fn reapprove_call(
        &self,
        call: CallId,
        next: NewApproval,
        recheck: PolicyStamp,
        now: EpochMs,
        emit: Emit,
    ) -> StoreResult<Created<ApprovalRecord>>;
    async fn approval(&self, ws: WorkspaceId, id: ApprovalId) -> StoreResult<ApprovalRecord>;
    async fn pending_approvals(
        &self,
        ws: WorkspaceId,
        page: PageReq,
    ) -> StoreResult<Page<ApprovalRecord>>;
    async fn approvals_for_run(&self, run: RunId) -> StoreResult<Vec<ApprovalRecord>>;
    /// Settled approvals with a promise whose `promise_resolved_at_ms` is NULL.
    async fn approvals_unresolved_promises(&self, limit: u32) -> StoreResult<Vec<ApprovalRecord>>;
    async fn mark_promise_resolved(&self, id: ApprovalId, now: EpochMs) -> StoreResult<()>;
    /// Advisory only, never decides.
    async fn attach_tribunal_advisory(
        &self,
        id: ApprovalId,
        advisory: serde_json::Value,
        now: EpochMs,
        emit: Emit,
    ) -> StoreResult<()>;
}

/// Row-level artifact records; spec 16's tool-facing `ArtifactStore` is adapted over this by the daemon.
#[async_trait]
pub trait ArtifactRecordStore: Send + Sync {
    async fn insert_artifact(&self, a: NewArtifact, emit: Emit) -> StoreResult<ArtifactRecord>;
    async fn artifact(&self, ws: WorkspaceId, id: ArtifactId) -> StoreResult<ArtifactRecord>;
    async fn artifacts_for_run(&self, run: RunId) -> StoreResult<Vec<ArtifactRecord>>;
    /// The newest live row of `source_call_id` and `label` (spec 16's `find_by_call`).
    async fn artifact_for_call(
        &self,
        ws: WorkspaceId,
        call: CallId,
        label: &str,
        now: EpochMs,
    ) -> StoreResult<Option<ArtifactRecord>>;
    async fn expired_artifacts(&self, now: EpochMs, limit: u32)
    -> StoreResult<Vec<ArtifactRecord>>;
    async fn mark_artifact_deleted(&self, id: ArtifactId, now: EpochMs) -> StoreResult<()>;
    /// Any live row besides deleted ones.
    async fn sha256_referenced(&self, sha: &Sha256) -> StoreResult<bool>;
}

/// Notifications and `ask_user` questions (spec 13 §6.5; spec 12 §8.1).
#[async_trait]
pub trait NotificationStore: Send + Sync {
    /// Dedupe `source_call_id`.
    async fn insert_notification(
        &self,
        n: NewNotification,
    ) -> StoreResult<Created<NotificationRecord>>;
    /// The question, its message, the pause (in-turn calls) and the call's `executing → done`, one transaction.
    /// Under the run lock: a question of this source call → `Existing`; else one of the same `(run_id, turn_no)` →
    /// `TurnHasQuestion`, nothing written. A terminal run → `Closed`.
    async fn record_question(&self, q: NewQuestion, emit: Emit) -> StoreResult<QuestionInsert>;
    /// The question whose source call has this `(run_id, turn_no)`, whatever its state.
    async fn question_of_turn(
        &self,
        run: RunId,
        turn_no: u32,
    ) -> StoreResult<Option<NotificationRecord>>;
    async fn list_notifications(
        &self,
        ws: WorkspaceId,
        actor: ActorId,
        f: NotificationFilter,
        page: PageReq,
    ) -> StoreResult<Page<NotificationRecord>>;
    async fn mark_notifications(
        &self,
        ws: WorkspaceId,
        actor: ActorId,
        ids: Vec<NotificationId>,
        state: ReadState,
        now: EpochMs,
    ) -> StoreResult<u32>;
    /// Owner only; open, `db_now < deadline` and the run not terminal; inserts the `answer` message. A terminal run
    /// → `Closed`, nothing written.
    async fn answer_question(&self, a: AnswerQuestion, emit: Emit) -> StoreResult<AnswerOutcome>;
    /// `open → expired` or `open → cancelled` with the event in `emit`; already in the target state → replay.
    async fn settle_question(
        &self,
        id: NotificationId,
        s: QuestionSettlement,
        now: EpochMs,
        emit: Emit,
    ) -> StoreResult<NotificationRecord>;
    async fn open_questions(&self, ws: WorkspaceId) -> StoreResult<Vec<NotificationRecord>>;
    async fn questions_unresolved_promises(
        &self,
        limit: u32,
    ) -> StoreResult<Vec<NotificationRecord>>;
    async fn mark_question_promise_resolved(
        &self,
        id: NotificationId,
        now: EpochMs,
    ) -> StoreResult<()>;
}

/// The M2 maintenance methods (spec 13 §12 "By milestone"; the rest is `HousekeepingStore`, from M4).
#[async_trait]
pub trait MaintenanceStore: Send + Sync {
    /// The store clock (spec 13 §2).
    async fn db_now_ms(&self) -> StoreResult<EpochMs>;
    /// The rows of `daromadar._migrations`, by version.
    async fn schema_status(&self) -> StoreResult<Vec<SchemaStatusRow>>;
}

/// The control-plane store at M2 (spec 13 §12 "By milestone"), with spec 07's three stores as supertraits.
/// Both implementations are constructed with an `Arc<dyn ControlMacKey>`, which their grant and policy-version
/// stores use; approval MACs arrive in the inputs and are returned unchanged.
pub trait ControlStore:
    TenancyStore
    + RunStore
    + TurnStore
    + TranscriptStore
    + LedgerStore
    + ApprovalStore
    + ArtifactRecordStore
    + NotificationStore
    + MaintenanceStore
    + daromadar_policy::GrantStore
    + daromadar_policy::BudgetStore
    + daromadar_policy::PolicyVersionStore
{
}

impl<T> ControlStore for T where
    T: TenancyStore
        + RunStore
        + TurnStore
        + TranscriptStore
        + LedgerStore
        + ApprovalStore
        + ArtifactRecordStore
        + NotificationStore
        + MaintenanceStore
        + daromadar_policy::GrantStore
        + daromadar_policy::BudgetStore
        + daromadar_policy::PolicyVersionStore
{
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn created_accessors() {
        let c = Created::Created(3);
        assert!(c.is_created());
        assert_eq!(*c.get(), 3);
        assert_eq!(c.into_inner(), 3);
        let e = Created::Existing("x");
        assert!(!e.is_created());
        assert_eq!(*e.get(), "x");
        assert_eq!(e.into_inner(), "x");
    }

    #[test]
    fn page_limits() {
        assert_eq!(PageReq::first(0).effective_limit(), 1);
        assert_eq!(PageReq::first(50).effective_limit(), 50);
        assert_eq!(PageReq::first(1000).effective_limit(), 200);
        let page: Page<u8> = Page {
            items: vec![],
            next: None,
        };
        assert!(page.items.is_empty() && page.next.is_none());
        let a = Cursor {
            sort_key: 1,
            id: uuid::Uuid::from_u128(2),
        };
        let b = Cursor {
            sort_key: 1,
            id: uuid::Uuid::from_u128(3),
        };
        assert!(a < b);
    }

    #[test]
    fn emit_builders() {
        assert!(Emit::none().is_empty());
        let n = NewNotification {
            notification_id: NotificationId::from_uuid(uuid::Uuid::from_u128(1)),
            workspace_id: WorkspaceId::from_uuid(uuid::Uuid::from_u128(2)),
            recipient_actor_id: ActorId::from_uuid(uuid::Uuid::from_u128(3)),
            run_id: None,
            kind: NotificationKind::RunCompleted,
            severity: Severity::Info,
            trust: NotificationTrust::Daemon,
            source_taint: TaintSet::EMPTY,
            title: "done".into(),
            body: String::new(),
            r#ref: serde_json::json!({}),
            source_call_id: None,
            now: 1,
        };
        let e = Emit::audit([]).with_notification(n);
        assert!(!e.is_empty());
        assert_eq!(e.notifications.len(), 1);
        assert!(e.audit.is_empty() && e.outbox.is_empty());
    }
}
