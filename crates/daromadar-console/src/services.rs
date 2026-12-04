//! The console's service traits, implemented by `daromadar-daemon` (spec 09 §6).
//!
//! The console never touches the database: every datum comes through these traits, so the crate depends on
//! `daromadar-types` only and its tests run in the fast tier on the fakes of [`crate::test_util`]
//! (feature `test-util`). All traits use `async_trait` and are held as `Arc<dyn …>`.
//!
//! At milestone M2 the traits carry the methods behind the `/api/v1` routes the CLI calls (spec 11 §3.4):
//! [`RunService`] with `answer` and `resume`, [`ApprovalService`], [`LifecycleService`] and the bearer half of
//! [`AuthStore`]. The other services of spec 09 §6 and the remaining methods (sessions, SSE, tribunal, deny-all,
//! annotations, token rotation, reload) are added, with their daemon implementation and fakes, by the milestones
//! that build them.

use crate::config::ConsoleConfig;
use crate::wire::{
    ApprovalView, CreateRun, DecisionRequest, DecisionResult, Page, RunDetail, RunStatus,
    RunSummary, RunUsage, ToolCallView, TranscriptEvent,
};
use async_trait::async_trait;
use daromadar_types::{
    ActorId, ApiTokenId, ApprovalId, Clock, Entropy, IdGen, NotificationId, ProviderId, RunId,
    SessionId, TraceContext, TriggerOrigin, WorkspaceId,
};
use std::collections::BTreeMap;
use std::fmt;
use std::sync::Arc;

/// The authenticated owner behind one request (spec 09 §3.9). Built by the auth layer from verified fields only.
#[derive(Clone, Debug)]
pub struct Caller {
    /// The workspace every service call is scoped to; another workspace's object is `NotFound`.
    pub workspace_id: WorkspaceId,
    /// The owner actor.
    pub actor_id: ActorId,
    /// How the caller authenticated.
    pub via: CallerVia,
    /// Set by the auth layer; services re-check it for sensitive operations.
    pub reauth_fresh: bool,
    /// The request's trace context.
    pub trace: TraceContext,
}

/// How a [`Caller`] authenticated.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CallerVia {
    /// A console session cookie (from `m7-console`).
    Session {
        /// The session.
        session_id: SessionId,
    },
    /// A bearer token (`local-api.token`).
    ApiToken {
        /// The token row.
        token_id: ApiTokenId,
    },
}

/// What a service call can fail with (spec 09 §6). No variant carries user or secret text: `Validation.reason`
/// is `&'static str`, and `Internal` carries only the id under which the daemon logged the details.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ServiceError {
    /// The object does not exist, or belongs to another workspace.
    #[error("not found")]
    NotFound,
    /// The object is in a state that refuses the call.
    #[error("conflict: {0:?}")]
    Conflict(ConflictKind),
    /// The approval expired.
    #[error("expired")]
    Expired,
    /// A field failed validation.
    #[error("validation failed on {field}: {reason}")]
    Validation {
        /// The field.
        field: &'static str,
        /// Why, as fixed text.
        reason: &'static str,
    },
    /// The vault is sealed.
    #[error("vault sealed")]
    VaultSealed,
    /// The owner's policy forbids it.
    #[error("denied by policy")]
    PolicyDenied {
        /// The deciding rule.
        rule_id: Option<String>,
    },
    /// A sensitive action without fresh re-authentication.
    #[error("re-authentication required")]
    ReauthRequired,
    /// `audit acknowledge --restore` refused (spec 08 §8.6).
    #[error("verification failed")]
    VerifyFailed,
    /// A dependency is down.
    #[error("unavailable: {0:?}")]
    Unavailable(Dependency),
    /// Anything else; details only in the daemon log.
    #[error("internal error {error_id}")]
    Internal {
        /// The log key.
        error_id: String,
    },
}

/// The conflicts of spec 09 §6; the wire form is `details.kind` of a 409 `conflict`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ConflictKind {
    AlreadyDecided,
    DigestMismatch,
    AlreadyExists,
    RunTerminal,
    NoOpenQuestion,
    ProviderBusy,
    TermsChanged,
    ResourceInUse,
    NotIndeterminate,
    ScanExpired,
    /// `runs resume`: the run does not wait on `resume:{n}` (spec 12 §3.3).
    NotResumable,
    NotLatestDetection,
    NothingSuperseded,
    VaultQuarantined,
}

