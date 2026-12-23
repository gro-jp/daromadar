//! The evaluator (spec 07 §5, §9.3, §9.5): [`PolicyEngine`] and [`PolicyState`].
//!
//! [`PolicyEngine::evaluate`] runs spec 07 §5.1 steps 1 to 7 on the active snapshot: (1) no active policy, or
//! the sealed hold → `Deny(PolicyUnavailable)`; (2) a hard budget, and until `m4-policy` a soft token threshold,
//! → `Deny(HardBudget)`; (3) Cedar: any evaluation error → `Deny(EvaluationError)` (Cedar skips an erroring
//! policy, so an erroring forbid would otherwise stop protecting), a forbid → `Deny(Forbidden)` with every
//! satisfied forbid, no permit → `Deny(NoPermit)`; (4) obligations: one `RuleAsk` per satisfied permit with
//! `@ask`, and `TaintStepUp` from the step-up set (no `SoftBudget` until `m4-policy`); (5) grants discharge
//! matching obligations, never a Deny; (6) remaining obligations → `Ask`, none → `Allow`; (7) the full
//! [`Evaluation`]. It is synchronous and deterministic for equal inputs: it reads no clock.
//!
//! The engine starts `Unavailable` and fails closed: until a snapshot is activated, after
//! [`PolicyEngine::mark_unavailable`] (a boot load error, §9.3), and while the sealed hold is set (§9.5), every
//! evaluation is `Deny(PolicyUnavailable)`.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use arc_swap::ArcSwap;
use cedar_policy::{Authorizer, Effect, PolicyId, Schema};

use crate::bundle::{PolicyLoadError, PolicySnapshot};
use crate::config::TrustConfig;
use crate::entities::build_cedar;
use crate::matches::matches;
use crate::request::EvalInput;
use crate::schema::load_schema;
use crate::taint::{destination_trusted, needs_step_up, taint_step_up_reason};
use crate::vocab::{DenyReason, Evaluation, Obligation, ObligationKind, PolicyHash, Verdict};

/// The `policy_hash` of an evaluation made while no policy is active (all zero bytes; no bundle hashes to it).
///
/// It tells the two `Deny(PolicyUnavailable)` cases apart: an engine with no active policy records this hash,
/// while the sealed hold records the active snapshot's hash. [`is_sealed_hold`] reads that rule.
pub const NO_POLICY_HASH: PolicyHash = PolicyHash([0; 32]);

/// The audit detail of a `Deny(PolicyUnavailable)` caused by the sealed hold (spec 07 §2, §5.1 step 1).
pub const SEALED_HOLD_DETAIL: &str = "sealed_hold";

/// Whether `ev` is the sealed hold's deny (spec 07 §5.1 step 1, §9.5): `Deny(PolicyUnavailable)` with the
/// active snapshot's hash rather than [`NO_POLICY_HASH`]. The caller writes [`SEALED_HOLD_DETAIL`] into the
/// audit record when it is true. It reads only the evaluation, so it never races with
/// [`PolicyEngine::set_sealed_hold`] the way a second call to [`PolicyEngine::sealed_hold`] would.
pub fn is_sealed_hold(ev: &Evaluation) -> bool {
    matches!(ev.verdict, Verdict::Deny(DenyReason::PolicyUnavailable))
        && ev.policy_hash != NO_POLICY_HASH
}

/// The error text of a fresh engine that no snapshot was activated on yet.
pub const NOT_ACTIVATED: &str = "no policy has been activated";

/// The engine's state (spec 07 §5.2).
#[derive(Debug)]
pub enum PolicyState {
    /// A loaded snapshot is current.
    Active(Arc<PolicySnapshot>),
    /// No valid policy is active (spec 07 §9.3); every evaluation is `Deny(PolicyUnavailable)`.
    Unavailable {
        /// Why: the load error's text (file names, rule ids and Cedar diagnostics, never runtime data).
        error: String,
    },
}

