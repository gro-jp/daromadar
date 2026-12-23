//! Policy vocabulary, grants, budgets and policy versions for daromadar (spec 07).
//!
//! `daromadar-policy` decides, for every tool call and every egress connection, whether the action is
//! allowed, needs the owner's approval, or is denied. It holds the shared vocabulary, the stores and the
//! Cedar engine; the `policy.toml` compiler builds on them:
//!
//! | module | contents (spec 07) |
//! |---|---|
//! | [`schema`] | [`SCHEMA_TEXT`](schema::SCHEMA_TEXT), [`schema_text`](schema::schema_text), [`load_schema`](schema::load_schema) (§3) |
//! | [`config`] | `policy.toml` types ([`PolicyToml`](config::PolicyToml)), the M2 refusals, [`PolicyConfig`] and its canonical encoding (§6.1, §6.2, §8.4) |
//! | [`bundle`] | [`CompiledBundle`], [`load`], [`PolicySnapshot`], [`PolicyLoadError`] (§8.2, §8.3) |
//! | [`hash`](mod@hash) | the policy hash and [`COMPILER_VERSION`] (§8.4) |
//! | [`engine`] | [`PolicyEngine`] (`evaluate`, the sealed hold), [`PolicyState`], [`is_sealed_hold`] (§5, §9.3, §9.5) |
//! | [`reeval`] | [`ReevalOutcome`], `PolicyEngine::reevaluate_for_execution` (§13.4) |
//! | [`taint`] | the step-up set and `destination_trusted` (§10.3, §10.4) |
//! | [`entities`], [`context`] | Cedar entities, context and request of one evaluation (§4.2, §4.3) |
//! | [`action`] | [`PolicyAction`], the Cedar action names (§2, §3) |
//! | [`vocab`] | [`Verdict`], [`Obligation`], [`ObligationKind`], [`DenyReason`], [`BudgetKind`], [`RuleRef`], [`Evaluation`], [`PolicyHash`], [`Decision`], [`DecisionError`] (§2) |
//! | [`request`] | [`PolicyRequest`], [`ResourceBinding`], [`NormOrigin`], [`RunPolicyState`], [`EvalInput`] (§4.1, §5.2) |
//! | [`grants`] | [`Grant`], [`GrantScope`], [`GrantConstraint`], [`grant_digest`], [`GrantStore`], [`GrantQuery`], [`GrantFilter`], [`GrantConfig`] (§11) |
//! | [`matches`](mod@matches) | [`matches()`], rules 1 to 9 of §11.2 |
//! | [`approval`] | [`ApprovalView`], [`ApprovalKind`], [`ApprovalState`], [`HandlerSummary`], [`ApprovalConfig`] (§11.4, §13) |
//! | [`budget`] | [`BudgetConfig`], [`BudgetView`], [`BudgetStore`], reservations, [`ToolOutcomeClass`] (§12) |
//! | [`versions`] | [`PolicyVersionStore`], [`NewPolicyVersion`], [`PolicyVersionInfo`], [`version_digest`] (§9.1, §9.5) |
//! | [`facts`] | [`PolicyAuditFact`], the audit facts the stores record (§15) |
//! | [`error`] | [`StoreError`], [`ConsumeError`] (§2) |
//! | [`mem`] | [`MemGrantStore`], [`MemBudgetStore`], [`MemPolicyVersionStore`] and their state structs |
//! | `contract` | the store contract macros (feature `test-util`) |
//!
//! The crate is pure: it performs no file, network or database I/O (spec 00 §2 row 20). Control-row MACs
//! are computed behind [`daromadar_types::control_mac::ControlMacKey`], never here (§9.5).
#![forbid(unsafe_code)]
#![warn(missing_docs)]

#[macro_use]
mod macros;
mod hex;

pub mod action;
pub mod approval;
pub mod budget;
pub mod bundle;
pub mod config;
pub mod context;
#[cfg(any(test, feature = "test-util"))]
pub mod contract;
pub mod engine;
pub mod entities;
pub mod error;
pub mod facts;
pub mod grants;
pub mod hash;
pub mod matches;
pub mod mem;
pub mod reeval;
pub mod request;
pub mod schema;
pub mod taint;
pub mod versions;
pub mod vocab;

pub use action::PolicyAction;
pub use approval::{ApprovalConfig, ApprovalKind, ApprovalState, ApprovalView, HandlerSummary};
pub use budget::{
    AuxKey, BudgetConfig, BudgetStore, BudgetView, ChargedUsage, InvalidAuxKey, OrphanScope,
    ReconcileOutcome, ReservationState, ReserveOutcome, ReserveRequest, ToolOutcomeClass,
    TurnBudgetVerdict,
};
pub use bundle::{CompiledBundle, PolicyLoadError, PolicySnapshot, RuleMeta, load};
pub use config::{LintConfig, PolicyConfig, TrustConfig};
pub use engine::{NO_POLICY_HASH, PolicyEngine, PolicyState, SEALED_HOLD_DETAIL, is_sealed_hold};
pub use error::{ConsumeError, ParseEnumError, StoreError};
pub use facts::PolicyAuditFact;
pub use grants::{
    Grant, GrantConfig, GrantConstraint, GrantFilter, GrantQuery, GrantScope, GrantScopeKind,
    GrantStore, grant_digest,
};
pub use hash::{COMPILER_VERSION, policy_hash};
pub use matches::matches;
pub use mem::{MemBudgetStore, MemGrantStore, MemPolicyVersionStore};
pub use reeval::ReevalOutcome;
pub use request::{
    ConnSource, EvalInput, HandleView, InvalidOrigin, MemoryOp, NormOrigin, PolicyRequest,
    ResourceBinding, RunPolicyState, ScheduleOp,
};
pub use taint::needs_step_up;
pub use versions::{
    ActivationSource, NewPolicyVersion, PolicyVersionInfo, PolicyVersionStore, StoredPolicyVersion,
    version_digest,
};
pub use vocab::{
    BudgetKind, Decision, DecisionError, DenyReason, Evaluation, Obligation, ObligationKind,
    ParsePolicyHashError, PolicyHash, RuleOrigin, RuleRef, Verdict,
};
