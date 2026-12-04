//! In-memory fakes of the service traits for fast tests (spec 09 §1, decision 30; feature `test-util`).
//!
//! - [`FakeAuthStore`]: `api_tokens` rows by hash, with an injectable `auth_mac` failure (the row is then not
//!   returned and one `auth.mac_invalid` is counted, as the daemon's adapter does) and a record of touches.
//! - [`FakeServices`]: runs, transcripts, ledger rows, usage, questions and approval cards, scoped by workspace,
//!   following the rules spec 09 §6 and spec 12 give the real services (first decision wins, `resume` only on
//!   `resume:{n}`, `answer` only to the open question, Allow decisions refused while the fake vault is sealed).
//!   Every call is recorded as a [`FakeCall`]; [`FakeServices::fail_next`] makes the next call fail.
//! - [`FakeConsole`]: a router over both, with a simulated clock, seeded ids and one issued local API token.
//!
//! Locks are never held across an `.await`.

use crate::auth::token::LocalApiToken;
use crate::config::ConsoleConfig;
use crate::services::{
    ApiTokenKind, ApiTokenRow, ApprovalFilter, ApprovalQuery, ApprovalService, AuthStore, Caller,
    ConflictKind, ConsoleState, Health, LifecycleService, MetaView, PageReq, RunQuery, RunService,
    ServiceError, Services,
};
use crate::wire::{
    ApprovalState, ApprovalSummary, ApprovalView, CreateRun, DecidedView, DecisionKind,
    DecisionRequest, DecisionResult, Page, RunDetail, RunStatus, RunSummary, RunUsage,
    Sha256Digest, ToolCallView, TranscriptEvent, UsageTotals,
};
use async_trait::async_trait;
use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use daromadar_types::{
    ActorId, ApiTokenId, ApprovalId, Clock, IdGen, NotificationId, ProviderId, RunId,
    SeededEntropy, SeededIdGen, SimulatedClock, TaintSet, TriggerOrigin, TrustLevel, WorkspaceId,
};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::fmt;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

#[derive(Default)]
struct AuthState {
    rows: HashMap<[u8; 32], ApiTokenRow>,
    mac_failures: HashSet<[u8; 32]>,
    mac_invalid: u32,
    touches: Vec<(ApiTokenId, i64)>,
    lookup_failure: Option<ServiceError>,
    touch_failure: Option<ServiceError>,
}

/// A fake [`AuthStore`].
#[derive(Clone, Default)]
pub struct FakeAuthStore {
    inner: Arc<Mutex<AuthState>>,
}

impl fmt::Debug for FakeAuthStore {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("FakeAuthStore").finish_non_exhaustive()
    }
}

impl FakeAuthStore {
    /// An empty store.
    pub fn new() -> Self {
        Self::default()
    }

    /// Stores a row under its `token_hash`.
    pub fn insert(&self, row: ApiTokenRow) {
        lock(&self.inner).rows.insert(row.token_hash, row);
    }

    /// Mints a `local_cli` token for `(ws, actor)` and stores its row, as `daromadar init` does.
    pub fn issue_local_token(
        &self,
        ws: WorkspaceId,
        actor: ActorId,
        token_id: ApiTokenId,
        entropy: &SeededEntropy,
        created_at_ms: i64,
    ) -> (LocalApiToken, ApiTokenRow) {
        let (token, hash) = LocalApiToken::generate(entropy);
        let row = ApiTokenRow {
            token_id,
            workspace_id: ws,
            actor_id: actor,
            kind: ApiTokenKind::LocalCli,
            name: "local CLI".to_owned(),
            token_hash: hash,
            display_prefix: token.display_prefix().to_owned(),
            scopes: vec!["owner".to_owned()],
            created_at_ms,
            last_used_at_ms: None,
            expires_at_ms: None,
            revoked_at_ms: None,
        };
        self.insert(row.clone());
        (token, row)
    }

