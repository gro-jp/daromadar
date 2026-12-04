//! The turn types of spec 05 §2: what the runtime hands a harness for one turn attempt, and what the
//! harness returns.
//!
//! All timestamps are `i64` ms since the Unix epoch ([`EpochMs`]); durations are `u64` ms.

use daromadar_types::dispatch::{AttemptGate, ImagePart, McpToken};
use daromadar_types::usage::Usage;
use daromadar_types::{
    EpochMs, ProviderId, RawUsage, RunId, TraceContext, TriggerOrigin, TurnId, WorkspaceId,
};
use serde::{Deserialize, Serialize};

use crate::harness::{InterruptKind, TurnSignal};
use crate::quota::{QuotaWindow, RateLimitObservation};

string_enum! {
    /// What kind of provider a profile is (`provider_profiles.kind`, spec 13).
    pub enum ProviderKind {
        /// The `claude` CLI (§5).
        ClaudeCli => "claude_cli",
        /// The `codex` CLI (§6).
        CodexCli => "codex_cli",
        /// The `agy` CLI (§7).
        AgyCli => "agy_cli",
        /// Anthropic Messages API (§8.2).
        AnthropicMessages => "anthropic_messages",
        /// OpenAI-compatible Chat Completions API (§8.3).
        OpenAiChat => "openai_chat",
    }
}

impl ProviderKind {
    /// `true` for the three vendor CLIs (one subprocess per turn, a profile directory).
    pub const fn is_cli(self) -> bool {
        matches!(
            self,
            ProviderKind::ClaudeCli | ProviderKind::CodexCli | ProviderKind::AgyCli
        )
    }

    /// Whether a provider id may have this kind (spec 13's two `provider_profiles` CHECKs): a CLI kind only
    /// under its own id (`kind = provider_id || '_cli'`), an API kind only under `api:<name>`.
    pub fn fits(self, id: &ProviderId) -> bool {
        match self {
            ProviderKind::ClaudeCli => id.as_str() == daromadar_types::provider::CLAUDE,
            ProviderKind::CodexCli => id.as_str() == daromadar_types::provider::CODEX,
            ProviderKind::AgyCli => id.as_str() == daromadar_types::provider::AGY,
            ProviderKind::AnthropicMessages | ProviderKind::OpenAiChat => id.is_api(),
        }
    }
}

string_enum! {
    /// How a provider authenticates (`provider_profiles.auth_mode`).
    pub enum AuthMode {
        /// The owner's subscription login, through the vendor's own flow.
        Subscription => "subscription",
        /// A `claude setup-token` value from the vault (claude only, from M4).
        OauthToken => "oauth_token",
        /// An API key: the vendor's own stored login (claude, codex) or a vault handle.
        ApiKey => "api_key",
        /// No authentication (loopback `openai_chat` only).
        None => "none",
    }
}

string_enum! {
    /// Reasoning effort a routing role may set (`routing.toml` `effort`). Never passed to claude before M6.
    pub enum Effort {
        /// `low`.
        Low => "low",
        /// `medium`.
        Medium => "medium",
        /// `high`.
        High => "high",
        /// `xhigh`.
        Xhigh => "xhigh",
        /// `max`.
        Max => "max",
    }
}

