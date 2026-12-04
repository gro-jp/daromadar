//! The provider harness (spec 05 §3.1) and what it reports: capabilities, health, login status, the
//! resume decision's input and output, and the dispatcher's pause signal (§4.9).

use daromadar_types::dispatch::AttemptGate;
use daromadar_types::{EpochMs, ProviderId, TurnId};
use serde::{Deserialize, Serialize};

use crate::events::ProviderEventSink;
use crate::reports::SelfTestReport;
use crate::types::{
    AuthMode, ProviderError, ProviderKind, TurnAttemptRef, TurnReceipt, TurnRequest, UsageScope,
    VendorSessionRef,
};

/// One provider: a vendor CLI or an API. `async_trait`, because the router holds
/// `Arc<dyn ProviderHarness>`.
#[async_trait::async_trait]
pub trait ProviderHarness: Send + Sync {
    /// The provider's id.
    fn id(&self) -> &ProviderId;
    /// What the provider can do.
    fn capabilities(&self) -> ProviderCapabilities;
    /// Binary present, version, certification, profile directory sane. No model call, no quota use.
    async fn health(&self) -> HealthReport;
    /// Vendor-reported auth state, through the vendor's own status command (§14). No quota use.
    async fn login_status(&self) -> Result<LoginStatus, ProviderError>;
    /// Version check and lockdown self-test (§4.10). A canary spends a minimal amount of quota.
    async fn self_test(&self, mode: SelfTestMode) -> Result<SelfTestReport, ProviderError>;
    /// Pure decision: may this turn resume the vendor session, or must it replay (§4.11)?
    fn resume_verdict(&self, prior: &VendorSessionRef, ctx: &ResumeContext) -> ResumeVerdict;
    /// Runs one turn attempt. `Err` only when nothing reached the vendor; every other failure is an
    /// `Ok(TurnReceipt)` whose `end` is `ProviderError` (§2).
    async fn execute_turn(
        &self,
        req: TurnRequest,
        sink: &dyn ProviderEventSink,
    ) -> Result<TurnReceipt, ProviderError>;
    /// Interrupts a turn attempt (§4.7). Closes the attempt's gate synchronously before the first signal
    /// (§4.6a). For an attempt that is still queued or starting the kind is latched. Idempotent;
    /// `Ok(false)` only if `execute_turn` of this attempt is not active.
    async fn interrupt(
        &self,
        turn: TurnAttemptRef,
        kind: InterruptKind,
    ) -> Result<bool, ProviderError>;
}

/// The facts only the runtime knows, for [`ProviderHarness::resume_verdict`] (§4.11). Until M2b the
/// runtime fills only `resume_enabled` meaningfully, and the verdict is always `Replay`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ResumeContext {
    /// The attempt number (crash-recovery attempts always replay).
    pub attempt: u32,
    /// Now.
    pub now_ms: EpochMs,
    /// The profile's current auth mode.
    pub auth_mode: AuthMode,
    /// The profile's certified version.
    pub certified_version: Option<String>,
    /// Digest of this turn's system prompt.
    pub system_prompt_digest: [u8; 32],
    /// Spec 16 §5.1 `ToolRegistry::catalog_digest()` for this turn.
    pub catalog_digest: [u8; 32],
    /// The run's rules digest.
    pub rules_digest: [u8; 32],
    /// The run's skill digest.
    pub skill_digest: Option<[u8; 32]>,
    /// The run's previous turn (any provider).
    pub previous_turn_id: Option<TurnId>,
    /// The latest transcript compaction, by turn number.
    pub compacted_since_turn_no: Option<u32>,
    /// Another live process holds this vendor session.
    pub session_in_use: bool,
    /// `routing.toml` `sessions.resume_max_idle`, in ms.
    pub max_idle_ms: u64,
    /// `routing.toml` `sessions.resume` AND `[providers.<id>] resume` (§4.11 condition 0). Claude's
    /// default is `false` until M2b, and `resume = true` for claude is a validation error until then.
    pub resume_enabled: bool,
}

