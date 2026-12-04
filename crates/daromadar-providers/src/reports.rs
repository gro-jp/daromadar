//! Self-test reports and init baselines (spec 05 §4.10), stored as JSON in
//! `provider_profiles.last_selftest_report`, `last_failed_canary_report` and `init_baseline`.

use std::collections::BTreeMap;

use daromadar_types::EpochMs;
use serde::{Deserialize, Serialize};

use crate::types::{AuthMode, LockdownReport};

string_enum! {
    /// The kind of self-test in a report (`mode`; spec 08 `provider.self_test.kind`).
    pub enum SelfTestKind {
        /// No model call.
        Static => "static",
        /// One minimal turn.
        Canary => "canary",
    }
}

/// What one self-test run found (§4.10). A run writes one report, at its end. It carries codes and the
/// names in `differences`, never other stream content.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SelfTestReport {
    /// The id `ProviderService::self_test` returned; the CLI matches on it.
    pub self_test_id: String,
    /// Static or canary.
    pub mode: SelfTestKind,
    /// Whether it passed.
    pub passed: bool,
    /// Failure codes (`config_drift`, `canary_refused`, `canary_skipped:<reason>`, …).
    pub failures: Vec<String>,
    /// The lockdown report of a canary that found a violation.
    pub lockdown: Option<LockdownReport>,
    /// When it ended.
    pub at_ms: EpochMs,
    /// The auth mode it ran under.
    pub auth_mode: AuthMode,
    /// The tested version (absent for `api:*`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    /// SHA-256 of the tested binary, as lowercase hex (absent for `api:*`).
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        with = "crate::hex::opt_digest"
    )]
    pub binary_sha256: Option<[u8; 32]>,
    /// Each difference of the candidate from the previous baseline, sorted, without duplicates; empty for
    /// `Static`.
    pub differences: Vec<BaselineDifference>,
}

/// One difference of a candidate init from the previous baseline (§4.10).
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct BaselineDifference {
    /// The field.
    pub field: DifferenceField,
    /// Added or removed.
    pub change: DifferenceChange,
    /// The name (for `api_key_source`: `<auth_mode>:<value>`).
    pub name: String,
}

string_enum! {
    /// The baseline field a difference is in.
    pub enum DifferenceField {
        /// `skills`.
        Skills => "skills",
        /// `agents`.
        Agents => "agents",
        /// `slash_commands`.
        SlashCommands => "slash_commands",
        /// `apiKeySource` of an auth mode.
        ApiKeySource => "api_key_source",
    }
}

string_enum! {
    /// Whether a name was added or removed.
    pub enum DifferenceChange {
        /// The candidate has it, the baseline did not.
        Added => "added",
        /// The baseline had it, the candidate does not.
        Removed => "removed",
    }
}

/// Sorts `differences` and removes duplicates, as a report stores them.
pub fn normalise_differences(differences: &mut Vec<BaselineDifference>) {
    differences.sort();
    differences.dedup();
}

/// A certified init baseline (`provider_profiles.init_baseline`). The codex and agy baselines arrive with
/// their adapters (M6).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind")]
#[non_exhaustive]
pub enum InitBaseline {
    /// The claude baseline.
    #[serde(rename = "claude_cli")]
    Claude(ClaudeBaseline),
}

/// What a claude init is compared with (§5.5): the built-ins observed at certification. The tools and
/// MCP servers need no baseline (the permitted inventory is fixed); the version is the profile's
/// `certified_version`, the `cwd` the turn directory.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClaudeBaseline {
    /// `permissionMode`.
    pub permission_mode: String,
    /// `apiKeySource` per auth mode (subscription: `none`; another mode is recorded by its first canary).
    pub api_key_source: BTreeMap<AuthMode, String>,
    /// `plugins`, compared as whole entries.
    pub plugins: Vec<PluginEntry>,
    /// `agents`, by name.
    pub agents: Vec<String>,
    /// `skills`, by name.
    pub skills: Vec<String>,
    /// `slash_commands`, by name.
    pub slash_commands: Vec<String>,
    /// The probe-gated flags confirmed for the certified version (copied from the build's
    /// `CONFIRMED_FLAGS` by a passed canary; the argv builder reads only this field, §5.1).
    pub confirmed_flags: Vec<String>,
}