/// One turn attempt, as the runtime hands it to [`ProviderHarness::execute_turn`](crate::harness::ProviderHarness::execute_turn).
#[derive(Debug)]
pub struct TurnRequest {
    /// The run's workspace.
    pub workspace_id: WorkspaceId,
    /// The run.
    pub run_id: RunId,
    /// The attempt's `turns.turn_id` (an auxiliary call's own id).
    pub turn_id: TurnId,
    /// The turn number.
    pub turn_no: u32,
    /// 1-based for turn attempts (> 1 = crash-recovery attempt); 0 for an auxiliary call without a `turns` row.
    pub attempt: u32,
    /// The run's trigger.
    pub trigger: TriggerOrigin,
    /// The routing role that selected this provider.
    pub role: String,
    /// From routing; `None` = the vendor's default (never `None` for codex).
    pub model: Option<String>,
    /// From routing.
    pub effort: Option<Effort>,
    /// Assembled by the runtime; stable within a vendor session.
    pub system_prompt: String,
    /// The input of this attempt.
    pub input: TurnInput,
    /// Fresh session or vendor-session resume.
    pub session: SessionDirective,
    /// How tools reach the turn.
    pub tools: ToolExposure,
    /// Tribunal and structured turns.
    pub output_schema: Option<serde_json::Value>,
    /// The last cumulative snapshot of the resumed session (`None` on `Fresh`; always `None` until M2b).
    pub prior_usage_snapshot: Option<UsageSnapshot>,
    /// Deadline and timeouts.
    pub limits: TurnLimits,
    /// The dispatcher's pause signal for this attempt (§4.9).
    pub control: tokio::sync::watch::Receiver<TurnSignal>,
    /// Admission of this attempt's tool calls (§4.6a); one per attempt.
    pub gate: AttemptGate,
    /// The attempt's trace context.
    pub trace: TraceContext,
}

/// The input of one attempt.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TurnInput {
    /// Fresh session: the full replayed context (transcript items rendered by the runtime).
    Replay {
        /// The items, in order.
        items: Vec<InputItem>,
    },
    /// Vendor session resume: only what is new since that session's last turn.
    Continue {
        /// The items, in order.
        items: Vec<InputItem>,
    },
}

/// One input item.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum InputItem {
    /// Text in the owner position (or the rendered replay, for CLIs).
    UserText(String),
    /// An earlier assistant message (API providers only; CLIs get replay as rendered text).
    AssistantText(String),
    /// An earlier tool call (API providers only).
    ToolCall {
        /// The vendor's call id.
        call_id: String,
        /// The tool name.
        tool: String,
        /// The parsed arguments.
        arguments: serde_json::Value,
        /// `openai_chat`: the streamed argument string, rendered verbatim (§8.1a).
        raw_arguments: Option<String>,
    },
    /// The result of an earlier tool call (API providers only).
    ToolResult {
        /// The call it answers.
        call_id: String,
        /// The result text.
        text: String,
        /// Images of the result.
        images: Vec<ImagePart>,
        /// Whether the result is an error.
        is_error: bool,
    },
}

/// Whether the attempt starts a fresh vendor session or resumes one (§4.11).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SessionDirective {
    /// A new session with this id.
    Fresh {
        /// The session id daromadar chose.
        session_uuid: uuid::Uuid,
    },
    /// Resume the vendor session with this id (never before M2b).
    Resume {
        /// The vendor's session id.
        vendor_session_id: String,
    },
}

/// How tools reach a turn. The in-process exposure of the API providers (`InProcess`) arrives with
/// `m6-router`.
#[derive(Debug)]
pub enum ToolExposure {
    /// CLI providers: the daromadar MCP endpoint of this turn attempt. The token's hash is durable on the
    /// turns row from the `begin_turn` commit until the attempt ends; whether a `tools/call` runs is
    /// decided by [`TurnRequest::gate`], not by the token.
    Mcp {
        /// `http://127.0.0.1:<port>/mcp`.
        url: url::Url,
        /// The per-turn bearer (redacted `Debug`, zeroized).
        bearer: McpToken,
        /// Always `"daromadar"`.
        server_name: &'static str,
        /// Spec 16 §5.1 `ToolRegistry::expected_tools()`, copied by the runtime.
        expected_tools: Vec<String>,
        /// Spec 16 §5.1 `ToolRegistry::catalog_digest()`, copied by the runtime.
        catalog_digest: [u8; 32],
        /// `daromadar.toml` `mcp.client_timeout`, in ms.
        client_timeout_ms: u64,
    },
    /// Tribunal and other tool-less turns.
    None,
}

/// The MCP server name of every CLI turn.
pub const MCP_SERVER_NAME: &str = "daromadar";

