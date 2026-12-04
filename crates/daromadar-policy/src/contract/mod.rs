//! The store contracts of spec 07 (Tests G5, B4 to B6, V2, V3, `soft_threshold_breaker_open_once`):
//! [`assert_grant_store_contract!`](crate::assert_grant_store_contract),
//! [`assert_budget_store_contract!`](crate::assert_budget_store_contract) and
//! [`assert_policy_version_store_contract!`](crate::assert_policy_version_store_contract).
//!
//! Compiled under `cfg(test)` and feature `test-util` (spec 00 §3.4). Every case is an
//! `async fn(&dyn <Env>)`; a macro generates one `#[test]` per case, each with a fresh environment. The
//! same cases run against the mem stores of this crate in its fast tier, against spec 13's
//! `MemControlStore`, and against `daromadar-store-pg` in the integration tier, so the stores agree on
//! every rule of spec 07 §9.5, §11.5, §11.6 and §12.3.
//!
//! An environment provides the store, the fixture rows a PostgreSQL store needs for its foreign keys
//! (workspace and owner, runs, calls, turn attempts, an actor), direct row edits for the MAC cases (as
//! `daromadar_owner` would make them; spec 14 ADV-04a) and the audit facts the store recorded.
//!
//! Usage (`$make_env` is evaluated and awaited once per case; `None` skips the case, e.g. when the
//! integration database is not configured):
//!
//! ```text
//! daromadar_policy::assert_grant_store_contract!(async { Some(MyEnv::new()) });
//! // PostgreSQL needs a tokio runtime: name a runner, `fn(CaseFuture<'_>)`.
//! daromadar_policy::assert_budget_store_contract!(PgEnv::create(), runner = tokio_runner);
//! ```
//!
//! The default runner, [`block_on`], is a minimal executor for stores whose futures complete without an
//! I/O reactor (the mem stores). Concurrency cases use `futures::future::join_all`, so a PostgreSQL store
//! sees real interleaving across its pool connections.

use std::fmt;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll, Wake, Waker};

use daromadar_types::{
    ActorId, CallId, GrantId, PolicyVersionId, RunId, TaintSet, TurnId, WorkspaceId,
};

use crate::action::PolicyAction;
use crate::budget::BudgetStore;
use crate::facts::PolicyAuditFact;
use crate::grants::{GrantConstraint, GrantStore};
use crate::versions::PolicyVersionStore;

mod budget;
mod grants;
mod versions;

/// Where the contract cases' clocks start: 2026-01-01T00:00:00Z (the `created_at_ms` of spec 07's GD1).
pub const CONTRACT_START_MS: i64 = 1_767_225_600_000;

/// The future of one case.
pub type CaseFuture<'a> = Pin<Box<dyn Future<Output = ()> + 'a>>;

/// Runs one case's future to completion (the default is [`block_on`]; PostgreSQL environments pass a
/// function that builds a tokio runtime).
pub type Runner = fn(CaseFuture<'_>);

/// A workspace and its owner actor (the grant's `actor_id` and `created_by`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Owner {
    /// The workspace.
    pub workspace_id: WorkspaceId,
    /// Its owner actor.
    pub actor_id: ActorId,
}

/// A direct edit of a stored grant row (spec 07 Tests G5's MAC cases). Each edit stays inside spec 13's
/// `CHECK`s on `daromadar.grants`, so a PostgreSQL environment can make it as `daromadar_owner` (with the
/// guard trigger disabled for the edit; `ControlMac(None)` also needs the column's `NOT NULL` dropped in
/// the test database).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum GrantTamper {
    /// `cedar_action`.
    Action(PolicyAction),
    /// `resource_constraint`, to the serde form of another constraint of the same kind.
    Constraint(GrantConstraint),
    /// `resource_constraint`, to this raw JSON text (an object whose `kind` is a known kind).
    ConstraintJson(String),
    /// `scope = 'permanent'` and `run_id = NULL`, on a RuleAsk run grant.
    MakePermanent,
    /// `run_id`, to another existing run of the workspace.
    RunId(RunId),
    /// `expires_at_ms`.
    ExpiresAt(Option<i64>),
    /// `taint_snapshot`, on a TaintStepUp grant (non-empty).
    TaintSnapshot(TaintSet),
    /// The stored `grant_digest` column.
    GrantDigest([u8; 32]),
    /// `control_mac`.
    ControlMac(Option<[u8; 32]>),
    /// `revoked_at_ms`, `revoked_by_actor_id` and `revoke_reason` cleared (a mutable column, not covered).
    Unrevoke,
    /// `uses_remaining = 1` and `consumed_by_call_id = NULL` on a once grant (mutable, not covered).
    ResetConsumed,
}

/// A direct edit of a stored `policy_versions` row (spec 07 Tests V3's MAC case).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PolicyVersionTamper {
    /// `cedar_text`.
    CedarText(String),
    /// `source_toml`.
    SourceToml(String),
    /// `cedar_files`.
    CedarFiles(Vec<(String, String)>),
    /// `control_mac`.
    ControlMac(Option<[u8; 32]>),
}

/// What a grant store under contract test provides.
#[async_trait::async_trait]
pub trait GrantContractEnv: Send + Sync {
    /// The store under test (fresh for every case), built with the environment's control-MAC key.
    fn store(&self) -> Arc<dyn GrantStore>;
    /// Seals (`true`) or unseals the store's control-MAC key.
    fn set_sealed(&self, sealed: bool);
    /// A fresh id (UUIDv7) for grants and approvals.
    fn new_id(&self) -> uuid::Uuid;
    /// A fresh workspace with an enabled owner actor.
    async fn owner(&self) -> Owner;
    /// A fresh run of that owner.
    async fn run(&self, owner: &Owner) -> RunId;
    /// A fresh call of that run (the target of a once grant's `once_call_id`).
    async fn call(&self, owner: &Owner, run: RunId) -> CallId;
    /// Edits a stored row directly.
    async fn tamper(&self, grant: GrantId, edit: GrantTamper);
    /// Every audit fact the store recorded so far, in order.
    async fn facts(&self) -> Vec<PolicyAuditFact>;
}

