//! Re-evaluation before an approved call executes (spec 07 §13.4): [`ReevalOutcome`] and
//! [`PolicyEngine::reevaluate_for_execution`].
//!
//! Spec 12 runs it for every approved `tool` approval, inline and after the turn, inside the body that executes
//! the call, so a grant revoked, a policy tightened or a page navigated in the meantime is seen. The caller
//! re-binds the stored arguments, recomputes the call digest and builds the input with fresh run facts, budget
//! counters and candidate grants and `execution_recheck = true` (step 2); the claim's compare-and-swap and the
//! once-grant consumption are the store's (steps 3 and 5).

use daromadar_types::GrantId;

use crate::approval::{ApprovalKind, ApprovalState, ApprovalView};
use crate::engine::PolicyEngine;
use crate::request::EvalInput;
use crate::vocab::{DenyReason, Evaluation, Obligation, Verdict};

/// The answer of the re-evaluation before execution (spec 07 §13.4).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ReevalOutcome {
    /// Execute; consume these once-grants in the claiming transaction.
    Proceed {
        /// The discharging grants with `uses_remaining = Some(1)`.
        consume: Vec<GrantId>,
    },
    /// Do not execute: the current policy denies (a new forbid, a hard budget, a revoked grant's rule …), or
    /// the input is not a valid re-check of this approval.
    Blocked {
        /// Why.
        reason: DenyReason,
    },
    /// Do not execute; ask again for these obligations (e.g. the taint grew after the approval).
    NeedsNewApproval {
        /// The obligations no grant discharges.
        obligations: Vec<Obligation>,
    },
    /// The recomputed call digest differs from the approved one.
    BindingChanged,
}

/// The fixed details of a `Blocked` re-check whose input does not belong to the approval.
mod detail {
    pub(super) const NOT_TOOL: &str = "the approval is not a tool approval";
    pub(super) const NOT_APPROVED: &str = "the approval is not approved";
    pub(super) const OTHER_CALL: &str = "the re-check is for another workspace, actor, run or call";
    pub(super) const NOT_RECHECK: &str = "the input is not marked as the re-check before execution";
}

/// The checks before evaluation: the input must be this approved tool approval's re-check (fail closed:
/// `Blocked`), and its recomputed digest must equal the approved one (`BindingChanged`, §13.4 step 4).
fn precheck(inp: &EvalInput<'_>, approval: &ApprovalView) -> Option<ReevalOutcome> {
    let blocked = |detail: &str| {
        Some(ReevalOutcome::Blocked {
            reason: DenyReason::InvalidRequest {
                detail: detail.to_owned(),
            },
        })
    };
    let req = inp.request;
    if approval.kind != ApprovalKind::Tool {
        return blocked(detail::NOT_TOOL);
    }
    if approval.state != ApprovalState::Approved {
        return blocked(detail::NOT_APPROVED);
    }
    if approval.workspace_id != req.workspace_id
        || approval.actor_id != req.actor_id
        || approval.run_id != req.run_id
        || approval.call_id.is_none()
        || approval.call_id != req.call_id
    {
        return blocked(detail::OTHER_CALL);
    }
    if !inp.execution_recheck {
        return blocked(detail::NOT_RECHECK);
    }
    if approval.call_digest.is_none() || req.call_digest != approval.call_digest {
        return Some(ReevalOutcome::BindingChanged);
    }
    None
}

impl ReevalOutcome {
    /// Maps an evaluation of the re-check input to the outcome (§13.4 step 4): `Deny` → `Blocked`, `Ask` →
    /// `NeedsNewApproval`, `Allow` → `Proceed` with the once-grants among the discharging grants. The checks of
    /// [`PolicyEngine::reevaluate_for_execution`] apply first. For a caller that also needs the evaluation (the
    /// audit record, the claim's basis): evaluate once with [`PolicyEngine::evaluate`], then call this.
    pub fn from_evaluation(
        inp: &EvalInput<'_>,
        approval: &ApprovalView,
        evaluation: &Evaluation,
    ) -> ReevalOutcome {
        if let Some(outcome) = precheck(inp, approval) {
            return outcome;
        }
        match &evaluation.verdict {
            Verdict::Deny(reason) => ReevalOutcome::Blocked {
                reason: reason.clone(),
            },
            Verdict::Ask(remaining) => ReevalOutcome::NeedsNewApproval {
                obligations: remaining.clone(),
            },
            Verdict::Allow => {
                let mut consume: Vec<GrantId> = evaluation
                    .discharged
                    .iter()
                    .map(|(_, id)| *id)
                    .filter(|id| {
                        inp.grants
                            .iter()
                            .any(|g| g.id == *id && g.uses_remaining == Some(1))
                    })
                    .collect();
                consume.dedup();
                ReevalOutcome::Proceed { consume }
            }
        }
    }
}