/// Deadline and timeouts of one attempt (`routing.toml` `[defaults]`, converted to ms).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TurnLimits {
    /// Absolute wall clock: attempt start + `defaults.turn_timeout`.
    pub deadline_ms: EpochMs,
    /// `defaults.idle_timeout`.
    pub idle_timeout_ms: u64,
    /// `defaults.startup_timeout`.
    pub startup_timeout_ms: u64,
    /// API providers: model requests per turn.
    pub max_model_requests: u32,
    /// API providers: output tokens per request.
    pub max_output_tokens: u32,
}

/// Names one turn attempt for [`ProviderHarness::interrupt`](crate::harness::ProviderHarness::interrupt).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct TurnAttemptRef {
    /// The run.
    pub run_id: RunId,
    /// The turn number.
    pub turn_no: u32,
    /// The attempt number.
    pub attempt: u32,
}

string_enum! {
    /// The class of a provider failure (`provider_status.last_error_class`, spec 08 `turn.finished`). There
    /// is no class for quota: a quota or rate limit is [`TurnEnd::QuotaExhausted`].
    pub enum ProviderErrorClass {
        /// A transient failure.
        Transient => "transient",
        /// The vendor is overloaded (5xx).
        Overloaded => "overloaded",
        /// Turn deadline, idle timeout, or no init within the startup limit.
        Timeout => "timeout",
        /// Spawn failure, crash, unexplained non-zero exit (never for a stop this daemon started).
        ProcessFailed => "process_failed",
        /// A malformed or unexpected stream.
        ProtocolError => "protocol_error",
        /// An init without a connected `daromadar` server and no other fault.
        ToolTransportFailed => "tool_transport_failed",
        /// Login missing or expired.
        AuthRequired => "auth_required",
        /// A locked OS keyring.
        KeyringLocked => "keyring_locked",
        /// The vault is sealed.
        VaultSealed => "vault_sealed",
        /// The lockdown gate failed on affirmative evidence.
        LockdownViolation => "lockdown_violation",
        /// The profile drifted from the certified configuration.
        ConfigDrift => "config_drift",
        /// The binary's version is not the certified one.
        VersionUncertified => "version_uncertified",
        /// A resumed vendor session is missing.
        SessionUnavailable => "session_unavailable",
        /// The context window overflowed.
        ContextOverflow => "context_overflow",
        /// The request is invalid.
        InvalidRequest => "invalid_request",
        /// The vendor refused, also when a fallback model answered after the refusal.
        Refusal => "refusal",
        /// The provider's slot or profile lock stayed busy.
        Busy => "busy",
        /// Anything else.
        Unknown => "unknown",
    }
}

/// A provider failure. `detail` is scrubbed and never holds prompt text or vendor output.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[error("provider error {class}: {detail}")]
pub struct ProviderError {
    /// The class.
    pub class: ProviderErrorClass,
    /// A scrubbed reason code or short detail.
    pub detail: String,
    /// `Some` exactly when `class` is `LockdownViolation`.
    pub lockdown: Option<LockdownReport>,
}

impl ProviderError {
    /// An error of `class` without a lockdown report.
    pub fn new(class: ProviderErrorClass, detail: impl Into<String>) -> Self {
        Self {
            class,
            detail: detail.into(),
            lockdown: None,
        }
    }

    /// A `LockdownViolation` carrying its report.
    pub fn lockdown(report: LockdownReport, detail: impl Into<String>) -> Self {
        Self {
            class: ProviderErrorClass::LockdownViolation,
            detail: detail.into(),
            lockdown: Some(report),
        }
    }
}

string_enum! {
    /// Where a lockdown violation was found (spec 08 `provider.lockdown_violation.phase`).
    pub enum LockdownPhase {
        /// The init evidence failed, came twice with different content, or model output came before it.
        InitGate => "init_gate",
        /// A native, foreign or non-allowlisted tool, item or step was observed in the stream.
        MidStream => "mid_stream",
    }
}