/// The policy engine (spec 07 §5.2): the current state behind an `ArcSwap`, the schema parsed at
/// construction, the Cedar authorizer and the sealed-hold flag.
#[derive(Debug)]
pub struct PolicyEngine {
    state: ArcSwap<PolicyState>,
    schema: Arc<Schema>,
    authorizer: Authorizer,
    sealed_hold: AtomicBool,
}

impl PolicyEngine {
    /// Parses the schema of this build; starts `Unavailable` until [`activate`](Self::activate) is called.
    ///
    /// # Errors
    ///
    /// Only on a build defect: the schema text fails to parse or draws a warning (§9.3: the daemon refuses to
    /// start).
    pub fn new() -> Result<Self, PolicyLoadError> {
        Ok(PolicyEngine {
            state: ArcSwap::from_pointee(PolicyState::Unavailable {
                error: NOT_ACTIVATED.to_owned(),
            }),
            schema: load_schema()?,
            authorizer: Authorizer::new(),
            sealed_hold: AtomicBool::new(false),
        })
    }

    /// The schema parsed by [`new`](Self::new), for [`load`](crate::bundle::load).
    pub fn schema(&self) -> Arc<Schema> {
        Arc::clone(&self.schema)
    }

    /// Makes `snap` the current snapshot. Evaluations that already loaded the previous state finish on it;
    /// every evaluation records the hash it used.
    pub fn activate(&self, snap: PolicySnapshot) {
        self.state
            .store(Arc::new(PolicyState::Active(Arc::new(snap))));
    }

    /// Fails closed (spec 07 §9.3): the engine becomes `Unavailable` with the load error's text, and every
    /// evaluation is `Deny(PolicyUnavailable)`. The daemon never falls back to a stored version.
    pub fn mark_unavailable(&self, error: &PolicyLoadError) {
        self.state.store(Arc::new(PolicyState::Unavailable {
            error: error.to_string(),
        }));
    }

    /// The current state.
    pub fn current(&self) -> Arc<PolicyState> {
        self.state.load_full()
    }

    /// The sealed hold (spec 07 §9.5): set while the vault is sealed and the owner's compiled files differ from
    /// the active built-in snapshot. While it is set, the runtime starts no turn and `evaluate` returns
    /// `Deny(PolicyUnavailable)` (audit detail `sealed_hold`), never Allow.
    pub fn sealed_hold(&self) -> bool {
        self.sealed_hold.load(Ordering::SeqCst)
    }

    /// Sets or clears the sealed hold. The hold is not recorded anywhere; the built-in row stays the recorded
    /// active version.
    pub fn set_sealed_hold(&self, on: bool) {
        self.sealed_hold.store(on, Ordering::SeqCst);
    }

