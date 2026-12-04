//! Approvals, grants, budgets, policy (spec 08 §4.4; emitted by spec 07's stores and spec 12).
//!
//! `control.mac_rekeyed` (`m4-policy`, host-root rotation) gets its struct with its first emitter.

use daromadar_types::control_mac::ControlTable;
use daromadar_types::usage::UsageSource;
use daromadar_types::{
    ActorId, ApprovalId, CallId, GrantId, PolicyVersionId, ProviderId, ReservationId, RunId,
    TaintSet, TurnId,
};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use super::{
    GrantConstraintJson, MacFinding, ObligationKind, ObligationRef, PayloadRules, Via, rule,
};
use crate::{AuditError, HexDigest};

code_enum! {
    /// The values of spec 13's `approvals.kind` CHECK (`approval.requested.kind`). M2 opens `tool` approvals only.
    pub enum ApprovalKind {
        Tool => "tool",
        Budget => "budget",
        Egress => "egress",
    }
}

/// `approval.requested` (ws/tx, `approvals` insert).
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct ApprovalRequested {
    pub approval_id: ApprovalId,
    pub kind: ApprovalKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub call_id: Option<CallId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub call_digest: Option<HexDigest>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool: Option<String>,
    /// Kind `egress` only.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub egress_origin: Option<String>,
    /// A re-approval from `approved` (spec 12 §5.2).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub previous_approval_id: Option<ApprovalId>,
    pub obligations: Vec<ObligationRef>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_at_ms: Option<i64>,
    pub inline_wait_ms: u64,
}

impl PayloadRules for ApprovalRequested {
    fn check(&self) -> Result<(), AuditError> {
        rule(
            self.egress_origin.is_none() || self.kind == ApprovalKind::Egress,
            "approval.requested: egress_origin only with kind egress",
        )
    }
}

code_enum! {
    /// The owner's decision (`approval.decided.decision`).
    pub enum ApprovalDecision {
        AllowOnce => "allow_once",
        AllowForRun => "allow_for_run",
        AlwaysAllowScoped => "always_allow_scoped",
        Deny => "deny",
    }
}

/// The advisory tribunal result shown on an approval card (`approval.decided.tribunal`; spec 12, from
/// `m6-router`).
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct TribunalSummary {
    pub verdict: String,
    pub quorum: u32,
}

/// `approval.decided` (ws/tx, `approvals` decided).
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct ApprovalDecided {
    pub approval_id: ApprovalId,
    pub decision: ApprovalDecision,
    pub via: Via,
    pub inline: bool,
    pub wait_ms: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub grant_id: Option<GrantId>,
    /// Owner feedback (§3.3 rule 4, capped at 1 KiB).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub feedback: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tribunal: Option<TribunalSummary>,
}

/// `approval.expired` (ws/tx, `approvals` → `expired`).
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct ApprovalExpired {
    pub approval_id: ApprovalId,
    pub expires_at_ms: i64,
}

code_enum! {
    /// Why a pending approval closed (`approval.cancelled.reason_code`).
    pub enum ApprovalCancelReason {
        RunCancelled => "run_cancelled",
        AttemptAbandoned => "attempt_abandoned",
        Superseded => "superseded",
        RunFinished => "run_finished",
    }
}

/// `approval.cancelled` (ws/tx, `approvals` → `cancelled`).
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct ApprovalCancelled {
    pub approval_id: ApprovalId,
    pub reason_code: ApprovalCancelReason,
}

code_enum! {
    /// Spec 07 `GrantScope` (`grant.created.scope`).
    pub enum GrantScope {
        Once => "once",
        Run => "run",
        Permanent => "permanent",
    }
}

/// `grant.created` (ws/tx, `grants` insert).
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct GrantCreated {
    pub grant_id: GrantId,
    /// Spec 07 §11.6, 64 hex digits.
    pub grant_digest: HexDigest,
    pub scope: GrantScope,
    /// Scopes `once` and `run`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run_id: Option<RunId>,
    /// Exactly with scope `once`: the call the grant was approved for.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub once_call_id: Option<CallId>,
    pub obligation_kind: ObligationKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rule_id: Option<String>,
    /// The Cedar action name.
    pub action: String,
    pub constraint: GrantConstraintJson,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub soft_threshold: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub taint_snapshot: Option<TaintSet>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_uses: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_at_ms: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub created_from_approval: Option<ApprovalId>,
    pub created_by: ActorId,
}

impl PayloadRules for GrantCreated {
    fn check(&self) -> Result<(), AuditError> {
        rule(
            self.once_call_id.is_some() == (self.scope == GrantScope::Once),
            "grant.created: once_call_id exactly with scope once",
        )?;
        self.constraint.check()
    }
}

/// `grant.revoked` (ws/tx, `grants` revoked).
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct GrantRevoked {
    pub grant_id: GrantId,
    pub reason_code: String,
}

/// `grant.consumed` (ws/tx, `consume_once`, same transaction as `tool_call.executing`).
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct GrantConsumed {
    pub grant_id: GrantId,
    pub call_id: CallId,
}

/// `budget.reserved` (ws/tx, `budget_reservations` insert). The three turn fields are all present for a turn
/// attempt's reservation; for an auxiliary reservation they are all absent and `aux_key` is present (`compact:<n>`,
/// `tribunal:approval:<id>` or `tribunal:plan:<message_id>`, spec 07 §12.3).
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct BudgetReserved {
    pub reservation_id: ReservationId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub turn_id: Option<TurnId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub turn_no: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub attempt: Option<u16>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub aux_key: Option<String>,
    pub provider_id: ProviderId,
    pub tokens: u64,
}