/// What the caller needs for the audit event (§4.6 step 3). One per `execute_turn`: the phase is the first
/// violation's, the codes are all that were seen. Codes hold names and types only, never arguments.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LockdownReport {
    /// The first violation's phase.
    pub phase: LockdownPhase,
    /// Whether the prompt had been written.
    pub prompt_sent: bool,
    /// Every violation code seen (`unexpected_tool:<name>`, `baseline_mismatch`, …).
    pub violations: Vec<String>,
}

/// What a harness returns for an attempt that reached the vendor (and for one stopped by a closed gate).
#[derive(Clone, Debug, PartialEq)]
pub struct TurnReceipt {
    /// The provider.
    pub provider: ProviderId,
    /// Its kind.
    pub kind: ProviderKind,
    /// The version the vendor reported.
    pub vendor_version: Option<String>,
    /// The model the vendor reported.
    pub model_reported: Option<String>,
    /// `false` when the vendor flag or key for the effort is not confirmed.
    pub effort_applied: bool,
    /// The vendor session of this attempt.
    pub vendor_session: Option<VendorSessionRef>,
    /// How the attempt ended.
    pub end: TurnEnd,
    /// CLI: the prompt was written; API: a request was sent. `false` → the runtime releases the budget
    /// reservation instead of reconciling it.
    pub prompt_sent: bool,
    /// A refusal marker was read, whatever `end` says.
    pub refusal_seen: bool,
    /// `Some` exactly when `end` is `ProviderError{LockdownViolation}`.
    pub lockdown: Option<LockdownReport>,
    /// Spec 08 `turn.finished.gate`.
    pub init_gate: InitGateOutcome,
    /// The final text, when the attempt produced one.
    pub final_text: Option<String>,
    /// Always `None` for claude (§13).
    pub structured_output: Option<serde_json::Value>,
    /// This attempt's usage only (§9).
    pub usage: Usage,
    /// The current cumulative raw counters, whenever any usage field of the provider is
    /// `CumulativeSession` (§9.2), for the next delta.
    pub usage_snapshot: Option<UsageSnapshot>,
    /// API providers: this attempt's assistant texts, calls and results in order; CLIs: empty.
    pub transcript_items: Vec<InputItem>,
    /// Rate-limit observations of the attempt.
    pub rate_limits: Vec<RateLimitObservation>,
    /// Timing points.
    pub timings: TurnTimings,
    /// CLI: how the process ended.
    pub exit: Option<ExitInfo>,
    /// Vendor-side compactions.
    pub compactions: u32,
    /// Native tool calls the vendor denied.
    pub native_denials: u32,
    /// API: HTTP requests of the loop.
    pub model_requests: u32,
}

/// Timing points of one attempt.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct TurnTimings {
    /// When the vendor process was spawned (`None` when nothing was spawned).
    pub spawned_at_ms: Option<EpochMs>,
    /// When the first output line arrived.
    pub first_output_at_ms: Option<EpochMs>,
    /// When the attempt ended.
    pub ended_at_ms: EpochMs,
}

/// How a process ended.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ExitInfo {
    /// The exit code, when it exited.
    pub code: Option<i32>,
    /// The signal number, when a signal ended it.
    pub signal: Option<i32>,
}

/// How an attempt ended (the runtime maps it with the ledger state to the turn outcome).
#[derive(Clone, Debug, PartialEq)]
pub enum TurnEnd {
    /// The vendor's terminal success event.
    Completed,
    /// API loop: a tool result stopped the turn.
    StoppedByTool {
        /// What stopped it.
        reason: ToolStop,
    },
    /// A quota or rate limit.
    QuotaExhausted {
        /// When the window resets, if known.
        resets_at_ms: Option<EpochMs>,
        /// The window.
        window: QuotaWindow,
    },
    /// A provider failure.
    ProviderError {
        /// The class.
        class: ProviderErrorClass,
        /// Scrubbed; never prompt text.
        detail: String,
    },
    /// Owner cancel, lease loss, shutdown, or a gate the runtime closed.
    Interrupted {
        /// The last signal kind sent.
        kind: InterruptKind,
    },
}