    /// Changes the stored row with this hash (revoke, expire, change kind or scopes).
    pub fn update(&self, token_hash: [u8; 32], f: impl FnOnce(&mut ApiTokenRow)) {
        if let Some(row) = lock(&self.inner).rows.get_mut(&token_hash) {
            f(row);
        }
    }

    /// From now on the row with this hash fails its `auth_mac` check: lookups return `None` and count one
    /// `auth.mac_invalid` each.
    pub fn fail_mac(&self, token_hash: [u8; 32]) {
        lock(&self.inner).mac_failures.insert(token_hash);
    }

    /// How many `auth.mac_invalid` events the fake adapter recorded.
    pub fn mac_invalid_count(&self) -> u32 {
        lock(&self.inner).mac_invalid
    }

    /// Every `touch_token` call, in order.
    pub fn touches(&self) -> Vec<(ApiTokenId, i64)> {
        lock(&self.inner).touches.clone()
    }

    /// Makes every lookup fail with `e` (`None` restores normal lookups).
    pub fn fail_lookups(&self, e: Option<ServiceError>) {
        lock(&self.inner).lookup_failure = e;
    }

    /// Makes every touch fail with `e` (`None` restores normal touches).
    pub fn fail_touches(&self, e: Option<ServiceError>) {
        lock(&self.inner).touch_failure = e;
    }
}

#[async_trait]
impl AuthStore for FakeAuthStore {
    async fn token_by_hash(
        &self,
        token_hash: [u8; 32],
    ) -> Result<Option<ApiTokenRow>, ServiceError> {
        let mut st = lock(&self.inner);
        if let Some(e) = st.lookup_failure.clone() {
            return Err(e);
        }
        if st.mac_failures.contains(&token_hash) {
            st.mac_invalid += 1;
            return Ok(None);
        }
        Ok(st.rows.get(&token_hash).cloned())
    }

    async fn touch_token(&self, id: ApiTokenId, at_ms: i64) -> Result<(), ServiceError> {
        let mut st = lock(&self.inner);
        st.touches.push((id, at_ms));
        if let Some(e) = st.touch_failure.clone() {
            return Err(e);
        }
        if let Some(row) = st.rows.values_mut().find(|r| r.token_id == id) {
            row.last_used_at_ms = Some(at_ms);
        }
        Ok(())
    }
}

/// One recorded service call.
#[derive(Clone, Debug, PartialEq)]
pub enum FakeCall {
    Create {
        req: CreateRun,
        idempotency_key: Option<String>,
    },
    List(RunQuery),
    Get(RunId),
    Transcript {
        run: RunId,
        after_seq: u64,
        limit: u32,
    },
    ToolCalls {
        run: RunId,
        page: PageReq,
    },
    Usage(RunId),
    Cancel {
        run: RunId,
        reason: Option<String>,
        with_schedules: bool,
    },
    Resume(RunId),
    Answer {
        run: RunId,
        question_id: NotificationId,
        text: String,
    },
    ListApprovals(ApprovalQuery),
    GetApproval(ApprovalId),
    Decide {
        id: ApprovalId,
        decision: DecisionKind,
    },
}

/// One run held by [`FakeServices`].
#[derive(Clone, Debug, PartialEq)]
pub struct FakeRun {
    /// Its workspace.
    pub workspace_id: WorkspaceId,
    /// What `get` returns (the summary inside is what the other calls return).
    pub detail: RunDetail,
    /// Transcript rows in `seq` order.
    pub transcript: Vec<TranscriptEvent>,
    /// Ledger rows.
    pub tool_calls: Vec<ToolCallView>,
    /// Usage.
    pub usage: RunUsage,
}