/// The resume decision (§4.11).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ResumeVerdict {
    /// Resume the vendor session.
    Resume,
    /// Assemble the full context into a fresh session.
    Replay {
        /// The first condition of §4.11 that failed.
        reason: ReplayReason,
    },
}

string_enum! {
    /// Why a turn replays: one variant per condition of §4.11, in its order.
    pub enum ReplayReason {
        /// Condition 0: resume is switched off (`sessions.resume` or the provider's `resume`).
        ResumeDisabled => "resume_disabled",
        /// Condition 1: another provider or auth mode.
        ProviderOrAuthChanged => "provider_or_auth_changed",
        /// Condition 2: the session did not end cleanly.
        NotEndedCleanly => "not_ended_cleanly",
        /// Condition 3: a crash-recovery attempt.
        RecoveryAttempt => "recovery_attempt",
        /// Condition 4: the vendor version is not the certified one.
        VersionChanged => "version_changed",
        /// Condition 5: a system prompt, catalog, rules or skill digest changed.
        DigestChanged => "digest_changed",
        /// Condition 6: the transcript was compacted since the session's last turn.
        Compacted => "compacted",
        /// Condition 7: another provider ran a turn in between.
        OtherProviderTurn => "other_provider_turn",
        /// Condition 8: another live process holds the session.
        SessionInUse => "session_in_use",
        /// Condition 9: the session has been idle longer than `sessions.resume_max_idle`.
        Idle => "idle",
    }
}

/// What a provider can do (§3.1).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ProviderCapabilities {
    /// Its kind.
    pub kind: ProviderKind,
    /// How tools reach its turns.
    pub tool_path: ToolPath,
    /// All: `true`.
    pub tool_less_turns: bool,
    /// codex, agy and API: a structured-output path; claude: `false`, always (§13).
    pub structured_output: bool,
    /// CLIs: `true`; API: `false` (stateless).
    pub vendor_resume: bool,
    /// claude and agy: `true`; codex and API: `false`. `true` → the attempt's gate starts `Waiting`.
    pub reports_tool_inventory: bool,
    /// Which usage fields can be reported, and how each counts (§9.2).
    pub usage: UsageCapabilities,
    /// Where rate-limit signals come from.
    pub rate_limit_signal: RateLimitSignal,
    /// Whether turns take image input.
    pub image_input: bool,
    /// From `routing.toml`.
    pub max_concurrent_turns: u32,
}

impl ProviderCapabilities {
    /// The gate of a new attempt (§4.6a): `Waiting` for a provider that reports a tool inventory at init
    /// (claude, agy), `Open` otherwise (codex, `api:*`).
    pub fn new_attempt_gate(&self) -> AttemptGate {
        if self.reports_tool_inventory {
            AttemptGate::waiting()
        } else {
            AttemptGate::already_open()
        }
    }
}

/// How tools reach a provider's turns.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ToolPath {
    /// The daromadar MCP server over loopback HTTP (CLIs).
    McpHttp,
    /// The in-process tool loop (API providers, from `m6-router`).
    InProcess,
}

/// Which `Usage` fields a provider can report, and the scope of each (§9.2). `None` means the vendor
/// never reports the field: it is `Unavailable`, or daromadar derives it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct UsageCapabilities {
    /// `input_tokens`.
    pub input_tokens: Option<UsageScope>,
    /// `cache_read_input_tokens`.
    pub cache_read_input_tokens: Option<UsageScope>,
    /// `cache_write_input_tokens`.
    pub cache_write_input_tokens: Option<UsageScope>,
    /// `output_tokens`.
    pub output_tokens: Option<UsageScope>,
    /// `reasoning_output_tokens`.
    pub reasoning_output_tokens: Option<UsageScope>,
    /// `total_tokens`.
    pub total_tokens: Option<UsageScope>,
    /// `cost_estimate_usd_micros`.
    pub cost_estimate_usd_micros: Option<UsageScope>,
    /// `context_window`.
    pub context_window: Option<UsageScope>,
}