/// A sticky stop fact, reported once right after the signal (§2.1, spec 12 §4.3).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum StopFact {
    /// A lockdown violation.
    LockdownViolation,
    /// A refusal marker.
    Refusal,
}

/// The two sticky flags of an attempt (spec 12 §4.3).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct StopFacts {
    /// A lockdown violation was observed.
    pub violation: bool,
    /// A refusal marker was observed.
    pub refusal: bool,
}

impl StopFacts {
    /// Adds a fact (the flags only grow).
    pub fn add(&mut self, fact: StopFact) {
        match fact {
            StopFact::LockdownViolation => self.violation = true,
            StopFact::Refusal => self.refusal = true,
        }
    }
}

/// What stopped an API loop.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ToolStop {
    /// A call needs the owner's approval.
    PendingApproval,
    /// A call asked the owner a question.
    AskedUser,
    /// The turn was paused.
    Paused,
}

string_enum! {
    /// Whether the attempt's init gate passed (spec 08 `turn.finished.gate`).
    pub enum InitGateOutcome {
        /// No inventory at init (codex, `api:*`).
        NotApplicable => "not_applicable",
        /// The gate passed.
        Passed => "passed",
        /// A `phase = init_gate` violation, also one after a pass.
        Failed => "failed",
        /// The attempt ended before the gate passed, without such a violation.
        NotReached => "not_reached",
    }
}

/// A vendor session the next turn may resume (`runs.vendor_session`, the canonical JSON of this struct;
/// spec 13). Never resumed before M2b.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct VendorSessionRef {
    /// The provider.
    pub provider: ProviderId,
    /// The vendor's session id.
    pub vendor_session_id: String,
    /// The vendor version of the session's last turn.
    pub vendor_version: String,
    /// The auth mode of the session.
    pub auth_mode: AuthMode,
    /// Digest of the system prompt (`daromadar.provider.system-prompt.v1`).
    #[serde(with = "crate::hex::digest")]
    pub system_prompt_digest: [u8; 32],
    /// `ToolExposure` catalog digest of the session's last turn.
    #[serde(with = "crate::hex::digest")]
    pub catalog_digest: [u8; 32],
    /// The rules digest pinned on the run.
    #[serde(with = "crate::hex::digest")]
    pub rules_digest: [u8; 32],
    /// The skill digest pinned on the run.
    #[serde(with = "crate::hex::opt_digest")]
    pub skill_digest: Option<[u8; 32]>,
    /// The session's last turn attempt.
    pub last_turn_id: TurnId,
    /// Its turn number.
    pub last_turn_no: u32,
    /// When it was last used.
    pub last_used_at_ms: EpochMs,
    /// Terminal success event and exit 0, not interrupted, not recovered, no refusal marker and no
    /// unexpected user line (§4.11 condition 2). The runtime only clears it.
    pub ended_cleanly: bool,
    /// The cumulative vendor counters after `last_turn_no`; `None` when no field of the provider is
    /// `CumulativeSession`.
    pub usage_snapshot: Option<UsageSnapshot>,
}

/// The cumulative raw usage counters of a vendor session after a turn (§9.1).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct UsageSnapshot {
    /// The provider.
    pub provider: ProviderId,
    /// The session the counters belong to.
    pub vendor_session_id: String,
    /// The counters (cost included).
    pub raw: RawUsage,
}