impl FakeRun {
    /// A queued interactive run with no rows.
    pub fn new(ws: WorkspaceId, run_id: RunId, title: &str, created_at_ms: i64) -> Self {
        FakeRun {
            workspace_id: ws,
            detail: RunDetail {
                summary: RunSummary {
                    run_id,
                    title: title.to_owned(),
                    status: RunStatus::Queued,
                    origin: TriggerOrigin::Interactive,
                    skill: None,
                    providers_used: vec![ProviderId::claude()],
                    taint: TaintSet::EMPTY,
                    pending_approvals: 0,
                    created_at_ms,
                    updated_at_ms: created_at_ms,
                    usage: UsageTotals::default(),
                },
                attempts: Vec::new(),
                open_question: None,
                wait: None,
                notifications: Vec::new(),
                trace_id: None,
                last_seq: 0,
                artifacts: Vec::new(),
            },
            transcript: Vec::new(),
            tool_calls: Vec::new(),
            usage: RunUsage::default(),
        }
    }
}

/// A pending approval card for `call_digest`, created at `at_ms`, without expiry.
pub fn approval_fixture(
    id: ApprovalId,
    run: RunId,
    call_digest: [u8; 32],
    at_ms: i64,
) -> ApprovalView {
    ApprovalView {
        approval_id: id,
        run_id: run,
        call_id: None,
        state: ApprovalState::Pending,
        tool: "dev_effect_append".to_owned(),
        action: "dev_effect".to_owned(),
        summary: ApprovalSummary {
            title: "Append a line".to_owned(),
            details: Vec::new(),
        },
        args_display: "{\"line\":\"hello\"}".to_owned(),
        args_truncated: false,
        resource: None,
        call_digest: Sha256Digest(call_digest),
        taint: TaintSet::EMPTY,
        obligations: Vec::new(),
        always_scope: None,
        tribunal: Vec::new(),
        created_at_ms: at_ms,
        expires_at_ms: None,
        decided: None,
    }
}

struct FakeState {
    clock: Arc<dyn Clock>,
    ids: Arc<dyn IdGen>,
    runs: Vec<FakeRun>,
    idempotency: HashMap<(WorkspaceId, String), RunId>,
    approvals: Vec<(WorkspaceId, ApprovalView)>,
    vault_sealed: bool,
    health: Health,
    meta: MetaView,
    calls: Vec<FakeCall>,
    fail_next: Option<ServiceError>,
    audit_seq: u64,
}

impl FakeState {
    /// Records the call, then fails it if a failure is armed.
    fn enter(&mut self, call: FakeCall) -> Result<(), ServiceError> {
        self.calls.push(call);
        self.fail_next.take().map_or(Ok(()), Err)
    }

    fn run_mut(&mut self, c: &Caller, run: RunId) -> Result<&mut FakeRun, ServiceError> {
        self.runs
            .iter_mut()
            .find(|r| r.workspace_id == c.workspace_id && r.detail.summary.run_id == run)
            .ok_or(ServiceError::NotFound)
    }

    fn approval_mut(
        &mut self,
        c: &Caller,
        id: ApprovalId,
    ) -> Result<&mut ApprovalView, ServiceError> {
        self.approvals
            .iter_mut()
            .find(|(ws, a)| *ws == c.workspace_id && a.approval_id == id)
            .map(|(_, a)| a)
            .ok_or(ServiceError::NotFound)
    }
}

/// Offset pagination with a base64url cursor, the fakes' stand-in for the store's opaque cursors.
fn paginate<T: Clone>(items: &[T], page: &PageReq) -> Result<Page<T>, ServiceError> {
    let bad = ServiceError::Validation {
        field: "cursor",
        reason: "unknown cursor",
    };
    let start = match &page.cursor {
        None => 0,
        Some(c) => URL_SAFE_NO_PAD
            .decode(c)
            .ok()
            .and_then(|b| String::from_utf8(b).ok())
            .and_then(|s| s.parse::<usize>().ok())
            .ok_or(bad)?,
    };
    let limit = usize::try_from(page.limit).unwrap_or(usize::MAX);
    let end = start.saturating_add(limit).min(items.len());
    let next_cursor = (end < items.len()).then(|| URL_SAFE_NO_PAD.encode(end.to_string()));
    Ok(Page {
        items: items.get(start..end).unwrap_or_default().to_vec(),
        next_cursor,
    })
}

/// Fake [`RunService`], [`ApprovalService`] and [`LifecycleService`].
#[derive(Clone)]
pub struct FakeServices {
    inner: Arc<Mutex<FakeState>>,
}

