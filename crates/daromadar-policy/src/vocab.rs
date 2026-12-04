//! Verdicts, obligations, deny reasons, evaluations, the policy hash and the owner's decisions
//! (spec 07 §2).

use daromadar_types::{GrantId, TaintSet};
use serde::{Deserialize, Serialize};

use crate::budget::BudgetView;

/// The outcome of one evaluation.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Verdict {
    /// The call may run.
    Allow,
    /// The call needs the owner's approval for these obligations (deduplicated by kind and sorted).
    Ask(Vec<Obligation>),
    /// The call is refused.
    Deny(DenyReason),
}

impl Verdict {
    /// `"allow"`, `"ask"` or `"deny"`: the `verdict` of spec 08's `evaluation` object.
    pub const fn as_str(&self) -> &'static str {
        match self {
            Verdict::Allow => "allow",
            Verdict::Ask(_) => "ask",
            Verdict::Deny(_) => "deny",
        }
    }
}

/// What an `Ask` needs discharged. Serialised as spec 08's obligation object without the reason:
/// `{"kind":"rule_ask","rule_id":"…"}`, `{"kind":"taint_step_up"}`, `{"kind":"soft_budget"}`; an unknown
/// field, a missing `rule_id` on `rule_ask` or a `rule_id` on another kind is a decode error.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(try_from = "KindRepr", into = "KindRepr")]
pub enum ObligationKind {
    /// A permit with `@ask` matched; `rule_id` is its `@id`.
    RuleAsk {
        /// The `@id` of the asking rule.
        rule_id: String,
    },
    /// The run is tainted and the action is in the step-up set (spec 07 §10.3).
    TaintStepUp,
    /// A soft token threshold was crossed (spec 07 §12.2; at M2 a soft threshold denies instead).
    SoftBudget,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct KindRepr {
    kind: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    rule_id: Option<String>,
}

impl From<ObligationKind> for KindRepr {
    fn from(k: ObligationKind) -> Self {
        let kind = k.as_str().to_owned();
        let rule_id = match k {
            ObligationKind::RuleAsk { rule_id } => Some(rule_id),
            ObligationKind::TaintStepUp | ObligationKind::SoftBudget => None,
        };
        KindRepr { kind, rule_id }
    }
}

impl TryFrom<KindRepr> for ObligationKind {
    type Error = String;

    fn try_from(r: KindRepr) -> Result<Self, String> {
        kind_from_parts(&r.kind, r.rule_id)
    }
}

fn kind_from_parts(kind: &str, rule_id: Option<String>) -> Result<ObligationKind, String> {
    match (kind, rule_id) {
        ("rule_ask", Some(rule_id)) => Ok(ObligationKind::RuleAsk { rule_id }),
        ("taint_step_up", None) => Ok(ObligationKind::TaintStepUp),
        ("soft_budget", None) => Ok(ObligationKind::SoftBudget),
        _ => Err("invalid obligation kind or rule_id".to_owned()),
    }
}

impl ObligationKind {
    /// The stored kind names, in declaration order (`grants.obligation_kind` CHECK list, spec 13).
    pub const NAMES: &'static [&'static str] = &["rule_ask", "taint_step_up", "soft_budget"];

    /// `"rule_ask"`, `"taint_step_up"` or `"soft_budget"`.
    pub const fn as_str(&self) -> &'static str {
        match self {
            ObligationKind::RuleAsk { .. } => "rule_ask",
            ObligationKind::TaintStepUp => "taint_step_up",
            ObligationKind::SoftBudget => "soft_budget",
        }
    }

    /// The rule id of a `RuleAsk`, `None` otherwise.
    pub fn rule_id(&self) -> Option<&str> {
        match self {
            ObligationKind::RuleAsk { rule_id } => Some(rule_id),
            ObligationKind::TaintStepUp | ObligationKind::SoftBudget => None,
        }
    }
}

/// One obligation raised by an evaluation. Serialised flat, as stored in `approvals.obligations` and
/// `tool_calls.obligations`: `{"kind":…, "rule_id"?:…, "reason":…, "soft_threshold"?:…}`.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(try_from = "ObligationRepr", into = "ObligationRepr")]
pub struct Obligation {
    /// What must be discharged.
    pub kind: ObligationKind,
    /// Text shown on the approval card: the `@ask` value, or a fixed text for TaintStepUp / SoftBudget.
    pub reason: String,
    /// Only for SoftBudget: the threshold (tokens) that was crossed.
    pub soft_threshold: Option<u64>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct ObligationRepr {
    kind: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    rule_id: Option<String>,
    reason: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    soft_threshold: Option<u64>,
}

impl From<Obligation> for ObligationRepr {
    fn from(o: Obligation) -> Self {
        let kind = o.kind.as_str().to_owned();
        let rule_id = match o.kind {
            ObligationKind::RuleAsk { rule_id } => Some(rule_id),
            ObligationKind::TaintStepUp | ObligationKind::SoftBudget => None,
        };
        ObligationRepr {
            kind,
            rule_id,
            reason: o.reason,
            soft_threshold: o.soft_threshold,
        }
    }
}

impl TryFrom<ObligationRepr> for Obligation {
    type Error = String;