impl ConflictKind {
    /// Every kind, in the order of spec 09 §7.1.
    pub const ALL: [ConflictKind; 14] = [
        ConflictKind::AlreadyDecided,
        ConflictKind::DigestMismatch,
        ConflictKind::AlreadyExists,
        ConflictKind::RunTerminal,
        ConflictKind::NoOpenQuestion,
        ConflictKind::ProviderBusy,
        ConflictKind::TermsChanged,
        ConflictKind::ResourceInUse,
        ConflictKind::NotIndeterminate,
        ConflictKind::ScanExpired,
        ConflictKind::NotResumable,
        ConflictKind::NotLatestDetection,
        ConflictKind::NothingSuperseded,
        ConflictKind::VaultQuarantined,
    ];

    /// The `details.kind` string (spec 09 §7.1).
    pub const fn as_str(self) -> &'static str {
        match self {
            ConflictKind::AlreadyDecided => "already_decided",
            ConflictKind::DigestMismatch => "digest_mismatch",
            ConflictKind::AlreadyExists => "already_exists",
            ConflictKind::RunTerminal => "run_terminal",
            ConflictKind::NoOpenQuestion => "no_open_question",
            ConflictKind::ProviderBusy => "provider_busy",
            ConflictKind::TermsChanged => "terms_changed",
            ConflictKind::ResourceInUse => "resource_in_use",
            ConflictKind::NotIndeterminate => "not_indeterminate",
            ConflictKind::ScanExpired => "scan_expired",
            ConflictKind::NotResumable => "not_resumable",
            ConflictKind::NotLatestDetection => "not_latest_detection",
            ConflictKind::NothingSuperseded => "nothing_superseded",
            ConflictKind::VaultQuarantined => "vault_quarantined",
        }
    }
}

/// A dependency that can be down; the wire form is `details.dependency` of a 503 `unavailable`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Dependency {
    /// PostgreSQL.
    Postgres,
    /// ClickHouse.
    ClickHouse,
    /// A model provider.
    Provider,
    /// The container sandbox.
    Sandbox,
    /// The daemon itself, while it is stopping.
    Daemon,
}

impl Dependency {
    /// The `details.dependency` string.
    pub const fn as_str(self) -> &'static str {
        match self {
            Dependency::Postgres => "postgres",
            Dependency::ClickHouse => "clickhouse",
            Dependency::Provider => "provider",
            Dependency::Sandbox => "sandbox",
            Dependency::Daemon => "daemon",
        }
    }
}

/// One page request: `limit` in `1..=200` and the opaque cursor of the previous page (spec 09 §7.1).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PageReq {
    /// How many items.
    pub limit: u32,
    /// Where to continue; `None` for the first page.
    pub cursor: Option<String>,
}

/// `GET /api/v1/runs` filters.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RunQuery {
    /// Only runs in this status.
    pub status: Option<RunStatus>,
    /// Only runs with this origin.
    pub origin: Option<TriggerOrigin>,
    /// Only runs that used this provider.
    pub provider: Option<ProviderId>,
    /// Only runs created at or after this time.
    pub since_ms: Option<i64>,
    /// The page.
    pub page: PageReq,
}

/// Which approvals `GET /api/v1/approvals` lists.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum ApprovalFilter {
    /// Pending, oldest first (the default).
    Pending,
    /// Decided ones.
    Decided,
    /// All.
    All,
}

/// `GET /api/v1/approvals` filters.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ApprovalQuery {
    /// Which states.
    pub state: ApprovalFilter,
    /// Only this run's approvals.
    pub run_id: Option<RunId>,
    /// The page.
    pub page: PageReq,
}

/// The daemon's state (spec 09 §6 `LifecycleService::health`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Health {
    /// Booting.
    Starting,
    /// Ready.
    Ok,
    /// Running with these dependencies down.
    Degraded(Vec<Dependency>),
    /// Shutting down.
    Stopping,
}

/// Process facts behind `GET /api/v1/meta` (spec 09 §6 `LifecycleService::meta`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MetaView {
    /// The daemon's version.
    pub daemon_version: String,
    /// Applied migration version per schema.
    pub schema_versions: BTreeMap<String, u32>,
    /// This process's boot id.
    pub boot_id: uuid::Uuid,
    /// When this process started.
    pub started_at_ms: i64,
    /// `true` in a build with feature `dev-tools` (spec 00 §3.4); also drives `GET /api/v1/health`.
    pub dev_build: bool,
}