impl PolicyEngine {
    /// The re-evaluation before an approved call executes (spec 07 §13.4 step 4). Fails closed with `Blocked`
    /// unless `approval` is an approved `tool` approval of the same workspace, actor, run and call as
    /// `inp.request` and `inp.execution_recheck` is set; `BindingChanged` when `inp.request.call_digest` differs
    /// from `approval.call_digest`; otherwise [`evaluate`](Self::evaluate) with the current snapshot, mapped by
    /// [`ReevalOutcome::from_evaluation`]. The audit hold is not an input here (spec 12 checks it before).
    pub fn reevaluate_for_execution(
        &self,
        inp: &EvalInput<'_>,
        approval: &ApprovalView,
    ) -> ReevalOutcome {
        if let Some(outcome) = precheck(inp, approval) {
            return outcome;
        }
        ReevalOutcome::from_evaluation(inp, approval, &self.evaluate(inp))
    }
}

#[cfg(test)]
mod tests {
    use daromadar_types::{ApprovalId, TaintSet};

    use super::*;
    use crate::action::PolicyAction;
    use crate::budget::BudgetView;
    use crate::engine::tests::{
        DIGEST, NOW, ask, call_id, clean, engine, forbid, once_grant, permit, request, rule_ask,
        rules, run_grant, tainted, web, workspace,
    };
    use crate::grants::{Grant, GrantConstraint};
    use crate::request::PolicyRequest;
    use crate::vocab::{ObligationKind, PolicyHash};

    fn approval(action: PolicyAction) -> ApprovalView {
        let req = request(action, workspace(None));
        ApprovalView {
            approval_id: ApprovalId::from_uuid(uuid::Uuid::from_u128(77)),
            workspace_id: req.workspace_id,
            actor_id: req.actor_id,
            run_id: req.run_id,
            kind: ApprovalKind::Tool,
            call_id: req.call_id,
            call_digest: Some(DIGEST),
            action,
            binding: Some(req.binding),
            egress_origin: None,
            budget_threshold: None,
            obligations: Vec::new(),
            taint_at_request: TaintSet::EMPTY,
            policy_hash: PolicyHash([1; 32]),
            state: ApprovalState::Approved,
            deadline_ms: NOW + 1_000,
        }
    }

    fn recheck(
        e: &PolicyEngine,
        req: &PolicyRequest,
        run: &crate::request::RunPolicyState,
        grants: &[Grant],
        a: &ApprovalView,
    ) -> ReevalOutcome {
        e.reevaluate_for_execution(
            &EvalInput {
                request: req,
                run,
                budget: &BudgetView::default(),
                grants,
                now_ms: NOW,
                execution_recheck: true,
            },
            a,
        )
    }

    #[test]
    fn proceed_consumes_only_once_grants() {
        let e = engine(&rules(&[&ask("a", "dev_effect"), &ask("b", "dev_effect")]));
        let req = request(PolicyAction::DevEffect, workspace(None));
        let once = once_grant(1, rule_ask("a"), PolicyAction::DevEffect, call_id());
        let run_scoped = run_grant(
            2,
            "b",
            PolicyAction::DevEffect,
            GrantConstraint::AnyResource,
        );
        let a = approval(PolicyAction::DevEffect);
        assert_eq!(
            recheck(&e, &req, &clean(), &[once.clone(), run_scoped], &a),
            ReevalOutcome::Proceed {
                consume: vec![once.id]
            }
        );
        // A plain permit needs no grant and consumes nothing.
        let e = engine(&permit("p", "dev_effect"));
        assert_eq!(
            recheck(&e, &req, &clean(), &[], &a),
            ReevalOutcome::Proceed { consume: vec![] }
        );
    }

