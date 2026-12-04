//! Common payload objects (spec 08 §4, legend) and the value lists several rows share.

use daromadar_types::usage::{Usage, UsageSource};
use daromadar_types::{GrantId, PolicyVersionId, TaintSet};
use serde::{Deserialize, Serialize};

use super::rule;
use crate::{AuditError, HexDigest};

code_enum! {
    /// Where an owner action came from: `via` of `question.answered` and `approval.decided`.
    pub enum Via {
        Console => "console",
        Cli => "cli",
        Api => "api",
    }
}

code_enum! {
    /// How a provider authenticates (`turn.started.auth_mode`, `provider.login_changed.auth_mode`).
    pub enum AuthMode {
        Subscription => "subscription",
        OauthToken => "oauth_token",
        ApiKey => "api_key",
        None => "none",
    }
}

code_enum! {
    /// Spec 07 `Verdict` (`evaluation.verdict`).
    pub enum Verdict {
        Allow => "allow",
        Ask => "ask",
        Deny => "deny",
    }
}

code_enum! {
    /// Spec 07 `ObligationKind` (`evaluation.obligations[].kind`, `grant.created.obligation_kind`).
    pub enum ObligationKind {
        RuleAsk => "rule_ask",
        TaintStepUp => "taint_step_up",
        SoftBudget => "soft_budget",
    }
}

code_enum! {
    /// Why a MAC check failed (`control.mac_invalid.status`, `auth.mac_invalid.status`). A sealed vault
    /// (`KeyUnavailable`) is not a finding and has no value here.
    pub enum MacFinding {
        Invalid => "invalid",
        Missing => "missing",
    }
}

code_enum! {
    /// Why stored content was purged or redacted (`audit.payload_purged.reason`, `data.redacted.reason`,
    /// `AuditLog::purge_payload`; spec 13 `audit_payloads.purge_reason`).
    pub enum PurgeReason {
        LeakedSecret => "leaked_secret",
        PersonalData => "personal_data",
        Operator => "operator",
    }
}

/// One raised obligation of an `evaluation` (spec 08 §4, legend), also the items of `approval.requested.obligations`.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct ObligationRef {
    pub kind: ObligationKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rule_id: Option<String>,
}

/// One obligation a grant discharged (`evaluation.discharged[]`).
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct DischargedRef {
    pub kind: ObligationKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rule_id: Option<String>,
    pub grant_id: GrantId,
}

/// The run's budget counters when the evaluation ran (`evaluation.budget`).
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct BudgetSnapshot {
    pub tokens_used: u64,
    pub tokens_reserved_open: u64,
    pub turns: u32,
}

/// The summary of one spec 07 `Evaluation` (spec 08 §4, common object `evaluation`). There is no separate
/// `policy.evaluated` event; this object rides on the event that records the outcome (§4.12).
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Evaluation {
    pub verdict: Verdict,
    /// Spec 07 `DenyReason` in snake_case.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub deny_reason: Option<String>,
    /// All determining policies.
    pub rule_ids: Vec<String>,
    /// Raised obligations.
    pub obligations: Vec<ObligationRef>,
    pub discharged: Vec<DischargedRef>,
    pub policy_version_id: PolicyVersionId,
    pub policy_hash: HexDigest,
    pub taint_bits: TaintSet,
    pub budget: BudgetSnapshot,
}

/// Token counts of one attempt with their record-level source (spec 08 §4, common object `usage`).
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct AuditUsage {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub input_tokens: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cache_read_input_tokens: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cache_write_input_tokens: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output_tokens: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reasoning_output_tokens: Option<u64>,
    pub source: UsageSource,
}

impl AuditUsage {
    /// No count known (`source = unavailable`): the usage of an attempt that never spawned (`turn.finished` with
    /// `end = not_started`, §4.2).
    pub const UNAVAILABLE: AuditUsage = AuditUsage {
        input_tokens: None,
        cache_read_input_tokens: None,
        cache_write_input_tokens: None,
        output_tokens: None,
        reasoning_output_tokens: None,
        source: UsageSource::Unavailable,
    };

    /// `true` when no count is present.
    pub fn has_no_counts(&self) -> bool {
        self.input_tokens.is_none()
            && self.cache_read_input_tokens.is_none()
            && self.cache_write_input_tokens.is_none()
            && self.output_tokens.is_none()
            && self.reasoning_output_tokens.is_none()
    }
}

