//! Approval cards and decisions (spec 09 §5 "Approval card content", §7.2, §7.3).

use super::common::{Sha256Digest, taint_names};
use daromadar_types::{ActorId, ApprovalId, CallId, GrantId, ProviderId, RunId, TaintSet};
use serde::{Deserialize, Serialize};

/// The milestone that builds the `allow_for_run` and `always_allow_scoped` decisions; until then the API
/// answers them with 422 `decision_not_offered` (spec 09 §7.2).
pub const RUN_AND_ALWAYS_DECISIONS_MILESTONE: &str = "m4-policy";

/// An approval's state.
#[derive(Copy, Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ApprovalState {
    /// Waits for the owner.
    Pending,
    /// An Allow decision was taken.
    Approved,
    /// The owner denied it.
    Rejected,
    /// Its deadline passed.
    Expired,
    /// Closed by a cancel or the run's end.
    Cancelled,
}

/// The four decisions (spec 09 §7.3 `DecisionRequest`).
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DecisionKind {
    /// This call, once.
    AllowOnce,
    /// Calls like it for the rest of the run (from `m4-policy`).
    AllowForRun,
    /// A permanent, scoped grant (from `m4-policy`).
    AlwaysAllowScoped,
    /// No; the feedback goes to the model.
    Deny,
}

impl DecisionKind {
    /// `true` for the decisions this build offers; the others get 422 `decision_not_offered` naming
    /// [`RUN_AND_ALWAYS_DECISIONS_MILESTONE`].
    pub const fn offered(self) -> bool {
        matches!(self, DecisionKind::AllowOnce | DecisionKind::Deny)
    }
}

/// The tool handler's summary of the call (spec 16 §7.3), rendered as escaped text.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ApprovalSummary {
    /// One line.
    pub title: String,
    /// Key/value pairs, written `[["key", "value"]]`.
    pub details: Vec<(String, String)>,
}

/// One obligation of the card (spec 07 §2).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ObligationView {
    /// An `@ask` rule matched.
    RuleAsk {
        /// The rule.
        rule_id: String,
        /// Its `@ask` reason.
        reason: String,
    },
    /// The run is tainted and the action needs a post-taint approval.
    TaintStepUp {
        /// The run's taint.
        #[serde(with = "taint_names")]
        taint: TaintSet,
    },
    /// A soft budget threshold was crossed.
    SoftBudget {
        /// The budget's name.
        budget: String,
        /// Used so far.
        used: u64,
        /// Its limit.
        limit: u64,
    },
}

/// The exact grant an `always_allow_scoped` decision would create.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AlwaysScopeView {
    /// The obligation kind it discharges.
    pub obligation_kind: String,
    /// The rule, if any.
    pub rule_id: Option<String>,
    /// The Cedar action.
    pub action: String,
    /// The resource constraint (spec 07 §11).
    pub resource_constraint: serde_json::Value,
}

/// An advisory tribunal verdict (brief §7; labelled advisory when shown).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TribunalVerdictView {
    /// The reviewing provider.
    pub provider: ProviderId,
    /// `approve`, `reject` or `abstain`.
    pub verdict: String,
    /// Its summary, untrusted text.
    pub summary: String,
}

/// The decision taken on a card.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DecidedView {
    /// The decision.
    pub decision: DecisionKind,
    /// Who took it.
    pub by_actor_id: ActorId,
    /// When.
    pub at_ms: i64,
    /// The deny feedback.
    pub feedback: Option<String>,
    /// The grant it created.
    pub grant_id: Option<GrantId>,
    /// The audit `seq` of `approval.decided`.
    pub audit_seq: u64,
}