    #[test]
    fn blocked_needs_new_approval_and_binding_changed() {
        let req = request(PolicyAction::DevEffect, workspace(None));
        let once = once_grant(1, rule_ask("a"), PolicyAction::DevEffect, call_id());
        let a = approval(PolicyAction::DevEffect);
        // A forbid added after the approval.
        let e = engine(&rules(&[
            &ask("a", "dev_effect"),
            &forbid("f", "dev_effect"),
        ]));
        assert_eq!(
            recheck(&e, &req, &clean(), std::slice::from_ref(&once), &a),
            ReevalOutcome::Blocked {
                reason: DenyReason::Forbidden {
                    rule_ids: vec!["f".into()]
                }
            }
        );
        // The taint grew after the approval: the step-up is new.
        let e = engine(&ask("a", "dev_effect"));
        match recheck(&e, &req, &tainted(), std::slice::from_ref(&once), &a) {
            ReevalOutcome::NeedsNewApproval { obligations } => {
                assert_eq!(
                    obligations
                        .iter()
                        .map(|o| o.kind.clone())
                        .collect::<Vec<_>>(),
                    [ObligationKind::TaintStepUp]
                );
            }
            other => panic!("{other:?}"),
        }
        // The recomputed digest differs (the page navigated, the binding moved).
        let mut moved = req.clone();
        moved.call_digest = Some([0x01; 32]);
        assert_eq!(
            recheck(&e, &moved, &clean(), std::slice::from_ref(&once), &a),
            ReevalOutcome::BindingChanged
        );
        moved.call_digest = None;
        assert_eq!(
            recheck(&e, &moved, &clean(), std::slice::from_ref(&once), &a),
            ReevalOutcome::BindingChanged
        );
        let mut no_digest = a.clone();
        no_digest.call_digest = None;
        assert_eq!(
            recheck(&e, &req, &clean(), &[once], &no_digest),
            ReevalOutcome::BindingChanged
        );
    }

    #[test]
    fn input_that_is_not_this_approvals_recheck_is_blocked() {
        let e = engine(&permit("p", "http_mutate"));
        let req = request(
            PolicyAction::HttpMutate,
            web("https://api.linear.app", "POST"),
        );
        let base = approval(PolicyAction::HttpMutate);
        let invalid = |o: ReevalOutcome| {
            matches!(
                o,
                ReevalOutcome::Blocked {
                    reason: DenyReason::InvalidRequest { .. }
                }
            )
        };
        let mut egress = base.clone();
        egress.kind = ApprovalKind::Egress;
        assert!(invalid(recheck(&e, &req, &clean(), &[], &egress)));
        for state in [
            ApprovalState::Pending,
            ApprovalState::Rejected,
            ApprovalState::Expired,
            ApprovalState::Cancelled,
        ] {
            let mut a = base.clone();
            a.state = state;
            assert!(invalid(recheck(&e, &req, &clean(), &[], &a)), "{state}");
        }
        let mut other_call = base.clone();
        other_call.call_id = Some(daromadar_types::CallId::from_uuid(uuid::Uuid::from_u128(5)));
        assert!(invalid(recheck(&e, &req, &clean(), &[], &other_call)));
        let mut no_call = base.clone();
        no_call.call_id = None;
        assert!(invalid(recheck(&e, &req, &clean(), &[], &no_call)));
        let mut other_run = base.clone();
        other_run.run_id = daromadar_types::RunId::from_uuid(uuid::Uuid::from_u128(5));
        assert!(invalid(recheck(&e, &req, &clean(), &[], &other_run)));
        let not_recheck = e.reevaluate_for_execution(
            &EvalInput {
                request: &req,
                run: &clean(),
                budget: &BudgetView::default(),
                grants: &[],
                now_ms: NOW,
                execution_recheck: false,
            },
            &base,
        );
        assert!(invalid(not_recheck));
        // The same checks apply to an outcome built from an evaluation made elsewhere.
        let inp = EvalInput {
            request: &req,
            run: &clean(),
            budget: &BudgetView::default(),
            grants: &[],
            now_ms: NOW,
            execution_recheck: true,
        };
        let ev = e.evaluate(&inp);
        assert!(invalid(ReevalOutcome::from_evaluation(&inp, &egress, &ev)));
        assert_eq!(
            ReevalOutcome::from_evaluation(&inp, &base, &ev),
            ReevalOutcome::Proceed { consume: vec![] }
        );
    }
}