string_enum! {
    /// How a vendor's usage field counts (§9.2): only `CumulativeSession` fields are differenced, and only
    /// on `Resume`.
    pub enum UsageScope {
        /// Per turn.
        PerTurn => "per_turn",
        /// Per process.
        PerProcess => "per_process",
        /// Cumulative over the vendor session.
        CumulativeSession => "cumulative_session",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use daromadar_types::SeededIdGen;

    #[test]
    fn stored_names_match_spec_13_and_05() {
        assert_eq!(
            ProviderKind::NAMES,
            [
                "claude_cli",
                "codex_cli",
                "agy_cli",
                "anthropic_messages",
                "openai_chat"
            ]
        );
        assert_eq!(
            AuthMode::NAMES,
            ["subscription", "oauth_token", "api_key", "none"]
        );
        assert_eq!(
            InitGateOutcome::NAMES,
            ["not_applicable", "passed", "failed", "not_reached"]
        );
        assert_eq!(LockdownPhase::NAMES, ["init_gate", "mid_stream"]);
        assert_eq!(Effort::NAMES, ["low", "medium", "high", "xhigh", "max"]);
        assert_eq!(ProviderErrorClass::ALL.len(), 18);
        for class in ProviderErrorClass::ALL {
            let text = class.as_str();
            assert_eq!(text.parse::<ProviderErrorClass>().unwrap(), *class);
            // spec 13's `last_error_class` CHECK: ^[a-z][a-z0-9_]{0,63}$
            assert!(text.bytes().all(|b| b.is_ascii_lowercase() || b == b'_'));
        }
        assert!("Transient".parse::<ProviderErrorClass>().is_err());
    }

    #[test]
    fn kind_fits_its_provider_ids() {
        let api = ProviderId::api("ollama").unwrap();
        for (id, kind) in [
            (ProviderId::claude(), ProviderKind::ClaudeCli),
            (ProviderId::codex(), ProviderKind::CodexCli),
            (ProviderId::agy(), ProviderKind::AgyCli),
        ] {
            assert!(kind.is_cli() && kind.fits(&id));
            assert!(!kind.fits(&api));
            assert!(!ProviderKind::OpenAiChat.fits(&id));
        }
        assert!(!ProviderKind::ClaudeCli.fits(&ProviderId::codex()));
        assert!(ProviderKind::AnthropicMessages.fits(&api) && ProviderKind::OpenAiChat.fits(&api));
        assert!(!ProviderKind::AnthropicMessages.is_cli());
    }

    #[test]
    fn errors_and_stop_facts() {
        let e = ProviderError::new(ProviderErrorClass::Busy, "slot_wait");
        assert_eq!(e.to_string(), "provider error busy: slot_wait");
        assert!(e.lockdown.is_none());
        let report = LockdownReport {
            phase: LockdownPhase::InitGate,
            prompt_sent: true,
            violations: vec!["unexpected_tool:Read".into()],
        };
        let l = ProviderError::lockdown(report.clone(), "init");
        assert_eq!(
            (l.class, l.lockdown),
            (ProviderErrorClass::LockdownViolation, Some(report))
        );
        let mut facts = StopFacts::default();
        facts.add(StopFact::Refusal);
        assert_eq!(
            facts,
            StopFacts {
                violation: false,
                refusal: true
            }
        );
        facts.add(StopFact::LockdownViolation);
        facts.add(StopFact::Refusal);
        assert_eq!(
            facts,
            StopFacts {
                violation: true,
                refusal: true
            }
        );
    }

    #[test]
    fn vendor_session_is_canonical_json() {
        let ids = SeededIdGen::new(3);
        let r = VendorSessionRef {
            provider: ProviderId::claude(),
            vendor_session_id: "s-1".into(),
            vendor_version: "2.1.332".into(),
            auth_mode: AuthMode::Subscription,
            system_prompt_digest: [1; 32],
            catalog_digest: [2; 32],
            rules_digest: [3; 32],
            skill_digest: None,
            last_turn_id: TurnId::generate(&ids),
            last_turn_no: 4,
            last_used_at_ms: 1_767_225_600_000,
            ended_cleanly: true,
            usage_snapshot: Some(UsageSnapshot {
                provider: ProviderId::claude(),
                vendor_session_id: "s-1".into(),
                raw: RawUsage {
                    input: Some(5),
                    cost_usd_micros: Some(7),
                    ..RawUsage::default()
                },
            }),
        };
        let json = serde_json::to_value(&r).unwrap();
        assert_eq!(json["auth_mode"], "subscription");
        assert_eq!(json["catalog_digest"], "02".repeat(32));
        assert_eq!(json["skill_digest"], serde_json::Value::Null);
        assert_eq!(serde_json::from_value::<VendorSessionRef>(json).unwrap(), r);
    }
}
