//! The events a harness emits while a turn runs (spec 05 §2.1).
//!
//! Observed tool calls are informational: the authoritative record of a tool call is the ledger row the
//! dispatch pipeline writes. An observed call to anything other than the daromadar server is a lockdown
//! violation (§4.6).

use daromadar_types::usage::Usage;

use crate::quota::RateLimitObservation;
use crate::reports::PluginEntry;
use crate::types::StopFact;

/// One event of a running turn.
#[derive(Clone, Debug, PartialEq)]
pub enum ProviderEvent {
    /// The vendor process was spawned.
    Spawned {
        /// Its pid, when the OS reported one.
        pid: Option<u32>,
        /// `daromadar.provider.argv.v1` digest of the argv (the environment is never included).
        argv_digest: [u8; 32],
    },
    /// The version the vendor reported.
    VendorVersion {
        /// The version string.
        version: String,
    },
    /// The vendor session of the attempt.
    VendorSession {
        /// The vendor's session id.
        vendor_session_id: String,
        /// Whether it was resumed.
        resumed: bool,
    },
    /// Claude `system/init`, agy `init`.
    Init(InitSnapshot),
    /// Emitted after [`TurnRequest::gate`](crate::types::TurnRequest::gate) was opened (§4.6a);
    /// informational, it opens nothing.
    GatePassed,
    /// Right after the signal; the runtime's sink notes it at once.
    StopFact(StopFact),
    /// Content-bearing: a piece of assistant text.
    AssistantDelta {
        /// The text.
        text: String,
    },
    /// Content-bearing: a whole assistant message.
    AssistantMessage {
        /// The text.
        text: String,
    },
    /// Content-bearing: only what the vendor exposes.
    ReasoningSummary {
        /// The text.
        text: String,
    },
    /// A tool call seen in the stream.
    ToolCallObserved {
        /// The vendor's call id.
        vendor_call_id: Option<String>,
        /// The MCP server, when the vendor names one.
        server: Option<String>,
        /// The tool name.
        tool: String,
    },
    /// A tool result seen in the stream: the proof that a result was delivered (spec 12 §11.5).
    ToolResultObserved {
        /// The vendor's call id.
        vendor_call_id: Option<String>,
        /// Whether the result was an error.
        is_error: bool,
    },
    /// The vendor denied a native tool.
    NativeToolDenied {
        /// The tool name.
        tool: String,
        /// Where the denial was seen.
        source: DenySource,
    },
    /// Live display only, never accounting.
    UsageProgress {
        /// The usage so far.
        usage: Usage,
    },
    /// A rate-limit observation (§10.2).
    RateLimit(RateLimitObservation),
    /// The vendor retries a request.
    Retry {
        /// Its attempt number.
        attempt: u32,
        /// The vendor's limit.
        max_retries: Option<u32>,
        /// The delay before the retry.
        delay_ms: Option<u64>,
        /// The vendor's category.
        category: String,
    },
    /// A vendor-side compaction.
    Compaction {
        /// `auto` or `manual`.
        trigger: String,
        /// Tokens before it.
        pre_tokens: Option<u64>,
    },
    /// A warning; `detail` is scrubbed and holds no content.
    Warning {
        /// The code.
        code: WarningCode,
        /// A short scrubbed detail.
        detail: String,
    },
}

impl ProviderEvent {
    /// `true` for the events the runtime persists to `daromadar.messages`.
    pub const fn is_content_bearing(&self) -> bool {
        matches!(
            self,
            ProviderEvent::AssistantDelta { .. }
                | ProviderEvent::AssistantMessage { .. }
                | ProviderEvent::ReasoningSummary { .. }
        )
    }
}

/// Receives a turn's events.
pub trait ProviderEventSink: Send + Sync {
    /// Must not block. The runtime's implementation appends to a bounded channel that persists
    /// content-bearing events and fans out to the console's live stream.
    fn emit(&self, event: ProviderEvent);
}