impl fmt::Debug for FakeServices {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("FakeServices").finish_non_exhaustive()
    }
}

impl FakeServices {
    /// Empty services: health `Ok`, a release build, the vault unsealed.
    pub fn new(clock: Arc<dyn Clock>, ids: Arc<dyn IdGen>) -> Self {
        let meta = MetaView {
            daemon_version: "0.0.0".to_owned(),
            schema_versions: BTreeMap::from([
                ("daromadar".to_owned(), 9),
                ("zaamin".to_owned(), 1),
            ]),
            boot_id: ids.new_id(),
            started_at_ms: clock.now_ms(),
            dev_build: false,
        };
        let state = FakeState {
            clock,
            ids,
            runs: Vec::new(),
            idempotency: HashMap::new(),
            approvals: Vec::new(),
            vault_sealed: false,
            health: Health::Ok,
            meta,
            calls: Vec::new(),
            fail_next: None,
            audit_seq: 0,
        };
        Self {
            inner: Arc::new(Mutex::new(state)),
        }
    }

    /// The fake as the router's [`Services`].
    pub fn services(&self) -> Services {
        Services {
            runs: Arc::new(self.clone()),
            approvals: Arc::new(self.clone()),
            lifecycle: Arc::new(self.clone()),
        }
    }

    /// Adds a run.
    pub fn insert_run(&self, run: FakeRun) {
        lock(&self.inner).runs.push(run);
    }

    /// Changes a run in place.
    pub fn update_run(&self, run: RunId, f: impl FnOnce(&mut FakeRun)) {
        if let Some(r) = lock(&self.inner)
            .runs
            .iter_mut()
            .find(|r| r.detail.summary.run_id == run)
        {
            f(r);
        }
    }

    /// The current state of a run.
    pub fn run(&self, run: RunId) -> Option<FakeRun> {
        lock(&self.inner)
            .runs
            .iter()
            .find(|r| r.detail.summary.run_id == run)
            .cloned()
    }

    /// Adds an approval card in `ws`.
    pub fn insert_approval(&self, ws: WorkspaceId, view: ApprovalView) {
        lock(&self.inner).approvals.push((ws, view));
    }

    /// The current state of a card.
    pub fn approval(&self, id: ApprovalId) -> Option<ApprovalView> {
        lock(&self.inner)
            .approvals
            .iter()
            .find(|(_, a)| a.approval_id == id)
            .map(|(_, a)| a.clone())
    }

    /// Seals or unseals the fake vault.
    pub fn set_vault_sealed(&self, sealed: bool) {
        lock(&self.inner).vault_sealed = sealed;
    }

    /// Sets what `health` returns.
    pub fn set_health(&self, health: Health) {
        lock(&self.inner).health = health;
    }

    /// Marks the fake daemon as a development build (`MetaView.dev_build`).
    pub fn set_dev_build(&self, dev_build: bool) {
        lock(&self.inner).meta.dev_build = dev_build;
    }

    /// Makes the next service call fail with `e` (the call is still recorded).
    pub fn fail_next(&self, e: ServiceError) {
        lock(&self.inner).fail_next = Some(e);
    }

    /// Every recorded call, in order.
    pub fn calls(&self) -> Vec<FakeCall> {
        lock(&self.inner).calls.clone()
    }
}

#[async_trait]
impl RunService for FakeServices {
    async fn create(
        &self,
        c: &Caller,
        req: CreateRun,
        idempotency_key: Option<String>,
    ) -> Result<(RunSummary, bool), ServiceError> {
        let mut st = lock(&self.inner);
        st.enter(FakeCall::Create {
            req: req.clone(),
            idempotency_key: idempotency_key.clone(),
        })?;
        if let Some(key) = &idempotency_key
            && let Some(id) = st.idempotency.get(&(c.workspace_id, key.clone())).copied()
        {
            return Ok((st.run_mut(c, id)?.detail.summary.clone(), false));
        }
        let run_id = RunId::from(st.ids.new_id());
        let now = st.clock.now_ms();
        let run = FakeRun::new(
            c.workspace_id,
            run_id,
            req.title.as_deref().unwrap_or("run"),
            now,
        );
        let summary = run.detail.summary.clone();
        st.runs.push(run);
        if let Some(key) = idempotency_key {
            st.idempotency.insert((c.workspace_id, key), run_id);
        }
        Ok((summary, true))
    }