/// One approval card (spec 09 §7.3), rendered from the stored intent.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ApprovalView {
    /// The approval.
    pub approval_id: ApprovalId,
    /// Its run.
    pub run_id: RunId,
    /// The ledger row it covers.
    pub call_id: Option<CallId>,
    /// Its state.
    pub state: ApprovalState,
    /// The tool.
    pub tool: String,
    /// The Cedar action.
    pub action: String,
    /// The handler's summary.
    pub summary: ApprovalSummary,
    /// Normalised arguments as scrubbed JSON text (first 4 KiB).
    pub args_display: String,
    /// `true` when `args_display` was cut.
    pub args_truncated: bool,
    /// The bound resource, e.g. the exact origin.
    pub resource: Option<String>,
    /// The digest a decision must name as `expected_call_digest`.
    pub call_digest: Sha256Digest,
    /// The run's taint.
    #[serde(with = "taint_names")]
    pub taint: TaintSet,
    /// Why it asks.
    pub obligations: Vec<ObligationView>,
    /// The grant `always_allow_scoped` would create.
    pub always_scope: Option<AlwaysScopeView>,
    /// Advisory verdicts.
    pub tribunal: Vec<TribunalVerdictView>,
    /// Creation time.
    pub created_at_ms: i64,
    /// Expiry, if any.
    pub expires_at_ms: Option<i64>,
    /// The decision, once taken.
    pub decided: Option<DecidedView>,
}

/// `POST /api/v1/approvals/{approval_id}/decision` body. `feedback` is required (non-null) for `deny`; an empty
/// string is allowed (spec 09 §7.3).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DecisionRequest {
    /// The decision.
    pub decision: DecisionKind,
    /// Feedback for the model; required for `deny`.
    #[serde(default)]
    pub feedback: Option<String>,
    /// The card's `call_digest`; a different current digest is 409 `digest_mismatch`.
    pub expected_call_digest: Sha256Digest,
}

/// The decision response: `{"approval": ApprovalView, "grant_id"?}`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DecisionResult {
    /// The card after the decision.
    pub approval: ApprovalView,
    /// The grant the decision created, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub grant_id: Option<GrantId>,
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn decision_wire_shapes() {
        let req: DecisionRequest = serde_json::from_value(json!({
            "decision": "deny", "feedback": "", "expected_call_digest": format!("sha256:{}", "00".repeat(32))
        }))
        .unwrap();
        assert_eq!(req.decision, DecisionKind::Deny);
        assert_eq!(req.feedback.as_deref(), Some(""));
        let no_feedback: DecisionRequest = serde_json::from_value(json!({
            "decision": "allow_once", "expected_call_digest": format!("sha256:{}", "00".repeat(32))
        }))
        .unwrap();
        assert_eq!(no_feedback.feedback, None);
        assert!(
            serde_json::from_value::<DecisionRequest>(json!({
                "decision": "allow_once", "expected_call_digest": format!("sha256:{}", "00".repeat(32)), "x": 1
            }))
            .is_err()
        );
        let offered: Vec<_> = [
            DecisionKind::AllowOnce,
            DecisionKind::AllowForRun,
            DecisionKind::AlwaysAllowScoped,
            DecisionKind::Deny,
        ]
        .into_iter()
        .filter(|d| d.offered())
        .collect();
        assert_eq!(offered, [DecisionKind::AllowOnce, DecisionKind::Deny]);
    }

    #[test]
    fn obligations_are_tagged() {
        let v = serde_json::to_value(vec![
            ObligationView::RuleAsk {
                rule_id: "r".into(),
                reason: "why".into(),
            },
            ObligationView::TaintStepUp {
                taint: TaintSet::WEB,
            },
            ObligationView::SoftBudget {
                budget: "run_tokens".into(),
                used: 1,
                limit: 2,
            },
        ])
        .unwrap();
        assert_eq!(
            v,
            json!([
                {"kind": "rule_ask", "rule_id": "r", "reason": "why"},
                {"kind": "taint_step_up", "taint": ["web"]},
                {"kind": "soft_budget", "budget": "run_tokens", "used": 1, "limit": 2}
            ])
        );
        let summary = serde_json::to_value(ApprovalSummary {
            title: "t".into(),
            details: vec![("k".into(), "v".into())],
        })
        .unwrap();
        assert_eq!(summary, json!({"title": "t", "details": [["k", "v"]]}));
    }
}