/// `api_tokens.kind` (spec 13): v1 issues and accepts only `local_cli` (spec 09 §3.7).
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum ApiTokenKind {
    /// The CLI's token in `<data>/local-api.token`.
    LocalCli,
    /// A mobile device token (reserved, spec 09 §3.8).
    Device,
}

/// One `api_tokens` row as [`AuthStore::token_by_hash`] returns it (spec 09 §3.7 columns). The daemon's adapter
/// has already verified its `auth_mac` under `K_auth` and compared the hash with the in-memory hash of
/// `<data>/local-api.token` (spec 14 INV-22); a row that fails either is never returned.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ApiTokenRow {
    /// The token row.
    pub token_id: ApiTokenId,
    /// Its workspace (MAC'd).
    pub workspace_id: WorkspaceId,
    /// Its actor (MAC'd).
    pub actor_id: ActorId,
    /// Its kind (MAC'd).
    pub kind: ApiTokenKind,
    /// Display name.
    pub name: String,
    /// SHA-256 of the token text (MAC'd).
    pub token_hash: [u8; 32],
    /// The first 8 characters after `dmd1_`, for display.
    pub display_prefix: String,
    /// `["owner"]` in v1 (MAC'd).
    pub scopes: Vec<String>,
    /// Creation time (MAC'd).
    pub created_at_ms: i64,
    /// Last use, written at most once per 60 s.
    pub last_used_at_ms: Option<i64>,
    /// Expiry; `None` for `local_cli` (MAC'd).
    pub expires_at_ms: Option<i64>,
    /// Revocation time.
    pub revoked_at_ms: Option<i64>,
}

/// Runs (spec 09 §6 `RunService`, M2 methods).
#[async_trait]
pub trait RunService: Send + Sync {
    /// Starts a run; `true` when this call created it, `false` for a repeat of the same `Idempotency-Key`.
    async fn create(
        &self,
        c: &Caller,
        req: CreateRun,
        idempotency_key: Option<String>,
    ) -> Result<(RunSummary, bool), ServiceError>;
    /// Lists runs, newest first.
    async fn list(&self, c: &Caller, q: RunQuery) -> Result<Page<RunSummary>, ServiceError>;
    /// One run with its attempts, open question, wait, notifications and artifacts.
    async fn get(&self, c: &Caller, run: RunId) -> Result<RunDetail, ServiceError>;
    /// Transcript rows with `seq > after_seq`, at most `limit`, in `seq` order.
    async fn transcript(
        &self,
        c: &Caller,
        run: RunId,
        after_seq: u64,
        limit: u32,
    ) -> Result<Vec<TranscriptEvent>, ServiceError>;
    /// Ledger rows of the run.
    async fn tool_calls(
        &self,
        c: &Caller,
        run: RunId,
        page: PageReq,
    ) -> Result<Page<ToolCallView>, ServiceError>;
    /// Usage per attempt and in total.
    async fn usage(&self, c: &Caller, run: RunId) -> Result<RunUsage, ServiceError>;
    /// Owner cancel (spec 12 §16); `with_schedules` also cancels the schedules the run owns.
    async fn cancel(
        &self,
        c: &Caller,
        run: RunId,
        reason: Option<String>,
        with_schedules: bool,
    ) -> Result<RunSummary, ServiceError>;
    /// Spec 12 `RunService::resume`: resets the consecutive-error breaker (spec 07 §12.6) and resolves
    /// `resume:{n}`. `Conflict(NotResumable)` unless the run is `waiting_user` on a `resume:{n}` promise.
    async fn resume(&self, c: &Caller, run: RunId) -> Result<RunSummary, ServiceError>;
    /// Answers the run's open question; `question_id` is its `notification_id` (spec 12 §8.1).
    /// `Conflict(NoOpenQuestion)` if it is not the run's open question.
    async fn answer(
        &self,
        c: &Caller,
        run: RunId,
        question_id: NotificationId,
        text: String,
    ) -> Result<(), ServiceError>;
}