    fn try_from(r: ObligationRepr) -> Result<Self, String> {
        let kind = kind_from_parts(&r.kind, r.rule_id)?;
        if r.soft_threshold.is_some() != matches!(kind, ObligationKind::SoftBudget) {
            return Err("soft_threshold is set exactly for soft_budget".to_owned());
        }
        Ok(Obligation {
            kind,
            reason: r.reason,
            soft_threshold: r.soft_threshold,
        })
    }
}

/// Why a call is denied (spec 07 §2; the model's text comes from `deny_text`, spec 07 §13.6).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DenyReason {
    /// A hard budget is reached (spec 07 §12.2).
    HardBudget {
        /// Which budget.
        kind: BudgetKind,
        /// The counter's value.
        used: u64,
        /// The limit it met.
        limit: u64,
    },
    /// Every satisfied forbid, sorted.
    Forbidden {
        /// The `@id` of each satisfied forbid, sorted.
        rule_ids: Vec<String>,
    },
    /// No permit matched.
    NoPermit,
    /// Cedar reported at least one evaluation error.
    EvaluationError {
        /// How many errors Cedar reported.
        count: usize,
    },
    /// Entity, context or schema check failed.
    InvalidRequest {
        /// A safe description of the failure (never a runtime value).
        detail: String,
    },
    /// No valid policy is active (spec 07 §9.3), or the sealed hold is set (§9.5).
    PolicyUnavailable,
}

impl DenyReason {
    /// The snake_case name of the variant: the `deny_reason` of spec 08's `evaluation` object.
    pub const fn code(&self) -> &'static str {
        match self {
            DenyReason::HardBudget { .. } => "hard_budget",
            DenyReason::Forbidden { .. } => "forbidden",
            DenyReason::NoPermit => "no_permit",
            DenyReason::EvaluationError { .. } => "evaluation_error",
            DenyReason::InvalidRequest { .. } => "invalid_request",
            DenyReason::PolicyUnavailable => "policy_unavailable",
        }
    }
}

string_enum! {
    /// A budget counter with a hard limit (spec 07 §2, §12). The names are the `kind` of spec 08's
    /// `budget.breaker_open` and `budget.breaker_reset`.
    pub enum BudgetKind {
        /// Charged tokens of the run.
        RunTokens => "run_tokens",
        /// Turns of the run.
        Turns => "turns",
        /// Consecutive tool errors (the breaker of spec 07 §12.6).
        ConsecutiveToolErrors => "consecutive_tool_errors",
        /// Consecutive turns without usage (spec 07 §12.4).
        UnknownUsage => "unknown_usage",
    }
}

/// One rule in Cedar's reason set, with where it came from.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RuleRef {
    /// The rule's `@id`.
    pub rule_id: String,
    /// Where the rule came from.
    pub origin: RuleOrigin,
    /// The `@reason` text, if any.
    pub reason: Option<String>,
    /// The `@ask` text, if any.
    pub ask: Option<String>,
}

/// Where a rule came from.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RuleOrigin {
    /// A built-in guardrail (`guard-…`).
    Guardrail,
    /// A preset rule.
    Preset {
        /// The preset's name (`balanced`, `strict`).
        name: String,
    },
    /// A `[[rules]]` entry of `policy.toml`.
    Toml,
    /// A raw `.cedar` file.
    CedarFile {
        /// The file's path relative to `<config dir>/policies/`.
        path: String,
    },
}

/// Result of one evaluation; stored on the ledger row and in the audit payload (spec 07 §2, §5.1 step 7).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Evaluation {
    /// The verdict.
    pub verdict: Verdict,
    /// The hash of the snapshot that was used (spec 07 §8.4).
    pub policy_hash: PolicyHash,
    /// ALL policies in Cedar's reason set, sorted by rule id.
    pub determining: Vec<RuleRef>,
    /// All obligations before grants.
    pub raised: Vec<Obligation>,
    /// The obligations a grant discharged, with that grant.
    pub discharged: Vec<(ObligationKind, GrantId)>,
    /// The budget snapshot used for step 1.
    pub budget: BudgetView,
    /// The run's taint.
    pub taint: TaintSet,
    /// Whether the destination is trusted (spec 07 §10.4).
    pub destination_trusted: bool,
}

