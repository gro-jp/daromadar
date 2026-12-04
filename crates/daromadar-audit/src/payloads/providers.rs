//! Providers (spec 08 §4.6; emitted by spec 05 through `ProviderStateStore`). Scope `sys`: profiles are per
//! installation.

use daromadar_types::{ActorId, ProviderId};
use serde::{Deserialize, Serialize};

use super::{AuthMode, PayloadRules, rule};
use crate::{AuditError, HexDigest};

code_enum! {
    /// The login state of a provider profile (`provider.login_changed.state`).
    pub enum LoginState {
        LoggedIn => "logged_in",
        LoggedOut => "logged_out",
        LoginFailed => "login_failed",
        KeyringLocked => "keyring_locked",
        ApiKeySet => "api_key_set",
        ApiKeyRemoved => "api_key_removed",
    }
}

/// `provider.login_changed` (sys/tx, `provider_profiles` update).
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct ProviderLoginChanged {
    pub provider_id: ProviderId,
    pub state: LoginState,
    pub auth_mode: AuthMode,
}

/// `provider.terms_acknowledged` (sys/tx, `provider_profiles` terms columns).
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct ProviderTermsAcknowledged {
    pub provider_id: ProviderId,
    pub terms_digest: HexDigest,
    pub quote_set_version: u32,
}

code_enum! {
    /// Spec 05 `ProviderState` (`provider.status_changed.from`, `.to`).
    pub enum ProviderState {
        Available => "available",
        Warning => "warning",
        Exhausted => "exhausted",
        Backoff => "backoff",
        AuthRequired => "auth_required",
        Uncertified => "uncertified",
        Disabled => "disabled",
    }
}

/// The fixed `window` values of `provider.status_changed`; the model window is `seven_day_model:<m>`
/// ([`SEVEN_DAY_MODEL_PREFIX`]).
pub const STATUS_WINDOWS: &[&str] = &[
    "five_hour",
    "seven_day",
    "overage",
    "api",
    "unknown",
    "provider",
];

/// The prefix of a per-model seven-day window (`seven_day_model:<m>`).
pub const SEVEN_DAY_MODEL_PREFIX: &str = "seven_day_model:";

/// `provider.status_changed` (sys/tx, `provider_status` row `(provider_id, quota_window)`). `window = provider` is
/// the row for provider-wide states such as `auth_required` and `uncertified`.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct ProviderStatusChanged {
    pub provider_id: ProviderId,
    pub window: String,
    pub from: ProviderState,
    pub to: ProviderState,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_error_class: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub utilization_permille: Option<u16>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resets_at_ms: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub backoff_until_ms: Option<i64>,
}

impl PayloadRules for ProviderStatusChanged {
    fn check(&self) -> Result<(), AuditError> {
        let w = self.window.as_str();
        let model = w.strip_prefix(SEVEN_DAY_MODEL_PREFIX);
        rule(
            STATUS_WINDOWS.contains(&w) || model.is_some_and(|m| !m.is_empty()),
            "provider.status_changed: unknown window",
        )
    }
}

/// `provider.version_changed` (sys/after).
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct ProviderVersionChanged {
    pub provider_id: ProviderId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub old_version: Option<String>,
    pub new_version: String,
    pub binary_sha256: HexDigest,
}

code_enum! {
    /// The kind of self-test (`provider.self_test.kind`).
    pub enum SelfTestKind {
        Static => "static",
        Canary => "canary",
    }
}

/// `provider.self_test` (sys/after): every self-test, static or canary.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct ProviderSelfTest {
    pub provider_id: ProviderId,
    pub kind: SelfTestKind,
    pub passed: bool,
    pub version: String,
    pub binary_sha256: HexDigest,
    /// Failure codes.
    pub failures: Vec<String>,
}

/// One difference a new init baseline accepted (`provider.version_certified.differences[]`, spec 05 §4.10).
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct BaselineDifference {
    pub field: String,
    pub change: String,
    pub name: String,
}

code_enum! {
    /// Who started a certification (`provider.version_certified.via`).
    pub enum CertificationVia {
        Console => "console",
        Cli => "cli",
        Api => "api",
        Daemon => "daemon",
    }
}

/// `provider.version_certified` (sys/tx, `provider_profiles` certification columns).
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct ProviderVersionCertified {
    pub provider_id: ProviderId,
    pub version: String,
    pub binary_sha256: HexDigest,
    pub baseline_digest: HexDigest,
    pub differences: Vec<BaselineDifference>,
    /// `--accept-changes` took effect.
    pub owner_accepted: bool,
    /// The owner who started the self-test; absent for an automatic one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub actor_id: Option<ActorId>,
    pub via: CertificationVia,
}

no_conditional_rules!(
    ProviderLoginChanged,
    ProviderTermsAcknowledged,
    ProviderVersionChanged,
    ProviderSelfTest,
    ProviderVersionCertified,
);