    async fn list(&self, c: &Caller, q: RunQuery) -> Result<Page<RunSummary>, ServiceError> {
        let mut st = lock(&self.inner);
        st.enter(FakeCall::List(q.clone()))?;
        let items: Vec<RunSummary> = st
            .runs
            .iter()
            .rev()
            .filter(|r| r.workspace_id == c.workspace_id)
            .map(|r| &r.detail.summary)
            .filter(|s| q.status.is_none_or(|st| s.status == st))
            .filter(|s| q.origin.is_none_or(|o| s.origin == o))
            .filter(|s| {
                q.provider
                    .as_ref()
                    .is_none_or(|p| s.providers_used.contains(p))
            })
            .filter(|s| q.since_ms.is_none_or(|t| s.created_at_ms >= t))
            .cloned()
            .collect();
        paginate(&items, &q.page)
    }

    async fn get(&self, c: &Caller, run: RunId) -> Result<RunDetail, ServiceError> {
        let mut st = lock(&self.inner);
        st.enter(FakeCall::Get(run))?;
        Ok(st.run_mut(c, run)?.detail.clone())
    }

    async fn transcript(
        &self,
        c: &Caller,
        run: RunId,
        after_seq: u64,
        limit: u32,
    ) -> Result<Vec<TranscriptEvent>, ServiceError> {
        let mut st = lock(&self.inner);
        st.enter(FakeCall::Transcript {
            run,
            after_seq,
            limit,
        })?;
        let take = usize::try_from(limit).unwrap_or(usize::MAX);
        Ok(st
            .run_mut(c, run)?
            .transcript
            .iter()
            .filter(|e| e.seq > after_seq)
            .take(take)
            .cloned()
            .collect())
    }

    async fn tool_calls(
        &self,
        c: &Caller,
        run: RunId,
        page: PageReq,
    ) -> Result<Page<ToolCallView>, ServiceError> {
        let mut st = lock(&self.inner);
        st.enter(FakeCall::ToolCalls {
            run,
            page: page.clone(),
        })?;
        paginate(&st.run_mut(c, run)?.tool_calls, &page)
    }

    async fn usage(&self, c: &Caller, run: RunId) -> Result<RunUsage, ServiceError> {
        let mut st = lock(&self.inner);
        st.enter(FakeCall::Usage(run))?;
        Ok(st.run_mut(c, run)?.usage.clone())
    }

    async fn cancel(
        &self,
        c: &Caller,
        run: RunId,
        reason: Option<String>,
        with_schedules: bool,
    ) -> Result<RunSummary, ServiceError> {
        let mut st = lock(&self.inner);
        st.enter(FakeCall::Cancel {
            run,
            reason,
            with_schedules,
        })?;
        let now = st.clock.now_ms();
        let r = st.run_mut(c, run)?;
        if r.detail.summary.status.is_terminal() {
            return Err(ServiceError::Conflict(ConflictKind::RunTerminal));
        }
        r.detail.summary.status = RunStatus::Cancelled;
        r.detail.summary.updated_at_ms = now;
        r.detail.wait = None;
        r.detail.open_question = None;
        Ok(r.detail.summary.clone())
    }

    async fn resume(&self, c: &Caller, run: RunId) -> Result<RunSummary, ServiceError> {
        let mut st = lock(&self.inner);
        st.enter(FakeCall::Resume(run))?;
        let now = st.clock.now_ms();
        let r = st.run_mut(c, run)?;
        let on_breaker = r.detail.summary.status == RunStatus::WaitingUser
            && r.detail
                .wait
                .as_ref()
                .is_some_and(|w| w.key.starts_with("resume:"));
        if !on_breaker {
            return Err(ServiceError::Conflict(ConflictKind::NotResumable));
        }
        r.detail.summary.status = RunStatus::Running;
        r.detail.summary.updated_at_ms = now;
        r.detail.wait = None;
        Ok(r.detail.summary.clone())
    }