/// Approvals (spec 09 §6 `ApprovalService`, M2 methods).
#[async_trait]
pub trait ApprovalService: Send + Sync {
    /// Lists approval cards.
    async fn list(&self, c: &Caller, q: ApprovalQuery) -> Result<Page<ApprovalView>, ServiceError>;
    /// One card.
    async fn get(&self, c: &Caller, id: ApprovalId) -> Result<ApprovalView, ServiceError>;
    /// First decision wins; the same decision repeated returns the same view. An Allow decision while the vault
    /// is sealed is `VaultSealed` (spec 09 §7.2); a stale `expected_call_digest` is `Conflict(DigestMismatch)`.
    async fn decide(
        &self,
        c: &Caller,
        id: ApprovalId,
        req: DecisionRequest,
    ) -> Result<DecisionResult, ServiceError>;
}

/// Daemon facts (spec 09 §6 `LifecycleService`, M2 methods).
#[async_trait]
pub trait LifecycleService: Send + Sync {
    /// Starting, ok, degraded or stopping.
    fn health(&self) -> Health;
    /// Versions, boot id, start time, development build.
    fn meta(&self) -> MetaView;
}

/// Authentication rows (spec 09 §6 `AuthStore`, the bearer part used at M2). The daemon adapts spec 13's
/// `ControlStore` to it, verifies `auth_mac` on every read and returns `None` (after recording
/// `auth.mac_invalid`) for a row that fails, so the console never builds a [`Caller`] from an unverified row.
#[async_trait]
pub trait AuthStore: Send + Sync {
    /// The live row whose `token_hash` equals `token_hash`, if it verifies.
    async fn token_by_hash(
        &self,
        token_hash: [u8; 32],
    ) -> Result<Option<ApiTokenRow>, ServiceError>;
    /// Writes `last_used_at_ms` (the caller limits it to once per 60 s).
    async fn touch_token(&self, id: ApiTokenId, at_ms: i64) -> Result<(), ServiceError>;
}

/// The services the router calls (spec 09 §6 `Services`, M2 part).
#[derive(Clone)]
pub struct Services {
    /// Runs.
    pub runs: Arc<dyn RunService>,
    /// Approvals.
    pub approvals: Arc<dyn ApprovalService>,
    /// Health and meta.
    pub lifecycle: Arc<dyn LifecycleService>,
}

impl fmt::Debug for Services {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Services").finish_non_exhaustive()
    }
}

/// Everything the router needs (spec 09 §6 `ConsoleState`, M2 part; the event feed and the password hasher
/// arrive with `m7-console`).
#[derive(Clone)]
pub struct ConsoleState {
    /// The validated `[console]` table.
    pub cfg: Arc<ConsoleConfig>,
    /// Authentication rows.
    pub auth: Arc<dyn AuthStore>,
    /// The services.
    pub svc: Services,
    /// Time.
    pub clock: Arc<dyn Clock>,
    /// Request ids.
    pub ids: Arc<dyn IdGen>,
    /// Random bytes (session secrets and CSRF tokens from `m7-console`).
    pub entropy: Arc<dyn Entropy>,
}

impl fmt::Debug for ConsoleState {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ConsoleState")
            .field("cfg", &self.cfg)
            .finish_non_exhaustive()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wire_strings() {
        let kinds: Vec<_> = ConflictKind::ALL.iter().map(|k| k.as_str()).collect();
        assert_eq!(
            kinds.join(" "),
            "already_decided digest_mismatch already_exists run_terminal no_open_question provider_busy \
             terms_changed resource_in_use not_indeterminate scan_expired not_resumable not_latest_detection \
             nothing_superseded vault_quarantined",
            "spec 09 §7.1 conflict kinds, in order"
        );
        let deps = [
            Dependency::Postgres,
            Dependency::ClickHouse,
            Dependency::Provider,
            Dependency::Sandbox,
        ];
        let deps: Vec<_> = deps
            .iter()
            .chain([&Dependency::Daemon])
            .map(|d| d.as_str())
            .collect();
        assert_eq!(
            deps.join(" "),
            "postgres clickhouse provider sandbox daemon"
        );
        let e = ServiceError::Validation {
            field: "prompt",
            reason: "must not be empty",
        };
        assert_eq!(
            e.to_string(),
            "validation failed on prompt: must not be empty"
        );
    }
}