impl UsageCapabilities {
    /// `true` when any field is `CumulativeSession`: the harness then fills `usage_snapshot` (§9.2 rule 2).
    pub fn any_cumulative(&self) -> bool {
        [
            self.input_tokens,
            self.cache_read_input_tokens,
            self.cache_write_input_tokens,
            self.output_tokens,
            self.reasoning_output_tokens,
            self.total_tokens,
            self.cost_estimate_usd_micros,
            self.context_window,
        ]
        .contains(&Some(UsageScope::CumulativeSession))
    }
}

/// Where a provider's rate-limit signals come from (§10.2).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum RateLimitSignal {
    /// Structured events in the stream (claude `rate_limit_event`).
    Structured,
    /// Error text only (codex without the quota probe).
    ErrorText,
    /// A usage command (agy `/usage`, codex with `quota_probe = "app_server"`).
    UsageCommand,
    /// HTTP headers (API providers).
    HttpHeaders,
}

string_enum! {
    /// How a turn is interrupted (§4.7).
    pub enum InterruptKind {
        /// SIGINT first (after the init gate passed).
        Graceful => "graceful",
        /// SIGTERM, then SIGKILL.
        Kill => "kill",
    }
}

/// The kind of self-test (§4.10).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum SelfTestMode {
    /// No model call.
    Static,
    /// One minimal turn.
    Canary {
        /// `providers self-test --accept-changes` (§4.10 owner certification).
        accept_changes: bool,
    },
}

/// The dispatcher's signal for one turn attempt (§4.9). When `paused` or `asked_user` becomes true, the
/// model has been told to end its turn; the harness waits `defaults.pause_grace` for the terminal event.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct TurnSignal {
    /// A call of the attempt waits for the owner's approval.
    pub paused: bool,
    /// A call of the attempt asked the owner a question.
    pub asked_user: bool,
    /// Calls being dispatched now (an in-flight dispatch suspends the idle timer).
    pub inflight_calls: u32,
}

/// What [`ProviderHarness::health`] found.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct HealthReport {
    /// The vendor binary resolved (CLI providers; an API provider has no binary).
    pub binary_present: bool,
    /// The version it reports.
    pub version: Option<String>,
    /// The resolved version and binary equal the certified pair.
    pub certified: bool,
    /// The profile directory exists with mode 0700 (CLI providers; an API provider has none).
    pub profile_dir_ok: bool,
}

/// The vendor-reported login state (§14.4). Never holds credentials or the vendor's output.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LoginStatus {
    /// Logged in.
    LoggedIn {
        /// `subscription`, or the vendor's own method name.
        method: String,
        /// When the login expires, if the vendor says.
        expires_at_ms: Option<EpochMs>,
    },
    /// Not logged in.
    LoggedOut,
    /// The OS keyring is locked.
    KeyringLocked,
    /// API-key mode.
    ApiKey {
        /// The vault handle, when daromadar holds the key (agy, `api:*`).
        handle: Option<String>,
    },
    /// The status could not be read. `detail` is a reason code, never the vendor's output.
    Unknown {
        /// A reason code.
        detail: String,
    },
}

string_enum! {
    /// The `provider_profiles.login_status` column: the variant of [`LoginStatus`].
    pub enum LoginStatusKind {
        /// [`LoginStatus::LoggedIn`].
        LoggedIn => "logged_in",
        /// [`LoginStatus::LoggedOut`].
        LoggedOut => "logged_out",
        /// [`LoginStatus::KeyringLocked`].
        KeyringLocked => "keyring_locked",
        /// [`LoginStatus::ApiKey`].
        ApiKey => "api_key",
        /// [`LoginStatus::Unknown`].
        Unknown => "unknown",
    }
}

/// The `provider_profiles.login_detail` column: `method` and `expires_at_ms` from [`LoginStatus`]; never
/// credentials. Stored as a JSON object (`{}` when both are absent).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct LoginDetail {
    /// The login method.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub method: Option<String>,
    /// When the login expires.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_at_ms: Option<EpochMs>,
}