    async fn answer(
        &self,
        c: &Caller,
        run: RunId,
        question_id: NotificationId,
        text: String,
    ) -> Result<(), ServiceError> {
        let mut st = lock(&self.inner);
        st.enter(FakeCall::Answer {
            run,
            question_id,
            text: text.clone(),
        })?;
        let now = st.clock.now_ms();
        let r = st.run_mut(c, run)?;
        if r.detail.open_question.as_ref().map(|q| q.question_id) != Some(question_id) {
            return Err(ServiceError::Conflict(ConflictKind::NoOpenQuestion));
        }
        r.detail.open_question = None;
        r.detail.wait = None;
        r.detail.summary.status = RunStatus::Running;
        r.detail.last_seq += 1;
        r.transcript.push(TranscriptEvent {
            seq: r.detail.last_seq,
            turn_no: None,
            attempt: None,
            kind: "answer".to_owned(),
            trust: TrustLevel::Owner,
            text: Some(text),
            call_id: None,
            approval_id: None,
            artifact_id: None,
            truncated: false,
            created_at_ms: now,
        });
        Ok(())
    }
}

#[async_trait]
impl ApprovalService for FakeServices {
    async fn list(&self, c: &Caller, q: ApprovalQuery) -> Result<Page<ApprovalView>, ServiceError> {
        let mut st = lock(&self.inner);
        st.enter(FakeCall::ListApprovals(q.clone()))?;
        let items: Vec<ApprovalView> = st
            .approvals
            .iter()
            .filter(|(ws, _)| *ws == c.workspace_id)
            .map(|(_, a)| a)
            .filter(|a| match q.state {
                ApprovalFilter::Pending => a.state == ApprovalState::Pending,
                ApprovalFilter::Decided => a.state != ApprovalState::Pending,
                ApprovalFilter::All => true,
            })
            .filter(|a| q.run_id.is_none_or(|r| a.run_id == r))
            .cloned()
            .collect();
        paginate(&items, &q.page)
    }

    async fn get(&self, c: &Caller, id: ApprovalId) -> Result<ApprovalView, ServiceError> {
        let mut st = lock(&self.inner);
        st.enter(FakeCall::GetApproval(id))?;
        st.approval_mut(c, id).map(|a| a.clone())
    }

    async fn decide(
        &self,
        c: &Caller,
        id: ApprovalId,
        req: DecisionRequest,
    ) -> Result<DecisionResult, ServiceError> {
        let mut st = lock(&self.inner);
        st.enter(FakeCall::Decide {
            id,
            decision: req.decision,
        })?;
        let now = st.clock.now_ms();
        let sealed = st.vault_sealed;
        let grant = (req.decision != DecisionKind::Deny).then(|| st.ids.new_id().into());
        st.audit_seq += 1;
        let audit_seq = st.audit_seq;
        let a = st.approval_mut(c, id)?;
        if a.call_digest != req.expected_call_digest {
            return Err(ServiceError::Conflict(ConflictKind::DigestMismatch));
        }
        match a.state {
            ApprovalState::Pending if a.expires_at_ms.is_some_and(|e| now >= e) => {
                a.state = ApprovalState::Expired;
                Err(ServiceError::Expired)
            }
            ApprovalState::Pending if sealed && req.decision != DecisionKind::Deny => {
                Err(ServiceError::VaultSealed)
            }
            ApprovalState::Pending => {
                a.state = if req.decision == DecisionKind::Deny {
                    ApprovalState::Rejected
                } else {
                    ApprovalState::Approved
                };
                a.decided = Some(DecidedView {
                    decision: req.decision,
                    by_actor_id: c.actor_id,
                    at_ms: now,
                    feedback: req.feedback.filter(|f| !f.is_empty()),
                    grant_id: grant,
                    audit_seq,
                });
                Ok(DecisionResult {
                    approval: a.clone(),
                    grant_id: grant,
                })
            }
            ApprovalState::Expired => Err(ServiceError::Expired),
            ApprovalState::Approved | ApprovalState::Rejected
                if a.decided
                    .as_ref()
                    .is_some_and(|d| d.decision == req.decision) =>
            {
                Ok(DecisionResult {
                    approval: a.clone(),
                    grant_id: a.decided.as_ref().and_then(|d| d.grant_id),
                })
            }
            ApprovalState::Approved | ApprovalState::Rejected | ApprovalState::Cancelled => {
                Err(ServiceError::Conflict(ConflictKind::AlreadyDecided))
            }
        }
    }
}