impl From<&Usage> for AuditUsage {
    /// The values of `daromadar_types::usage::Usage` (spec 08 §13.3) with its record-level source.
    fn from(u: &Usage) -> Self {
        AuditUsage {
            input_tokens: u.input_tokens.value,
            cache_read_input_tokens: u.cache_read_input_tokens.value,
            cache_write_input_tokens: u.cache_write_input_tokens.value,
            output_tokens: u.output_tokens.value,
            reasoning_output_tokens: u.reasoning_output_tokens.value,
            source: u.source(),
        }
    }
}

/// The kinds of spec 07 §11.6's `GrantConstraint` serde form, as spec 08 §4 lists them.
pub const GRANT_CONSTRAINT_KINDS: &[&str] = &[
    "call_digest",
    "origin",
    "handle_at_origin",
    "binary",
    "path",
    "path_prefix",
    "memory_scope",
    "schedule_op",
    "any_resource",
];

/// A spec 07 `GrantConstraint` in its closed serde form, copied verbatim from the `grants.constraint` column (spec
/// 08 §4, common object `constraint`). Spec 07 owns the kinds and their fields; the audit crate checks only that it
/// is an object whose `kind` is one of [`GRANT_CONSTRAINT_KINDS`].
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(transparent)]
pub struct GrantConstraintJson(pub serde_json::Value);

impl GrantConstraintJson {
    pub(crate) fn check(&self) -> Result<(), AuditError> {
        let kind = self.0.get("kind").and_then(serde_json::Value::as_str);
        rule(
            kind.is_some_and(|k| GRANT_CONSTRAINT_KINDS.contains(&k)),
            "constraint.kind",
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use daromadar_types::usage::UsageField;
    use serde_json::json;

    #[test]
    fn enums_serialise_as_their_strings() {
        assert_eq!(serde_json::to_value(Via::Cli).unwrap(), json!("cli"));
        assert_eq!(
            serde_json::from_value::<AuthMode>(json!("oauth_token")).unwrap(),
            AuthMode::OauthToken
        );
        assert!(serde_json::from_value::<Verdict>(json!("maybe")).is_err());
        assert_eq!(ObligationKind::TaintStepUp.to_string(), "taint_step_up");
        assert_eq!(
            MacFinding::ALL
                .iter()
                .map(|m| m.as_str())
                .collect::<Vec<_>>(),
            ["invalid", "missing"]
        );
        assert_eq!(
            PurgeReason::ALL
                .iter()
                .map(|r| r.as_str())
                .collect::<Vec<_>>(),
            ["leaked_secret", "personal_data", "operator"]
        );
    }

    #[test]
    fn usage_copies_values_and_source() {
        let f = |v: u64| UsageField::new(Some(v), UsageSource::Reported).unwrap();
        let none = UsageField::new(None, UsageSource::Unavailable).unwrap();
        let u = Usage {
            input_tokens: f(100),
            cache_read_input_tokens: f(40),
            cache_write_input_tokens: f(10),
            output_tokens: f(7),
            reasoning_output_tokens: none,
            total_tokens: f(107),
            cost_estimate_usd_micros: none,
            context_window: none,
            raw: json!({}),
        };
        let a = AuditUsage::from(&u);
        assert_eq!(a.input_tokens, Some(100));
        assert_eq!(a.cache_read_input_tokens, Some(40));
        assert_eq!(a.cache_write_input_tokens, Some(10));
        assert_eq!(a.output_tokens, Some(7));
        assert_eq!(a.reasoning_output_tokens, None);
        assert_eq!(a.source, u.source());
        assert!(!a.has_no_counts());
        assert!(AuditUsage::UNAVAILABLE.has_no_counts());
        assert_eq!(
            serde_json::to_value(AuditUsage::UNAVAILABLE).unwrap(),
            json!({"source": "unavailable"})
        );
    }

    #[test]
    fn constraint_needs_a_known_kind() {
        for kind in GRANT_CONSTRAINT_KINDS {
            assert!(
                GrantConstraintJson(json!({"kind": kind, "x": 1}))
                    .check()
                    .is_ok()
            );
        }
        assert!(
            GrantConstraintJson(json!({"kind": "everything"}))
                .check()
                .is_err()
        );
        assert!(
            GrantConstraintJson(json!({"origin": "https://a"}))
                .check()
                .is_err()
        );
        assert!(GrantConstraintJson(json!("call_digest")).check().is_err());
    }
}