/// `true` for `compact:<n>`, `tribunal:approval:<uuid>` and `tribunal:plan:<uuid>` (spec 07 §12.3).
fn is_aux_key(key: &str) -> bool {
    if let Some(n) = key.strip_prefix("compact:") {
        return !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit());
    }
    let id = key
        .strip_prefix("tribunal:approval:")
        .or_else(|| key.strip_prefix("tribunal:plan:"));
    id.is_some_and(|id| Uuid::try_parse(id).is_ok_and(|u| u.hyphenated().to_string() == id))
}

impl PayloadRules for BudgetReserved {
    fn check(&self) -> Result<(), AuditError> {
        let turn_fields = [
            self.turn_id.is_some(),
            self.turn_no.is_some(),
            self.attempt.is_some(),
        ];
        let all = turn_fields.iter().all(|f| *f);
        let none = !turn_fields.iter().any(|f| *f);
        match &self.aux_key {
            None => rule(
                all,
                "budget.reserved: a turn reservation carries turn_id, turn_no and attempt",
            ),
            Some(key) => {
                rule(
                    none,
                    "budget.reserved: an auxiliary reservation carries no turn field",
                )?;
                rule(
                    is_aux_key(key),
                    "budget.reserved: aux_key is compact:<n> or tribunal:approval|plan:<id>",
                )
            }
        }
    }
}

code_enum! {
    /// The terminal state of a reservation (`budget.reconciled.state`).
    pub enum ReservationEnd {
        Reconciled => "reconciled",
        Released => "released",
        ChargedUnknown => "charged_unknown",
    }
}

/// `budget.reconciled` (ws/tx, `budget_reservations` → terminal).
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct BudgetReconciled {
    pub reservation_id: ReservationId,
    pub state: ReservationEnd,
    pub charged_tokens: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cache_read_input_tokens: Option<u64>,
    pub usage_source: UsageSource,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub soft_crossed: Option<u64>,
    pub hard_reached: bool,
}

code_enum! {
    /// Which run limit a breaker event is about (`budget.breaker_open.kind`, `budget.breaker_reset.kind`).
    pub enum BreakerKind {
        RunTokens => "run_tokens",
        Turns => "turns",
        ConsecutiveToolErrors => "consecutive_tool_errors",
        UnknownUsage => "unknown_usage",
    }
}

/// `budget.breaker_open` (ws/tx, `runs` budget counters). At M2 each soft run-token threshold acts as a hard limit
/// and records this event once per run (spec 07 §12.2).
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct BudgetBreakerOpen {
    pub kind: BreakerKind,
    /// The counter when the limit was met (spec 07 §15). It is named `observed`, not `value`, because spec 08 §3.3
    /// rule 6 forbids the field name `value` in every payload.
    pub observed: u64,
    /// The limit the counter met. Until `m4-policy`, for the soft run-token case, the lowest soft threshold
    /// (spec 07 §12.2, §15).
    pub limit: u64,
}

/// `budget.breaker_reset` (ws/tx, `reset_error_breaker`).
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct BudgetBreakerReset {
    pub kind: BreakerKind,
}

/// `control.mac_invalid` (ws/after, from the read that detects it; spec 14 INV-21). Never while the MAC key is
/// unavailable.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct ControlMacInvalid {
    pub table: ControlTable,
    pub row_id: Uuid,
    pub status: MacFinding,
}

code_enum! {
    /// The preset a policy version was compiled from (`policy.activated.preset`).
    pub enum PolicyPreset {
        Balanced => "balanced",
        Strict => "strict",
        Custom => "custom",
    }
}

code_enum! {
    /// What activated a policy version (`policy.activated.source`). M2 activates at `startup` only.
    pub enum ActivationSource {
        Startup => "startup",
        Cli => "cli",
        Console => "console",
        Api => "api",
        Sighup => "sighup",
    }
}

/// `policy.activated` (ws/tx, `policy_versions` insert/activate).
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct PolicyActivated {
    pub policy_version_id: PolicyVersionId,
    pub version_no: u32,
    pub preset: PolicyPreset,
    /// The new Cedar hash.
    pub policy_hash: HexDigest,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub previous_policy_hash: Option<HexDigest>,
    pub toml_digest: HexDigest,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub previous_version_id: Option<PolicyVersionId>,
    pub source: ActivationSource,
    pub validation_warnings: u32,
}

no_conditional_rules!(
    ApprovalDecided,
    ApprovalExpired,
    ApprovalCancelled,
    GrantRevoked,
    GrantConsumed,
    BudgetReconciled,
    BudgetBreakerOpen,
    BudgetBreakerReset,
    ControlMacInvalid,
    PolicyActivated,
);

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn aux_keys() {
        assert!(is_aux_key("compact:3"));
        assert!(is_aux_key(
            "tribunal:approval:01937a2e-0000-7000-8000-000000000001"
        ));
        assert!(is_aux_key(
            "tribunal:plan:01937a2e-0000-7000-8000-000000000001"
        ));
        assert!(!is_aux_key("compact:"));
        assert!(!is_aux_key("compact:x"));
        assert!(!is_aux_key(
            "tribunal:approval:01937A2E-0000-7000-8000-000000000001"
        ));
        assert!(!is_aux_key("tribunal:plan:nope"));
        assert!(!is_aux_key("review:1"));
    }
}