impl InitBaseline {
    /// The claude baseline, if this is one.
    pub fn claude(&self) -> Option<&ClaudeBaseline> {
        match self {
            InitBaseline::Claude(b) => Some(b),
        }
    }
}

/// One `plugins` entry of a claude init.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct PluginEntry {
    /// `name`.
    pub name: String,
    /// `path`.
    pub path: String,
    /// `source`.
    pub source: String,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::LockdownPhase;

    fn diff(field: DifferenceField, change: DifferenceChange, name: &str) -> BaselineDifference {
        BaselineDifference {
            field,
            change,
            name: name.into(),
        }
    }

    #[test]
    fn report_round_trips_with_hex_digest() {
        let report = SelfTestReport {
            self_test_id: "st-1".into(),
            mode: SelfTestKind::Canary,
            passed: false,
            failures: vec!["canary_refused".into()],
            lockdown: Some(LockdownReport {
                phase: LockdownPhase::InitGate,
                prompt_sent: true,
                violations: vec!["extra_skill".into()],
            }),
            at_ms: 5,
            auth_mode: AuthMode::Subscription,
            version: Some("2.1.332".into()),
            binary_sha256: Some([0xab; 32]),
            differences: vec![diff(DifferenceField::Skills, DifferenceChange::Added, "x")],
        };
        let json = serde_json::to_value(&report).unwrap();
        assert_eq!(json["mode"], "canary");
        assert_eq!(json["binary_sha256"], "ab".repeat(32));
        assert_eq!(json["lockdown"]["phase"], "init_gate");
        assert_eq!(json["differences"][0]["field"], "skills");
        assert_eq!(
            serde_json::from_value::<SelfTestReport>(json).unwrap(),
            report
        );
        // an api:* report has neither version nor digest
        let api = SelfTestReport {
            version: None,
            binary_sha256: None,
            ..report
        };
        let json = serde_json::to_value(&api).unwrap();
        assert!(json.get("version").is_none() && json.get("binary_sha256").is_none());
        assert_eq!(serde_json::from_value::<SelfTestReport>(json).unwrap(), api);
    }

    #[test]
    fn differences_sorted_without_duplicates() {
        let mut d = vec![
            diff(
                DifferenceField::ApiKeySource,
                DifferenceChange::Added,
                "api_key:user",
            ),
            diff(DifferenceField::Skills, DifferenceChange::Removed, "b"),
            diff(DifferenceField::Skills, DifferenceChange::Added, "a"),
            diff(DifferenceField::Skills, DifferenceChange::Removed, "b"),
        ];
        normalise_differences(&mut d);
        assert_eq!(
            d,
            [
                diff(DifferenceField::Skills, DifferenceChange::Added, "a"),
                diff(DifferenceField::Skills, DifferenceChange::Removed, "b"),
                diff(
                    DifferenceField::ApiKeySource,
                    DifferenceChange::Added,
                    "api_key:user"
                ),
            ]
        );
    }

    #[test]
    fn claude_baseline_is_tagged_by_kind() {
        let b = InitBaseline::Claude(ClaudeBaseline {
            permission_mode: "default".into(),
            api_key_source: BTreeMap::from([(AuthMode::Subscription, "none".into())]),
            plugins: vec![PluginEntry {
                name: "p".into(),
                path: "builtin".into(),
                source: "p@builtin".into(),
            }],
            agents: vec!["claude".into()],
            ..ClaudeBaseline::default()
        });
        let json = serde_json::to_value(&b).unwrap();
        assert_eq!(json["kind"], "claude_cli");
        assert_eq!(json["api_key_source"]["subscription"], "none");
        let back: InitBaseline = serde_json::from_value(json).unwrap();
        assert_eq!(back, b);
        assert_eq!(back.claude().unwrap().agents, ["claude"]);
        assert!(
            serde_json::from_value::<InitBaseline>(serde_json::json!({"kind": "codex_cli"}))
                .is_err()
        );
        assert!(
            serde_json::from_value::<InitBaseline>(serde_json::json!({"permission_mode": "x"}))
                .is_err()
        );
    }
}