string_enum! {
    /// Where a native-tool denial was seen.
    pub enum DenySource {
        /// A stderr notice.
        Stderr => "stderr",
        /// The vendor's permission denials.
        PermissionDenials => "permission_denials",
        /// The agy PreToolUse hook.
        Hook => "hook",
    }
}

string_enum! {
    /// The code of a [`ProviderEvent::Warning`].
    #[non_exhaustive]
    pub enum WarningCode {
        /// An unknown discriminator, once per type per turn.
        UnknownEvent => "unknown_event",
        /// The vendor is compacting its context.
        Compacting => "compacting",
        /// A refusal marker was read.
        Refusal => "refusal",
        /// A `user` line that is not the replay of the input, or a non-result block, was dropped.
        UnexpectedUserLine => "unexpected_user_line",
        /// A second init named another model.
        InitModelChanged => "init_model_changed",
        /// A cumulative usage counter could not be differenced (§9.2 rule 2).
        UsageCounterReset => "usage_counter_reset",
        /// The boot reaper found a reused pid.
        StalePidReused => "stale_pid_reused",
        /// The codex quota probe failed.
        QuotaProbeFailed => "quota_probe_failed",
        /// A codex `error` item.
        VendorItemError => "vendor_item_error",
    }
}

/// The checked fields of a Claude `system/init` (agy `init`: `tools` and `permission_mode`), as the
/// vendor printed them (§5.5). `None` is a field the init lacked or that did not parse, which the gate
/// treats as a wrong value; `Some(vec![])` is an empty list.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct InitSnapshot {
    /// `session_id`.
    pub session_id: Option<String>,
    /// `claude_code_version`.
    pub version: Option<String>,
    /// `model`.
    pub model: Option<String>,
    /// `cwd`.
    pub cwd: Option<String>,
    /// `permissionMode` (agy `permission_mode`).
    pub permission_mode: Option<String>,
    /// `apiKeySource`.
    pub api_key_source: Option<String>,
    /// `tools`.
    pub tools: Option<Vec<String>>,
    /// `mcp_servers`.
    pub mcp_servers: Option<Vec<McpServerEntry>>,
    /// `mcp_server_errors`, as printed (its shape was never seen in step P).
    pub mcp_server_errors: Option<serde_json::Value>,
    /// `skills`, by name.
    pub skills: Option<Vec<String>>,
    /// `plugins`, whole entries.
    pub plugins: Option<Vec<PluginEntry>>,
    /// `agents`, by name.
    pub agents: Option<Vec<String>>,
    /// `slash_commands`, by name.
    pub slash_commands: Option<Vec<String>>,
}

/// One entry of `mcp_servers`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct McpServerEntry {
    /// `name`.
    pub name: String,
    /// `status` (`connected`, …).
    pub status: String,
    /// `source`, when printed.
    pub source: Option<String>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn content_bearing_events() {
        let text = || "t".to_owned();
        assert!(ProviderEvent::AssistantDelta { text: text() }.is_content_bearing());
        assert!(ProviderEvent::AssistantMessage { text: text() }.is_content_bearing());
        assert!(ProviderEvent::ReasoningSummary { text: text() }.is_content_bearing());
        assert!(!ProviderEvent::GatePassed.is_content_bearing());
        assert!(!ProviderEvent::Init(InitSnapshot::default()).is_content_bearing());
        assert!(
            !ProviderEvent::Warning {
                code: WarningCode::Refusal,
                detail: text()
            }
            .is_content_bearing()
        );
    }

    #[test]
    fn codes_are_snake_case() {
        assert_eq!(DenySource::NAMES, ["stderr", "permission_denials", "hook"]);
        assert_eq!(
            WarningCode::UsageCounterReset.as_str(),
            "usage_counter_reset"
        );
        assert_eq!(
            "stale_pid_reused".parse::<WarningCode>().unwrap(),
            WarningCode::StalePidReused
        );
    }
}