/// SHA-256 over the canonical encoding of a compiled policy bundle (spec 07 §8.4). Printed and
/// serialised as 64 lowercase hex digits.
///
/// ```
/// use daromadar_policy::PolicyHash;
/// let h = PolicyHash([0xab; 32]);
/// assert_eq!(h.to_string(), "ab".repeat(32));
/// assert_eq!(h.to_string().parse::<PolicyHash>(), Ok(h));
/// ```
#[derive(Copy, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct PolicyHash(pub [u8; 32]);

impl PolicyHash {
    /// The hash bytes.
    pub const fn as_bytes(&self) -> &[u8; 32] {
        &self.0
    }
}

impl std::fmt::Debug for PolicyHash {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "PolicyHash({})", crate::hex::encode(&self.0))
    }
}

impl std::fmt::Display for PolicyHash {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&crate::hex::encode(&self.0))
    }
}

/// A string that is not 64 lowercase hex digits.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("invalid policy hash: expected 64 lowercase hex digits")]
pub struct ParsePolicyHashError;

impl std::str::FromStr for PolicyHash {
    type Err = ParsePolicyHashError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        crate::hex::decode32(s)
            .map(PolicyHash)
            .ok_or(ParsePolicyHashError)
    }
}

impl Serialize for PolicyHash {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.to_string())
    }
}

impl<'de> Deserialize<'de> for PolicyHash {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let text = <std::borrow::Cow<'de, str> as Deserialize>::deserialize(deserializer)?;
        text.parse().map_err(serde::de::Error::custom)
    }
}

/// The owner's answer to an approval (spec 07 §2, brief §4), consumed by `grants_for_decision` (§11.4).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Decision {
    /// Run this exact call once (a once grant bound to its call id and digest).
    AllowOnce,
    /// Allow the same resource for the rest of the run.
    AllowForRun,
    /// Allow the same resource permanently (until `grants.permanent_ttl`).
    AlwaysAllowScoped,
    /// Refuse; the feedback (at most 1,500 characters, scrubbed before storage) goes to the model.
    Deny {
        /// The owner's feedback, if any.
        feedback: Option<String>,
    },
}

impl Decision {
    /// `"allow_once"`, `"allow_for_run"`, `"always_allow_scoped"` or `"deny"`.
    pub const fn name(&self) -> &'static str {
        match self {
            Decision::AllowOnce => "allow_once",
            Decision::AllowForRun => "allow_for_run",
            Decision::AlwaysAllowScoped => "always_allow_scoped",
            Decision::Deny { .. } => "deny",
        }
    }
}