    /// Spec 07 §5.1 steps 1 to 7 (module docs). Grants come from `inp.grants`, loaded by the caller with
    /// `GrantStore::candidates` just before the call; only `inp.execution_recheck` lets a once grant match.
    ///
    /// Both step 1 denies are `Deny(PolicyUnavailable)`: with no active policy the `policy_hash` is
    /// [`NO_POLICY_HASH`], under the sealed hold it is the active snapshot's hash; [`is_sealed_hold`] tells
    /// them apart for the audit detail.
    pub fn evaluate(&self, inp: &EvalInput<'_>) -> Evaluation {
        let state = self.state.load_full();
        let snap = match &*state {
            PolicyState::Active(snap) => snap,
            PolicyState::Unavailable { .. } => {
                let no_trust = TrustConfig {
                    origins: BTreeSet::new(),
                    tool_origins: BTreeSet::new(),
                };
                let trusted = destination_trusted(&inp.request.binding, inp.run, &no_trust);
                return denied(
                    inp,
                    NO_POLICY_HASH,
                    trusted,
                    DenyReason::PolicyUnavailable,
                    Vec::new(),
                );
            }
        };
        let trusted = destination_trusted(&inp.request.binding, inp.run, &snap.config().trust);
        let deny = |reason: DenyReason| denied(inp, snap.hash(), trusted, reason, Vec::new());
        // Step 1: the sealed hold.
        if self.sealed_hold() {
            return deny(DenyReason::PolicyUnavailable);
        }
        // Step 2: hard budgets (and, until m4-policy, the soft thresholds).
        if let Some((kind, used, limit)) = snap.config().budgets.hard_exceeded(inp.budget) {
            return deny(DenyReason::HardBudget { kind, used, limit });
        }
        // Step 3: Cedar.
        let (request, entities) = match build_cedar(snap.schema(), inp, trusted) {
            Ok(built) => built,
            Err(detail) => {
                return deny(DenyReason::InvalidRequest {
                    detail: detail.to_owned(),
                });
            }
        };
        let response = self
            .authorizer
            .is_authorized(&request, snap.policies(), &entities);
        let diagnostics = response.diagnostics();
        let errors = diagnostics.errors().count();
        if errors > 0 {
            return deny(DenyReason::EvaluationError { count: errors });
        }
        let reason: Vec<PolicyId> = diagnostics.reason().cloned().collect();
        let determining = snap.rule_refs(&reason);
        if response.decision() == cedar_policy::Decision::Deny {
            let forbids = snap.rule_ids_of(&reason, Effect::Forbid);
            let why = if forbids.is_empty() {
                DenyReason::NoPermit
            } else {
                DenyReason::Forbidden { rule_ids: forbids }
            };
            return denied(inp, snap.hash(), trusted, why, determining);
        }
        // Step 4: obligations, deduplicated by kind and sorted.
        let mut raised: BTreeMap<ObligationKind, Obligation> = BTreeMap::new();
        for policy in &reason {
            if let Some(text) = snap.ask_text(policy) {
                let rule_id = snap
                    .rule_id(policy)
                    .map_or_else(|| policy.to_string(), str::to_owned);
                let kind = ObligationKind::RuleAsk { rule_id };
                raised.entry(kind.clone()).or_insert(Obligation {
                    kind,
                    reason: text.to_owned(),
                    soft_threshold: None,
                });
            }
        }
        let req = inp.request;
        if needs_step_up(req.action, &req.binding, inp.run, &snap.config().trust) {
            raised.insert(
                ObligationKind::TaintStepUp,
                Obligation {
                    kind: ObligationKind::TaintStepUp,
                    reason: taint_step_up_reason(inp.run.taint),
                    soft_threshold: None,
                },
            );
        }
        // No SoftBudget until m4-policy: a crossed soft threshold already denied at step 2 (§12.2).
        // Step 5: grants.
        let mut remaining = Vec::new();
        let mut discharged = Vec::new();
        for ob in raised.values() {
            match inp.grants.iter().find(|g| matches(g, ob, inp)) {
                Some(g) => discharged.push((ob.kind.clone(), g.id)),
                None => remaining.push(ob.clone()),
            }
        }
        // Steps 6 and 7.
        let verdict = if remaining.is_empty() {
            Verdict::Allow
        } else {
            Verdict::Ask(remaining)
        };
        Evaluation {
            verdict,
            policy_hash: snap.hash(),
            determining,
            raised: raised.into_values().collect(),
            discharged,
            budget: *inp.budget,
            taint: inp.run.taint,
            destination_trusted: trusted,
        }
    }
}

fn denied(
    inp: &EvalInput<'_>,
    hash: PolicyHash,
    trusted: bool,
    reason: DenyReason,
    determining: Vec<crate::vocab::RuleRef>,
) -> Evaluation {
    Evaluation {
        verdict: Verdict::Deny(reason),
        policy_hash: hash,
        determining,
        raised: Vec::new(),
        discharged: Vec::new(),
        budget: *inp.budget,
        taint: inp.run.taint,
        destination_trusted: trusted,
    }
}

#[cfg(test)]
pub(crate) mod tests;