impl LoginStatus {
    /// The two profile columns this status is stored in. The handle of `ApiKey` lives in
    /// `credential_handle` and the detail of `Unknown` is not stored.
    pub fn to_columns(&self) -> (LoginStatusKind, LoginDetail) {
        match self {
            LoginStatus::LoggedIn {
                method,
                expires_at_ms,
            } => (
                LoginStatusKind::LoggedIn,
                LoginDetail {
                    method: Some(method.clone()),
                    expires_at_ms: *expires_at_ms,
                },
            ),
            LoginStatus::LoggedOut => (LoginStatusKind::LoggedOut, LoginDetail::default()),
            LoginStatus::KeyringLocked => (LoginStatusKind::KeyringLocked, LoginDetail::default()),
            LoginStatus::ApiKey { .. } => (LoginStatusKind::ApiKey, LoginDetail::default()),
            LoginStatus::Unknown { .. } => (LoginStatusKind::Unknown, LoginDetail::default()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use daromadar_types::dispatch::GateState;

    fn caps(reports_tool_inventory: bool) -> ProviderCapabilities {
        ProviderCapabilities {
            kind: ProviderKind::ClaudeCli,
            tool_path: ToolPath::McpHttp,
            tool_less_turns: true,
            structured_output: false,
            vendor_resume: true,
            reports_tool_inventory,
            usage: UsageCapabilities::default(),
            rate_limit_signal: RateLimitSignal::Structured,
            image_input: false,
            max_concurrent_turns: 1,
        }
    }

    #[test]
    fn gate_initial_state_follows_inventory() {
        assert_eq!(caps(true).new_attempt_gate().state(), GateState::Waiting);
        assert_eq!(caps(false).new_attempt_gate().state(), GateState::Open);
    }

    #[test]
    fn cumulative_usage_fields() {
        let mut u = UsageCapabilities::default();
        assert!(!u.any_cumulative());
        u.input_tokens = Some(UsageScope::PerTurn);
        u.context_window = Some(UsageScope::PerProcess);
        assert!(!u.any_cumulative());
        u.cost_estimate_usd_micros = Some(UsageScope::CumulativeSession);
        assert!(u.any_cumulative());
    }

    #[test]
    fn replay_reasons_follow_the_ten_conditions() {
        assert_eq!(ReplayReason::ALL.len(), 10);
        assert_eq!(ReplayReason::ResumeDisabled.as_str(), "resume_disabled");
        assert_eq!(InterruptKind::NAMES, ["graceful", "kill"]);
    }

    #[test]
    fn login_status_columns() {
        assert_eq!(
            LoginStatusKind::NAMES,
            [
                "logged_in",
                "logged_out",
                "keyring_locked",
                "api_key",
                "unknown"
            ]
        );
        let (kind, detail) = LoginStatus::LoggedIn {
            method: "subscription".into(),
            expires_at_ms: Some(5),
        }
        .to_columns();
        assert_eq!(kind, LoginStatusKind::LoggedIn);
        assert_eq!(
            serde_json::to_string(&detail).unwrap(),
            r#"{"method":"subscription","expires_at_ms":5}"#
        );
        for (status, kind) in [
            (LoginStatus::LoggedOut, LoginStatusKind::LoggedOut),
            (LoginStatus::KeyringLocked, LoginStatusKind::KeyringLocked),
            (
                LoginStatus::ApiKey {
                    handle: Some("vault://providers/k".into()),
                },
                LoginStatusKind::ApiKey,
            ),
            (
                LoginStatus::Unknown {
                    detail: "unparsable".into(),
                },
                LoginStatusKind::Unknown,
            ),
        ] {
            assert_eq!(status.to_columns(), (kind, LoginDetail::default()));
        }
        assert_eq!(
            serde_json::to_string(&LoginDetail::default()).unwrap(),
            "{}"
        );
        assert_eq!(
            serde_json::from_str::<LoginDetail>("{}").unwrap(),
            LoginDetail::default()
        );
    }
}