/// Why a decision cannot be turned into grants (spec 07 §11.4).
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum DecisionError {
    /// The decision is not offered for this approval (spec 07 §11.3).
    #[error("decision {decision} is not offered for this approval")]
    NotOffered {
        /// [`Decision::name`] of the refused decision.
        decision: &'static str,
    },
    /// The approval is no longer pending.
    #[error("approval already decided")]
    AlreadyDecided,
    /// The approval's deadline has passed.
    #[error("approval expired")]
    Expired,
    /// The approval's digest does not match the call.
    #[error("approval digest mismatch")]
    DigestMismatch,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rule_ask() -> Obligation {
        Obligation {
            kind: ObligationKind::RuleAsk {
                rule_id: "bal-http-mutate".into(),
            },
            reason: "Sends data".into(),
            soft_threshold: None,
        }
    }

    #[test]
    fn obligation_kind_serde_shape() {
        let k = ObligationKind::RuleAsk {
            rule_id: "bal-x".into(),
        };
        assert_eq!(
            serde_json::to_string(&k).unwrap(),
            r#"{"kind":"rule_ask","rule_id":"bal-x"}"#
        );
        assert_eq!(
            serde_json::to_string(&ObligationKind::TaintStepUp).unwrap(),
            r#"{"kind":"taint_step_up"}"#
        );
        let back: ObligationKind = serde_json::from_str(r#"{"kind":"soft_budget"}"#).unwrap();
        assert_eq!(back, ObligationKind::SoftBudget);
        assert!(serde_json::from_str::<ObligationKind>(r#"{"kind":"soft_budget","x":1}"#).is_err());
        assert!(serde_json::from_str::<ObligationKind>(r#"{"kind":"other"}"#).is_err());
        let names: Vec<&str> = [
            k.clone(),
            ObligationKind::TaintStepUp,
            ObligationKind::SoftBudget,
        ]
        .iter()
        .map(ObligationKind::as_str)
        .collect();
        assert_eq!(names, ObligationKind::NAMES);
        assert_eq!(k.rule_id(), Some("bal-x"));
        assert_eq!(ObligationKind::TaintStepUp.rule_id(), None);
    }

    #[test]
    fn obligation_serde_round_trip_and_validation() {
        let o = rule_ask();
        let text = serde_json::to_string(&o).unwrap();
        assert_eq!(
            text,
            r#"{"kind":"rule_ask","rule_id":"bal-http-mutate","reason":"Sends data"}"#
        );
        assert_eq!(serde_json::from_str::<Obligation>(&text).unwrap(), o);
        let soft = Obligation {
            kind: ObligationKind::SoftBudget,
            reason: "r".into(),
            soft_threshold: Some(200_000),
        };
        let text = serde_json::to_string(&soft).unwrap();
        assert_eq!(
            text,
            r#"{"kind":"soft_budget","reason":"r","soft_threshold":200000}"#
        );
        assert_eq!(serde_json::from_str::<Obligation>(&text).unwrap(), soft);
        for bad in [
            r#"{"kind":"rule_ask","reason":"r"}"#,
            r#"{"kind":"taint_step_up","rule_id":"x","reason":"r"}"#,
            r#"{"kind":"soft_budget","reason":"r"}"#,
            r#"{"kind":"taint_step_up","reason":"r","soft_threshold":1}"#,
            r#"{"kind":"taint_step_up","reason":"r","extra":1}"#,
            r#"{"kind":"nope","reason":"r"}"#,
        ] {
            assert!(serde_json::from_str::<Obligation>(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn obligations_sort_by_kind_first() {
        let mut v = [
            Obligation {
                kind: ObligationKind::SoftBudget,
                reason: "a".into(),
                soft_threshold: Some(1),
            },
            Obligation {
                kind: ObligationKind::TaintStepUp,
                reason: "b".into(),
                soft_threshold: None,
            },
            rule_ask(),
        ];
        v.sort();
        let kinds: Vec<&str> = v.iter().map(|o| o.kind.as_str()).collect();
        assert_eq!(kinds, ["rule_ask", "taint_step_up", "soft_budget"]);
    }

    #[test]
    fn codes_and_names() {
        let codes: Vec<&str> = [
            DenyReason::HardBudget {
                kind: BudgetKind::Turns,
                used: 1,
                limit: 1,
            },
            DenyReason::Forbidden { rule_ids: vec![] },
            DenyReason::NoPermit,
            DenyReason::EvaluationError { count: 1 },
            DenyReason::InvalidRequest {
                detail: "entity".into(),
            },
            DenyReason::PolicyUnavailable,
        ]
        .iter()
        .map(DenyReason::code)
        .collect();
        assert_eq!(
            codes,
            [
                "hard_budget",
                "forbidden",
                "no_permit",
                "evaluation_error",
                "invalid_request",
                "policy_unavailable"
            ]
        );
        assert_eq!(
            BudgetKind::NAMES,
            [
                "run_tokens",
                "turns",
                "consecutive_tool_errors",
                "unknown_usage"
            ]
        );
        assert_eq!(
            "unknown_usage".parse::<BudgetKind>(),
            Ok(BudgetKind::UnknownUsage)
        );
        assert!("tokens".parse::<BudgetKind>().is_err());
        let names: Vec<&str> = [
            Decision::AllowOnce,
            Decision::AllowForRun,
            Decision::AlwaysAllowScoped,
            Decision::Deny { feedback: None },
        ]
        .iter()
        .map(Decision::name)
        .collect();
        assert_eq!(
            names,
            ["allow_once", "allow_for_run", "always_allow_scoped", "deny"]
        );
        assert_eq!(Verdict::Allow.as_str(), "allow");
        assert_eq!(Verdict::Ask(vec![]).as_str(), "ask");
        assert_eq!(Verdict::Deny(DenyReason::NoPermit).as_str(), "deny");
        assert_eq!(
            DecisionError::NotOffered {
                decision: "allow_once"
            }
            .to_string(),
            "decision allow_once is not offered for this approval"
        );
    }

    #[test]
    fn policy_hash_hex_and_serde() {
        let h = PolicyHash(std::array::from_fn(|i| u8::try_from(i).unwrap()));
        let text = h.to_string();
        assert_eq!(&text[..6], "000102");
        assert_eq!(format!("{h:?}"), format!("PolicyHash({text})"));
        assert_eq!(serde_json::to_string(&h).unwrap(), format!("\"{text}\""));
        let back: PolicyHash = serde_json::from_str(&format!("\"{text}\"")).unwrap();
        assert_eq!(back, h);
        assert_eq!(h.as_bytes(), &h.0);
        assert!("00".parse::<PolicyHash>().is_err());
        assert!(serde_json::from_str::<PolicyHash>("\"zz\"").is_err());
    }
}