#[async_trait]
impl LifecycleService for FakeServices {
    fn health(&self) -> Health {
        lock(&self.inner).health.clone()
    }

    fn meta(&self) -> MetaView {
        lock(&self.inner).meta.clone()
    }
}

/// A router over the fakes, as the daemon would build it: workspace and owner fixed, one local API token issued.
pub struct FakeConsole {
    /// The service fakes.
    pub services: FakeServices,
    /// The auth fake.
    pub auth: FakeAuthStore,
    /// The clock every part shares.
    pub clock: Arc<SimulatedClock>,
    /// The owner's workspace.
    pub workspace_id: WorkspaceId,
    /// The owner.
    pub actor_id: ActorId,
    /// The issued token's row.
    pub token_row: ApiTokenRow,
    /// The state the router was built from.
    pub state: ConsoleState,
    token: LocalApiToken,
    router: axum::Router,
}

impl fmt::Debug for FakeConsole {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("FakeConsole")
            .field("workspace_id", &self.workspace_id)
            .finish_non_exhaustive()
    }
}

impl FakeConsole {
    /// The default start time of the fake clock (2026-01-01T00:00:00Z).
    pub const START_MS: i64 = 1_767_225_600_000;

    /// Fakes with the default `[console]` table.
    pub fn new() -> Self {
        Self::with_config(ConsoleConfig::default())
    }

    /// Fakes with this `[console]` table.
    pub fn with_config(cfg: ConsoleConfig) -> Self {
        let clock = Arc::new(SimulatedClock::new(Self::START_MS));
        let ids: Arc<dyn IdGen> = Arc::new(SeededIdGen::new(7));
        let entropy = Arc::new(SeededEntropy::new(7));
        let workspace_id = WorkspaceId::from(ids.new_id());
        let actor_id = ActorId::from(ids.new_id());
        let auth = FakeAuthStore::new();
        let (token, token_row) = auth.issue_local_token(
            workspace_id,
            actor_id,
            ApiTokenId::from(ids.new_id()),
            &entropy,
            Self::START_MS,
        );
        let services = FakeServices::new(clock.clone(), ids.clone());
        let state = ConsoleState {
            cfg: Arc::new(cfg),
            auth: Arc::new(auth.clone()),
            svc: services.services(),
            clock: clock.clone(),
            ids,
            entropy,
        };
        FakeConsole {
            services,
            auth,
            clock,
            workspace_id,
            actor_id,
            token_row,
            router: crate::router(state.clone()),
            state,
            token,
        }
    }

    /// The router over the fakes (built once; clones share it).
    pub fn router(&self) -> axum::Router {
        self.router.clone()
    }

    /// The issued token's text.
    pub fn token(&self) -> &str {
        self.token.expose()
    }

    /// `Bearer <token>`, the `Authorization` value the CLI sends.
    pub fn bearer(&self) -> String {
        format!("Bearer {}", self.token.expose())
    }

    /// A fresh id from the shared generator.
    pub fn new_id<T: From<uuid::Uuid>>(&self) -> T {
        T::from(self.state.ids.new_id())
    }
}

impl Default for FakeConsole {
    fn default() -> Self {
        Self::new()
    }
}