/// What a budget store under contract test provides.
#[async_trait::async_trait]
pub trait BudgetContractEnv: Send + Sync {
    /// The store under test (fresh for every case).
    fn store(&self) -> Arc<dyn BudgetStore>;
    /// A fresh id (UUIDv7) for reservations.
    fn new_id(&self) -> uuid::Uuid;
    /// A fresh run with zero budget counters.
    async fn run(&self) -> RunId;
    /// A fresh turn attempt (`attempt` ≥ 1) of that run, for a reservation's `turn_id`.
    async fn attempt(&self, run: RunId, attempt: u32) -> TurnId;
    /// Every audit fact the store recorded so far, in order.
    async fn facts(&self) -> Vec<PolicyAuditFact>;
}

/// What a policy version store under contract test provides.
#[async_trait::async_trait]
pub trait PolicyVersionContractEnv: Send + Sync {
    /// The store under test (fresh for every case), built with the environment's control-MAC key.
    fn store(&self) -> Arc<dyn PolicyVersionStore>;
    /// Seals (`true`) or unseals the store's control-MAC key.
    fn set_sealed(&self, sealed: bool);
    /// An actor that may load policies (`loaded_by_actor_id`).
    async fn actor(&self) -> ActorId;
    /// Edits a stored row directly.
    async fn tamper(&self, id: PolicyVersionId, edit: PolicyVersionTamper);
    /// Every audit fact the store recorded so far, in order.
    async fn facts(&self) -> Vec<PolicyAuditFact>;
}

struct ThreadWaker(std::thread::Thread);

impl Wake for ThreadWaker {
    fn wake(self: Arc<Self>) {
        self.0.unpark();
    }
}

/// Polls `fut` to completion on the current thread, parking between polls. Enough for futures that are
/// woken by other threads or complete at once (the mem stores); it drives no I/O reactor or timer.
pub fn block_on<F: Future>(fut: F) -> F::Output {
    let mut fut = std::pin::pin!(fut);
    let waker = Waker::from(Arc::new(ThreadWaker(std::thread::current())));
    let mut cx = Context::from_waker(&waker);
    loop {
        match fut.as_mut().poll(&mut cx) {
            Poll::Ready(v) => return v,
            Poll::Pending => std::thread::park(),
        }
    }
}

/// The default [`Runner`]: [`block_on`].
pub fn default_runner(fut: CaseFuture<'_>) {
    block_on(fut);
}

/// Runs one grant case: awaits `make` (a `None` environment skips the case), then the case. Called by
/// the code [`assert_grant_store_contract!`](crate::assert_grant_store_contract) generates.
pub fn run_grant_case<E, F>(
    runner: Runner,
    make: F,
    case: impl for<'a> FnOnce(&'a dyn GrantContractEnv) -> CaseFuture<'a>,
) where
    E: GrantContractEnv,
    F: Future<Output = Option<E>>,
{
    runner(Box::pin(async move {
        if let Some(env) = make.await {
            case(&env).await;
        }
    }));
}

/// Runs one budget case (see [`run_grant_case`]).
pub fn run_budget_case<E, F>(
    runner: Runner,
    make: F,
    case: impl for<'a> FnOnce(&'a dyn BudgetContractEnv) -> CaseFuture<'a>,
) where
    E: BudgetContractEnv,
    F: Future<Output = Option<E>>,
{
    runner(Box::pin(async move {
        if let Some(env) = make.await {
            case(&env).await;
        }
    }));
}

/// Runs one policy version case (see [`run_grant_case`]).
pub fn run_version_case<E, F>(
    runner: Runner,
    make: F,
    case: impl for<'a> FnOnce(&'a dyn PolicyVersionContractEnv) -> CaseFuture<'a>,
) where
    E: PolicyVersionContractEnv,
    F: Future<Output = Option<E>>,
{
    runner(Box::pin(async move {
        if let Some(env) = make.await {
            case(&env).await;
        }
    }));
}

/// The contract cases, one `async fn(&dyn <Env>)` each (generated tests call them by name).
#[doc(hidden)]
pub mod cases {
    pub use super::budget::*;
    pub use super::grants::*;
    pub use super::versions::*;
}

/// Unwraps a result or option inside a contract case, panicking with `what` and the error (the cases are
/// test code compiled outside `cfg(test)`, where `unwrap` is denied).
pub(crate) trait Must<T> {
    /// The value, or a panic naming `what`.
    fn must(self, what: &str) -> T;
}

impl<T, E: fmt::Display> Must<T> for Result<T, E> {
    #[track_caller]
    fn must(self, what: &str) -> T {
        match self {
            Ok(v) => v,
            Err(e) => panic!("{what}: {e}"),
        }
    }
}

impl<T> Must<T> for Option<T> {
    #[track_caller]
    fn must(self, what: &str) -> T {
        match self {
            Some(v) => v,
            None => panic!("{what}: missing"),
        }
    }
}

/// The facts recorded after the first `before` ones.
pub(crate) fn since(all: Vec<PolicyAuditFact>, before: usize) -> Vec<PolicyAuditFact> {
    all.into_iter().skip(before).collect()
}

#[cfg(test)]
mod tests;
