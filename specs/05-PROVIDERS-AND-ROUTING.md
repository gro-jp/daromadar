# 05 — Providers and Routing

`daromadar-providers` runs model turns. It drives three vendor CLIs (`claude`, `codex`, `agy`) through their
documented headless print modes, one subprocess per turn, from dedicated profile directories, and two raw-API
adapters (Anthropic Messages, OpenAI-compatible Chat Completions). It normalises streams, usage and rate-limit
signals into one shape, keeps the provider quota state, and routes each turn to a provider according to
`routing.toml`. Tool execution is not in this crate: CLI providers reach tools through the daromadar MCP server
(spec 16), API providers call the `ToolDispatcher` pipeline (brief §6.1, spec 12) in-process through the trait
declared in `daromadar-types::dispatch` (§3.4).

## 1. Scope, crate layout, dependencies

```
crates/daromadar-providers/
  src/lib.rs            #![forbid(unsafe_code)]; re-exports
  src/types.rs          TurnRequest, TurnReceipt, ProviderEvent, errors (§2)
  src/harness.rs        ProviderHarness + supporting traits (§3)
  src/cli/mod.rs        shared CLI machinery: profile, env, turn dir, framing, gate, interrupt ladder (§4)
  src/cli/claude.rs     §5
  src/cli/codex.rs      §6
  src/cli/agy.rs        §7
  src/cli/agy/hook.rs   pure PreToolUse decision `hook::decide` (§7.3), re-exported as daromadar_providers::agy::hook
  src/api/anthropic.rs  §8.2
  src/api/openai.rs     §8.3
  src/usage.rs          per-vendor conversion into daromadar_types::usage::Usage (§9)
  src/quota.rs          provider status model + state machine (§10)
  src/routing.rs        routing.toml schema + validation (§11)
  src/router.rs         router + failover (§12)
  src/tribunal.rs       review transport (§13)
  src/login.rs          login/enrollment helpers shared with daromadar-cli (§14)
  src/scripted.rs       feature `scripted-cli` only: the fake Claude-compatible CLI logic behind spec 11 §3.4's
                        `daromadar-scripted-cli` binary (test feature, kept off shipped builds by spec 00 R8). It
                        reaches daromadar's MCP server through its own `McpTransport` trait (one HTTP request in,
                        status, headers and body out), which the binary in `daromadar-cli` implements with
                        `reqwest`, because this crate has no HTTP client
  src/system.rs         TokioProcessSpawner, FsTurnDir, FsProfileLocks, OsProcessInspector (the only module allowed
                        to spawn, signal, read /proc or sysctl, lock files, or touch fs; §3.2)
  testdata/             golden/<cli>/<name>/ (§Tests) and probes/<cli>/<id>/ (§17); layout and meta.toml: spec 11 §9
```

Dependencies (normal): the only workspace crate is `daromadar-types`. External: `tokio` (`process`, `io-util`,
`time`, `sync`, `macros`, `rt`; `io-std` and `signal` only under feature `scripted-cli`, for the fake CLI's stdin,
stdout and signal handling), `async-trait`, `serde`, `serde_json`, `toml`, `thiserror`, `tracing`, `sha2`, `url`,
`uuid`, `bytes` and `futures` (the `ByteStream` body type, §3.3; no HTTP client), `rustix` (feature `process`, safe signal wrappers for process-group SIGINT/SIGTERM/SIGKILL; spec 00 lists
it as a **Probe** row). No HTTP client, no `daromadar-egress`, no `daromadar-tools`, no `daromadar-otel`, no
`tijori-core`, no `daromadar-runtime`, no database crate: HTTP goes through the injected `ModelHttpClient` (§3.3),
state through the injected `ProviderStateStore` (§3.3), log scrubbing through the injected `LogScrubber` (§3.2),
tools through `daromadar_types::dispatch::ToolDispatcher` (§3.4), usage into `daromadar_types::usage::Usage` (§9).
Durations in `routing.toml` are parsed with `daromadar_types::config` (spec 10 §9.2 value rule). `daromadar-runtime`
depends on this crate and
implements `ToolDispatcher`; `daromadar-store-pg` depends on this crate to implement `ProviderStateStore` (spec 00
edge store-pg → providers); `daromadar-daemon` wires the real implementations.

Not owned here: the run loop, context assembly, transcript storage, compaction policy and the tribunal aggregation
(spec 12); DDL of `daromadar.provider_profiles` / `daromadar.provider_status` / `daromadar.turns` (spec 13, from the
column semantics in §4.10 and §10.1); the MCP server, the tool catalog, the token format and token verification
(spec 16); minting the per-turn bearer token and storing its hash (the runtime calls `McpToken::generate` and
`TurnStore::begin_turn` writes `turns.mcp_token_hash`, revoked through `mcp_token_revoked_at_ms` when the attempt
ends; spec 12 §4.2, spec 13, spec 16 §4.1–§4.3); budgets and reservations (spec 07); audit event strings and
payloads, telemetry constants and ClickHouse tables (spec 08); CLI command syntax (spec 09).

Owned here (single owner of each key, referenced by specs 12 and 16, not restated there): the harness and router API,
the resume-versus-replay decision (§4.11), the interrupt ladder, the turn deadline, the idle timeout, the pause
grace, transient retry and backoff, provider quota state, the provider hold (§12.4), and the tribunal transport with
its `[tribunal]` reviewers/quorum/timeout keys. All of these keys live in `routing.toml` (§11).

## 2. Core types

All timestamps are `i64` ms since the Unix epoch (`EpochMs` from `daromadar-types`); durations are `u64` ms.

```rust
/// "claude" | "codex" | "agy" | "api:<name>"; name regex ^[a-z0-9][a-z0-9_-]{0,62}$ (brief §4; the same pattern
/// as spec 13's provider_id CHECKs).
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct ProviderId(String);

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum ProviderKind { ClaudeCli, CodexCli, AgyCli, AnthropicMessages, OpenAiChat }

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum AuthMode { Subscription, OauthToken /* claude only */, ApiKey, None /* loopback openai_chat only */ }

pub struct TurnRequest {
    pub workspace_id: WorkspaceId,
    pub run_id: RunId,
    pub turn_id: TurnId,
    pub turn_no: u32,
    pub attempt: u32,                     // 1-based for turn attempts (>1 = crash-recovery attempt, brief §6.2);
                                          // 0 for an auxiliary call, which has no `turns` row (§4.1, §13)
    pub trigger: TriggerOrigin,           // of the run
    pub role: String,                     // routing role that selected this provider
    pub model: Option<String>,            // from routing; None = vendor default (never None for codex, §6.5)
    pub effort: Option<Effort>,
    pub system_prompt: String,            // assembled by spec 12; stable within a vendor session
    pub input: TurnInput,
    pub session: SessionDirective,
    pub tools: ToolExposure,
    pub output_schema: Option<serde_json::Value>, // tribunal / structured turns
    pub prior_usage_snapshot: Option<UsageSnapshot>, // last cumulative snapshot of the resumed session
    pub limits: TurnLimits,
    pub control: tokio::sync::watch::Receiver<TurnSignal>, // from the dispatcher (§4.9)
    pub gate: AttemptGate,                // admission of this attempt's tool calls (§4.6a); one per attempt
    pub trace: TraceContext,
}

pub enum TurnInput {
    /// Fresh session: the full replayed context (transcript items rendered by spec 12).
    Replay { items: Vec<InputItem> },
    /// Vendor session resume: only what is new since that session's last turn.
    Continue { items: Vec<InputItem> },
}
pub enum InputItem {
    UserText(String),
    AssistantText(String),                       // API providers only; CLIs get replay as rendered text
    ToolCall { call_id: String, tool: String, arguments: serde_json::Value,   // API providers only
               raw_arguments: Option<String> /* openai_chat: the streamed argument string, rendered verbatim (§8.1a) */ },
    ToolResult { call_id: String, text: String, images: Vec<ImagePart>, is_error: bool }, // API providers only
}
pub enum SessionDirective { Fresh { session_uuid: uuid::Uuid }, Resume { vendor_session_id: String } }

// ToolDispatcher, DispatchRequest, TurnBinding, CallOrigin, CancelSignal, ToolResult, ImagePart, TurnEffect,
// ToolDescriptor, McpToken and AttemptGate come from daromadar_types::dispatch (§3.4).
// `expected_tools` = spec 16 §5.1 `ToolRegistry::expected_tools()` (descriptor names in catalog order);
// `catalog_digest` = spec 16 §5.1 `ToolRegistry::catalog_digest()` (SHA-256 of canon domain
// `daromadar.tool.catalog.v1`). The runtime copies both from the registry; this crate never computes them, it only
// checks `expected_tools` in the init gates that report a tool list (§5.5, §7.5; codex reports none, §6.5) and
// compares `catalog_digest` for resume (§4.11).
pub enum ToolExposure {
    /// CLI providers: the daromadar MCP endpoint for this turn attempt. The runtime mints the token before
    /// `begin_turn` (spec 12 §4.2 step 6; format and verification spec 16 §4.1–4.2); its hash is durable on the
    /// turns row, so it is valid from the begin_turn commit (attempt states starting, running, paused) until the
    /// attempt ends; `GatePassed` does not change its validity. Whether a tools/call runs is decided by
    /// `TurnRequest.gate` (§4.6a), not by the token.
    Mcp { url: url::Url, bearer: McpToken /* redacted Debug, zeroized */, server_name: &'static str /* "daromadar" */,
          expected_tools: Vec<String>, catalog_digest: [u8; 32],
          client_timeout_ms: u64 /* daromadar.toml mcp.client_timeout ("600s"), in ms; spec 16 §4.5 */ },
    /// API providers: tool descriptors for the in-process loop, and the dispatcher bound to this turn attempt.
    InProcess { tools: Vec<ToolDescriptor>, catalog_digest: [u8; 32],
                dispatcher: Arc<dyn ToolDispatcher>, binding: TurnBinding },
    /// Tribunal / tool-less review turns.
    None,
}

pub struct TurnLimits {
    pub deadline_ms: EpochMs,          // absolute wall clock: now + routing.toml defaults.turn_timeout
    pub idle_timeout_ms: u64,          // routing.toml defaults.idle_timeout, in ms (§4.8)
    pub startup_timeout_ms: u64,       // routing.toml defaults.startup_timeout, in ms (§4.8)
    pub max_model_requests: u32,       // API providers (§8.1)
    pub max_output_tokens: u32,        // API providers
}
pub struct TurnAttemptRef { pub run_id: RunId, pub turn_no: u32, pub attempt: u32 }

pub struct ProviderError { pub class: ProviderErrorClass, pub detail: String /* scrubbed, never prompt text */,
                           pub lockdown: Option<LockdownReport> /* Some iff class is LockdownViolation */ }
/// What the caller needs for the audit event (§4.6 step 3). One per execute_turn: the phase is the first violation's,
/// the codes are all that were seen. Codes hold names and types only, never arguments.
pub struct LockdownReport { pub phase: LockdownPhase, pub prompt_sent: bool, pub violations: Vec<String> }
pub enum LockdownPhase { InitGate, MidStream }

pub struct TurnReceipt {
    pub provider: ProviderId,
    pub kind: ProviderKind,
    pub vendor_version: Option<String>,
    pub model_reported: Option<String>,
    pub effort_applied: bool,                  // false when the vendor flag/key is not confirmed (§5.1, §6.3)
    pub vendor_session: Option<VendorSessionRef>,
    pub end: TurnEnd,
    pub prompt_sent: bool,                 // CLI: the prompt was written; API: a request was sent. false → the runtime
                                           // releases the budget reservation instead of reconciling it (§4.4)
    pub refusal_seen: bool,                // a refusal marker was read (§5.6), whatever `end` says
    pub lockdown: Option<LockdownReport>,  // Some iff `end` is ProviderError{LockdownViolation}
    pub init_gate: InitGateOutcome,        // spec 08 `turn.finished.gate` (§4.6a)
    pub final_text: Option<String>,
    pub structured_output: Option<serde_json::Value>, // always None for claude (§13)
    pub usage: Usage,                      // this turn only (§9)
    pub usage_snapshot: Option<UsageSnapshot>, // current cumulative raw counters whenever any usage field of the
                                               // provider is CumulativeSession (§9.2), for the next delta
    pub transcript_items: Vec<InputItem>,      // API providers: AssistantText / ToolCall / ToolResult of this turn in
                                               // order (§8.1), so a later Replay renders the same messages; CLIs: empty
    pub rate_limits: Vec<RateLimitObservation>,
    pub timings: TurnTimings,                  // spawned_at_ms, first_output_at_ms, ended_at_ms
    pub exit: Option<ExitInfo>,                // CLI: code / signal
    pub compactions: u32,
    pub native_denials: u32,
    pub model_requests: u32,                   // API: number of HTTP requests in the loop
}

pub enum TurnEnd {
    Completed,
    StoppedByTool { reason: ToolStop },      // API loop saw PendingApproval / AskedUser / Paused
    QuotaExhausted { resets_at_ms: Option<EpochMs>, window: QuotaWindow },
    ProviderError { class: ProviderErrorClass, detail: String /* scrubbed, never prompt text */ },
    Interrupted { kind: InterruptKind },
}
pub enum StopFact { LockdownViolation, Refusal }   // one event per fact (§2.1)
pub struct StopFacts { pub violation: bool, pub refusal: bool }   // two sticky flags (spec 12 §4.3)
pub enum ToolStop { PendingApproval, AskedUser, Paused }
/// NotApplicable: no inventory at init (codex, api:*). Failed: a `phase = init_gate` violation, also one after a pass
/// (second, differing init while the gate is open, §5.5 rule 3). NotReached: the attempt ended before the gate passed,
/// without such a violation: also a startup timeout, an init without a connected daromadar, a logged-out init (rule 2).
pub enum InitGateOutcome { NotApplicable, Passed, Failed, NotReached }

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum ProviderErrorClass {
    Transient, Overloaded, Timeout, ProcessFailed, ProtocolError, ToolTransportFailed,
    AuthRequired, KeyringLocked, VaultSealed, LockdownViolation, ConfigDrift, VersionUncertified,
    SessionUnavailable, ContextOverflow, InvalidRequest, Refusal, Busy, Unknown,
}

pub struct VendorSessionRef {
    pub provider: ProviderId,
    pub vendor_session_id: String,
    pub vendor_version: String,
    pub auth_mode: AuthMode,
    pub system_prompt_digest: [u8; 32],
    pub catalog_digest: [u8; 32],            // ToolExposure.catalog_digest of the session's last turn (spec 16 §5.1)
    pub rules_digest: [u8; 32],              // spec 12 B0 rules digest pinned on the run
    pub skill_digest: Option<[u8; 32]>,      // spec 12 pinned skill digest
    pub last_turn_id: TurnId,
    pub last_turn_no: u32,
    pub last_used_at_ms: EpochMs,
    pub ended_cleanly: bool,                 // terminal success event + exit 0, not interrupted, not recovered, no
                                             // refusal marker and no unexpected user line (§4.11 condition 2)
    pub usage_snapshot: Option<UsageSnapshot>, // the session's cumulative vendor counters after last_turn_no; None when
                                             // no field of this provider is CumulativeSession (§9.2)
}
```

The runtime maps `TurnReceipt.end` plus the call-ledger state (spec 12, spec 16) to the canonical
`TurnOutcome` (brief §4): a CLI turn that ended `Completed` while the ledger marked it `paused_for_approval` becomes
`PausedForApproval`; `QuotaExhausted` maps 1:1; `ProviderError{class}` maps 1:1; `Interrupted` maps 1:1.

`execute_turn` returns `Err(ProviderError)` only when nothing reached the vendor (spawn failure, turn-dir write
failure, gate failure before the prompt was sent, vault sealed). For Claude the prompt is always sent before the gate
(§5.5), so a Claude gate failure is never an `Err`. A turn whose attempt gate was closed before the prompt was written
(§4.4) is not an error either: it is `Ok(TurnReceipt)` with `end = Interrupted` and `prompt_sent = false`. Every other
failure returns `Ok(TurnReceipt)` with `end = ProviderError{..}` so usage and timings are still recorded. The router may
fail over freely on `Err`.

Runtime-facing names (spec 12 uses exactly these; there are no classes named `RateLimited`, `Auth`, `InitGate`,
`Protocol` or `Spawn`):

| situation | how it surfaces |
|---|---|
| quota or rate limit | `TurnEnd::QuotaExhausted{resets_at_ms, window}`, never a `ProviderErrorClass` |
| login missing or expired, also seen in init (§5.5 rule 2) | `ProviderErrorClass::AuthRequired` (`KeyringLocked` for a locked OS keyring) |
| init without a connected `daromadar` server and no other fault | `ProviderErrorClass::ToolTransportFailed` |
| init gate (affirmative evidence, second differing init, model output before init) or mid-stream lockdown failure | `ProviderErrorClass::LockdownViolation` (`ConfigDrift` for an agy soft-deny of a daromadar tool, `VersionUncertified` for a version mismatch) |
| malformed or unexpected stream | `ProviderErrorClass::ProtocolError` |
| spawn failure, crash, unexplained non-zero exit | `ProviderErrorClass::ProcessFailed` (never for a stop this daemon started, §4.7) |
| turn deadline, idle timeout, or no init within the startup limit | `ProviderErrorClass::Timeout` |
| vendor refusal, also when the vendor answers with a fallback model after it (§5.6) | `ProviderErrorClass::Refusal` |

### 2.1 Events

```rust
pub enum ProviderEvent {
    Spawned { pid: Option<u32>, argv_digest: [u8; 32] },
    VendorVersion { version: String },
    VendorSession { vendor_session_id: String, resumed: bool },
    Init(InitSnapshot),                         // claude system/init, agy init
    GatePassed,                                 // emitted after TurnRequest.gate was opened (§4.6a); informational
    StopFact(StopFact),                         // right after the signal; the runtime's sink notes it at once
    AssistantDelta { text: String },            // content-bearing
    AssistantMessage { text: String },          // content-bearing
    ReasoningSummary { text: String },          // content-bearing, only what the vendor exposes
    ToolCallObserved { vendor_call_id: Option<String>, server: Option<String>, tool: String },
    ToolResultObserved { vendor_call_id: Option<String>, is_error: bool },   // delivery proof, spec 12 §11.5
    NativeToolDenied { tool: String, source: DenySource /* Stderr | PermissionDenials | Hook */ },
    UsageProgress { usage: Usage },         // live display only, never accounting
    RateLimit(RateLimitObservation),
    Retry { attempt: u32, max_retries: Option<u32>, delay_ms: Option<u64>, category: String },
    Compaction { trigger: String /* "auto"|"manual" */, pre_tokens: Option<u64> },
    Warning { code: WarningCode, detail: String }, // detail scrubbed, no content
}

pub trait ProviderEventSink: Send + Sync {
    /// Must not block. The runtime implementation appends to a bounded channel that persists
    /// content-bearing events to daromadar.messages and fans out to SSE (spec 12, spec 09).
    fn emit(&self, event: ProviderEvent);
}
```

Observed tool calls are informational. The authoritative record of a tool call is the ledger row written by the
dispatch pipeline (brief §6.1). An observed call to anything other than the daromadar server is a lockdown
violation (§4.6).

## 3. Traits

### 3.1 ProviderHarness

`async_trait` (object safety: the router holds `Arc<dyn ProviderHarness>`).

```rust
#[async_trait::async_trait]
pub trait ProviderHarness: Send + Sync {
    fn id(&self) -> &ProviderId;
    fn capabilities(&self) -> ProviderCapabilities;
    /// Binary present, version, certification, profile dir sane. No model call, no quota use.
    async fn health(&self) -> HealthReport;
    /// Vendor-reported auth state, via the vendor's own status command (§14). No quota use.
    async fn login_status(&self) -> Result<LoginStatus, ProviderError>;
    /// Version check + lockdown self-test (§4.10). May spend a minimal amount of quota (canary).
    async fn self_test(&self, mode: SelfTestMode) -> Result<SelfTestReport, ProviderError>;
    /// Pure decision: may this turn resume the vendor session, or must it replay (§4.11)?
    fn resume_verdict(&self, prior: &VendorSessionRef, ctx: &ResumeContext) -> ResumeVerdict;
    /// Tools reach the turn through req.tools (ToolExposure): MCP endpoint for CLIs, Arc<dyn ToolDispatcher>
    /// for API providers.
    async fn execute_turn(
        &self,
        req: TurnRequest,
        sink: &dyn ProviderEventSink,
    ) -> Result<TurnReceipt, ProviderError>;
    /// Interrupt a turn attempt (§4.7). Closes the attempt's gate synchronously before the first signal (§4.6a). For
    /// an attempt that is still queued (slot or lock wait, §4.4) or starting, the kind is latched: it stops the attempt
    /// before the next of the steps of §4.4. Idempotent; Ok(false) only if execute_turn of this attempt is not active.
    /// After a dropped or panicked execute_turn it returns when the attempt's process group is reaped (§4.4).
    async fn interrupt(&self, turn: TurnAttemptRef, kind: InterruptKind) -> Result<bool, ProviderError>;
}

pub struct ResumeContext {
    pub attempt: u32,
    pub now_ms: EpochMs,
    pub auth_mode: AuthMode,                 // current profile auth mode
    pub certified_version: Option<String>,
    pub system_prompt_digest: [u8; 32],
    pub catalog_digest: [u8; 32],            // spec 16 §5.1 ToolRegistry::catalog_digest() for this turn
    pub rules_digest: [u8; 32],
    pub skill_digest: Option<[u8; 32]>,
    pub previous_turn_id: Option<TurnId>,    // the run's previous turn (any provider)
    pub compacted_since_turn_no: Option<u32>, // spec 12: latest transcript compaction, by turn number
    pub session_in_use: bool,                // another live process holds this vendor session (spec 12)
    pub max_idle_ms: u64,                    // routing.toml sessions.resume_max_idle, in ms
    pub resume_enabled: bool,                // routing.toml sessions.resume && providers.<id>.resume (§4.11 cond. 0)
}
pub enum ResumeVerdict { Resume, Replay { reason: ReplayReason /* one variant per §4.11 condition */ } }

pub struct ProviderCapabilities {
    pub kind: ProviderKind,
    pub tool_path: ToolPath,                 // McpHttp | InProcess
    pub tool_less_turns: bool,               // all: true
    pub structured_output: bool,             // codex --output-schema, agy --json-schema, API (§13); claude: false,
                                             // always (prompt fallback of §13; --json-schema adds a tool, §5.1)
    pub vendor_resume: bool,                 // CLIs: true; API: false (stateless, always full history)
    pub reports_tool_inventory: bool,        // claude: true (system/init), agy: true (init.tools), codex and api:
                                             // false; true → the attempt's gate starts Waiting (§4.6a)
    pub usage: UsageCapabilities,            // which Usage fields can be Reported (§9.2)
    pub rate_limit_signal: RateLimitSignal,  // Structured | ErrorText | UsageCommand | HttpHeaders; codex: ErrorText,
                                             // or UsageCommand with quota_probe = "app_server" (§6.8)
    pub image_input: bool,
    pub max_concurrent_turns: u32,           // from routing.toml (§11)
}
pub enum InterruptKind { Graceful, Kill }
pub enum SelfTestMode { Static /* no model call */, Canary /* one minimal turn */ { accept_changes: bool /* §4.10 */ } }
```

### 3.2 Process and filesystem injection (determinism, CLAUDE.md 1.3)

```rust
#[async_trait::async_trait]
pub trait ProcessSpawner: Send + Sync {
    async fn spawn(&self, spec: SpawnSpec) -> Result<SpawnedChild, SpawnError>;
}
pub struct SpawnSpec {
    pub program: PathBuf,                    // absolute, resolved at boot (§4.10)
    pub args: Vec<OsString>,
    pub env: BTreeMap<OsString, OsString>,   // COMPLETE environment; the spawner calls env_clear() first
    pub cwd: PathBuf,
    pub new_process_group: bool,             // always true for provider turns
    pub inherit_stdio: bool,                 // true only for `providers login` (interactive)
}
pub struct SpawnedChild {
    pub pid: Option<u32>,
    pub stdin: Option<Box<dyn AsyncWrite + Send + Unpin>>,
    pub stdout: Option<Box<dyn AsyncRead + Send + Unpin>>,
    pub stderr: Option<Box<dyn AsyncRead + Send + Unpin>>,
    pub control: Box<dyn ChildControl>,
}
#[async_trait::async_trait]
pub trait ChildControl: Send {
    async fn signal_group(&mut self, sig: Signal /* Int | Term | Kill */) -> std::io::Result<()>;
    async fn wait(&mut self) -> std::io::Result<ExitInfo>; // ExitInfo { code: Option<i32>, signal: Option<i32> }
}

#[async_trait::async_trait]
pub trait TurnDir: Send + Sync {
    async fn create(&self, path: &Path) -> std::io::Result<()>;                   // mode 0700, must not exist
    async fn ensure_dir(&self, path: &Path) -> std::io::Result<()>;               // mode 0700, may exist (profile roots)
    async fn write_private(&self, path: &Path, bytes: &[u8]) -> std::io::Result<()>; // mode 0600
    async fn remove_all(&self, path: &Path) -> std::io::Result<()>;
    /// Boot reaper only (§4.4): every `child.pid` below `run_root` (= `<data>/run/`) with its bytes, each ≤ 4 KiB.
    async fn child_pid_files(&self, run_root: &Path) -> std::io::Result<Vec<(PathBuf, Vec<u8>)>>;
    /// Codex self-test only (§6.1, §6.5): names and entry types (file | dir | symlink) of the direct entries of the
    /// codex profile home (`CODEX_HOME`). Never opens, reads or follows an entry.
    async fn codex_home_entries(&self, codex_home: &Path) -> std::io::Result<Vec<(OsString, EntryType)>>;
}

/// §4.4 step 1: the per-provider profile lock `<data>/run/provider-<name>.lock`, shared with `providers login` (§14).
#[async_trait::async_trait]
pub trait ProfileLocks: Send + Sync {
    /// Creates the file 0600 if missing, opened O_CLOEXEC, then `std::fs::File::try_lock_shared` (Shared) or
    /// `try_lock` (Exclusive); never blocks. Ok(None) = WouldBlock. Dropping the guard releases the lock.
    async fn try_lock(&self, path: &Path, mode: LockMode) -> std::io::Result<Option<Box<dyn ProfileLockGuard>>>;
}
pub enum LockMode { Shared, Exclusive }
pub trait ProfileLockGuard: Send {}

/// Scrubs the raw vendor streams before they are written (§4.5). Implemented by the daemon over
/// `tijori_core::Scrubber::stream()` (spec 04 §12.1), whose global set already holds the turn's MCP token as an
/// ephemeral pattern (registered by the runtime, spec 16 §4.1) and every active vault value.
pub trait LogScrubber: Send + Sync {
    fn open(&self) -> Box<dyn ChunkScrubber>;     // one per stream (stdout, stderr)
}
pub trait ChunkScrubber: Send {
    fn push(&mut self, chunk: &[u8]) -> Vec<u8>;  // bytes safe to write now (holdback per spec 04 §12.3)
    fn finish(self: Box<Self>) -> Vec<u8>;        // flushes the holdback at EOF
}
```

`TurnDir` and `ProfileLocks` are the only filesystem traits of this crate. Neither reads file contents under
`<data>/providers/`: daromadar creates profile roots (`ensure_dir`) but never reads or copies a vendor profile file
(spec 14 decision 5b). The reads are `child_pid_files`, restricted to `child.pid` files under `<data>/run/`, and
`codex_home_entries`, which returns entry names and types of the codex home only, for the §6.1 drift check; it never
returns contents, so no credential byte reaches this crate. Profile lock files live under `<data>/run/`, not in a
profile.

```rust
/// Identifies a live process so a recorded pid is never signalled after pid reuse (§4.4 boot reaper).
#[async_trait::async_trait]
pub trait ProcessInspector: Send + Sync {
    /// Identifier of the current OS boot. Linux: /proc/sys/kernel/random/boot_id, trimmed (a lowercase UUID;
    /// P-SYS-01). macOS: kern.boottime, the `{ sec = N, usec = N }` part only (a date in local time follows it;
    /// P-SYS-01).
    async fn boot_id(&self) -> std::io::Result<String>;
    /// None if no process with this pid exists.
    async fn identity(&self, pid: u32) -> std::io::Result<Option<ProcessIdentity>>;
    async fn signal_group(&self, pgid: u32, sig: Signal) -> std::io::Result<()>;
    /// §4.3: size and mtime (change detection) and SHA-256 of a resolved vendor binary.
    async fn binary_identity(&self, path: &Path) -> std::io::Result<BinaryIdentity>; // { size, mtime_ms, sha256 }
}
pub struct ProcessIdentity {
    pub start_time: String,   // Linux: field 22 (starttime, clock ticks since boot) of /proc/<pid>/stat,
                              // a decimal number, fields counted after the last `)` (P-SYS-01)
                              // macOS: `ps -o lstart= -p <pid>` output, trimmed (a date such as
                              // `Thu Jan  1 00:00:00 2026`, in the zone of the environment; P-SYS-01)
    pub exe: Option<PathBuf>, // Linux: readlink /proc/<pid>/exe; macOS: `ps -o comm= -p <pid>`; for a
                              // script, its interpreter on both (P-SYS-01)
}
```

`system::TokioProcessSpawner` (the only `tokio::process::Command::new` call, `#[allow(clippy::disallowed_methods)]`),
`system::FsTurnDir`, `system::FsProfileLocks` and `system::OsProcessInspector` are the real implementations. On macOS
`OsProcessInspector` reads `kern.boottime` with `/usr/sbin/sysctl -n kern.boottime` and the process identity with
`/bin/ps`, both spawned from the system module (no `unsafe`, no `libc` calls) with `TZ=UTC` and `LC_ALL=C` in their
environment, so that a change of the owner's time zone or locale between two readings does not change the text that the
boot reaper compares (§4.4). On Linux `OsProcessInspector` reads the three `/proc` entries and spawns nothing. P-SYS-01
is `changed` (decision 81). Its macOS half was seen once (2026-11-30, the owner's zone, `LANG=en_US.UTF-8`, no `TZ`):
`sysctl` printed `{ sec = <n>, usec = <n> } <local date>`, `ps -o lstart=` a local date with trailing spaces, and
`ps -o comm=` of a script wrapper the interpreter `/bin/sh`, which §4.4 step 6 records as `exe`. Its Linux half passed
once in the nightly slow job on `ubuntu-24.04` (2026-12-03), whose test checks the shape of each output and stores no
raw text: field 22 of `/proc/<pid>/stat`, counted after the last `)` (field 2 is the command name in parentheses), is
a decimal number; `/proc/sys/kernel/random/boot_id` holds one lowercase UUID; `readlink /proc/<pid>/exe` of the script
wrapper is its interpreter, fully resolved, which §4.4 step 6 records as `exe` as on macOS. The same run read `ps`, which
`OsProcessInspector` does not use on Linux: with `TZ=UTC` and `LC_ALL=C`, `ps -o lstart=` printed `Www Mmm dd hh:mm:ss
yyyy` (the day padded with a space) in UTC, and `ps -o comm=` the wrapper's file name, not its interpreter. Not
measured: on macOS, the effect of `TZ=UTC` and `LC_ALL=C`, and whether `sec` and `usec` stay the same for one boot. A
reading that differs from the recorded one never sends a signal (§4.4 boot reaper, steps 2 and 3): at worst an orphan is
left to end by itself, and its token is revoked at startup (spec 16 §4.3), so its tool calls fail. Tests use
`ScriptedSpawner` (replays a fixture's stdout/stderr with per-chunk
delays on the simulated clock, records stdin, simulates exit codes and signals), `MemTurnDir`, `MemProfileLocks`
(in-memory shared/exclusive table; a test can hold a lock "from another process"), `FakeProcessInspector` and
`PatternLogScrubber` (replaces a configured list of byte strings, split-safe). Timers (the interrupt ladder, §4.8's
timeouts, pause grace) are `tokio::time` timers, so fast tests run on tokio's paused clock
(`#[tokio::test(start_paused = true)]`, tokio's `test-util` feature on the dev edge) and advance it; the injected
`Clock` is a `SimulatedClock` that the test advances by the same amount, so a timeout and the epoch time it records
agree. No test sleeps for real (spec 11 §5.1).

Secret environment values. This crate does not depend on `tijori-core` (spec 00 row 27), so it reaches spec 04's
`EnvVarSink` through a port:

```rust
/// Implemented by daromadar-daemon over the vault (spec 04 §11.1). Inside the sink's closure it adds `var` = the
/// secret of `handle` to `spec`'s environment and calls `spawner.spawn(spec)`, so the value exists only there.
#[async_trait::async_trait]
pub trait EnvSecretSource: Send + Sync {
    async fn spawn_with_secret(&self, handle: &str /* vault:// handle, brief §4 regex */, var: &'static str,
                               spec: SpawnSpec, spawner: &dyn ProcessSpawner) -> Result<SpawnedChild, EnvSecretError>;
}
pub enum EnvSecretError { VaultSealed, AuditUnavailable, Denied(String /* reason code only */), Spawn(SpawnError) }
```

The errors map as §5.2 says (`vault_use_denied:audit_unavailable`, `VaultSealed`; nothing is spawned). Until M4 no
implementation is wired: `auth = "oauth_token"` is refused at config load (§11), and no other M2 path needs a secret.
agy's `auth = "api_key"` uses the same port from M6.

### 3.3 HTTP and state injection

```rust
#[async_trait::async_trait]
pub trait ModelHttpClient: Send + Sync {
    async fn send(&self, req: ModelHttpRequest) -> Result<ModelHttpResponse, ModelHttpError>;
}
pub struct ModelHttpRequest {
    pub provider: ProviderId,
    pub workspace_id: WorkspaceId,            // vault scope of the key (spec 06 SecretHeaderProvider::apply)
    pub run: Option<RunAttemptRef>,           // Some for every turn request, filled from TurnRequest.{run_id, turn_id,
                                              // attempt}; None only for non-turn calls. Some → the egress connect
                                              // check also runs ConnectAuthorizer
    pub url: url::Url,                        // POST; origin must equal the provider's configured base_url origin
    pub headers: Vec<(String, String)>,       // non-secret only
    pub auth: Option<AuthInjection>,
    pub body: Vec<u8>,
    pub timeout_ms: u64,
    pub max_response_bytes: u64,              // daromadar.toml [providers] max_response_size (default "32MiB"); over it
                                              // → ProviderError{ProtocolError} detail "response too large", never a
                                              // silent truncation
}
// daromadar_types (declared there; this crate uses it)
pub struct RunAttemptRef { pub run_id: RunId, pub turn_id: TurnId, pub attempt: u32 }

/// Mapped by the daemon onto spec 06's `VaultHeaderSpec { handle, header, scheme }`: `Bearer` →
/// (`authorization`, `HeaderScheme::Bearer`); `Header{name}` → (`name`, `HeaderScheme::Raw`). The egress client
/// resolves the handle through tijori's header sink inside the closure, so plaintext never enters this crate.
pub struct AuthInjection { pub handle: VaultHandle, pub scheme: AuthScheme }
pub enum AuthScheme {
    Bearer,                               // `authorization: Bearer …`; tijori kind BearerToken (openai_chat)
    Header { name: &'static str },        // e.g. "x-api-key"; tijori kind ApiKeyHeader { header } (anthropic_messages)
}
pub type ByteStream = std::pin::Pin<Box<dyn futures::Stream<Item = Result<bytes::Bytes, ModelHttpError>> + Send>>;
pub struct ModelHttpResponse { pub status: u16, pub headers: Vec<(String, String)>, pub body: ByteStream }
pub enum ModelHttpError {
    VaultSealed, PinMismatch, Connect(String), Timeout, Policy(String), ApprovalRequired(String),
    /// Connection lost mid-stream. → ProviderError{Overloaded} retry path (§8.1) only when no tool call was already
    /// parsed from that response; otherwise ProviderError{ProtocolError}.
    StreamAborted { sent: bool },
}

#[async_trait::async_trait]
pub trait ProviderStateStore: Send + Sync {
    async fn load_status(&self) -> Result<Vec<ProviderStatusRow>, StoreError>;
    async fn apply(&self, provider: &ProviderId, event: StatusEvent, now_ms: EpochMs) -> Result<(), StoreError>;
    async fn load_profile(&self, provider: &ProviderId) -> Result<Option<ProviderProfileRow>, StoreError>;
    async fn save_profile(&self, row: &ProviderProfileRow) -> Result<(), StoreError>;
    /// A certification (§4.10): `save_profile(row)`, `apply(&row.provider_id, event, now_ms)` and `fact` in ONE
    /// transaction; any failure writes none of them.
    async fn certify(&self, row: &ProviderProfileRow, event: StatusEvent, now_ms: EpochMs,
                     fact: ProviderAuditFact) -> Result<(), StoreError>;
}
```

`certify` is the only write of a certification. In one transaction it saves `row` as `save_profile` does, with the
events `save_profile` records; applies `event` to the provider's rows as `apply` does, with `provider.status_changed`
when the state changes (§10.3); and records `fact`, the `ProviderAuditFact::VersionCertified` of this certification
(§16), whose `owner_accepted`, `actor_id` and `via` no column holds. `row` carries the new `certified_version`,
`certified_binary_sha256`, `certified_at_ms` and `init_baseline`, the self-test columns and a cleared
`last_failed_canary_report`; `event` is §10.3's "self-test pass" of the canary (`SelfTestPassed { canary: true }`). A
`fact` that is not a `VersionCertified` for `row`'s provider and certified pair is refused. A failure of any part (a
row that breaks a spec 13 CHECK, a refused fact, the audit append) writes nothing: no profile row, no status change
and no event. `save_profile` keeps its other uses (§14.4, §14.5).

This is the only trait over `daromadar.provider_profiles` and `daromadar.provider_status`; spec 13's `ControlStore`
does not define a second one. Both tables are per installation, not per workspace: there is one dedicated vendor
profile per vendor under `<data>/providers/<name>/` (brief §3, §7), so neither table has a `workspace_id` column and
both are keyed by `provider_id` (status additionally by `quota_window`, §10.1). Audit events about them are `sys`-scoped
(spec 08). `MemProviderStateStore` ships in this crate; `daromadar-store-pg` implements the trait over the two
tables (spec 13; spec 00 allows the store-pg → providers edge). `daromadar-daemon` adapts
`daromadar-egress`'s `HttpClient::execute_streaming` (spec 06) to `ModelHttpClient` with `EgressPurpose::Provider {
provider, origins, run }` (spec 06 §7.1): `origins` is exactly the configured `base_url` origin of that `api:*`
provider; `run = Some((workspace_id, RunHolder { run_id, turn_id, attempt }))` built from `ModelHttpRequest.run`
(then `ConnectAuthorizer` with `source = Provider` also runs), `None` when `run` is `None`; redirects are never
followed (a 3xx is returned, §8.1; spec 06 §7.4). A loopback Ollama origin additionally needs the operator allowlist
entry `[[egress.allow_cidrs]]` (spec 06 §6.5, spec 07 §7.1). This is the only path by which this crate reaches the
network. Each `send` is one `execute_streaming` call and therefore one fresh, individually authorised connection
(spec 06 §7.1); the `ByteStream` body keeps that connection alive until it ends or is dropped, and it is never
reused for another turn, run or provider.

### 3.4 ToolDispatcher (`daromadar-types::dispatch`)

The pipeline is implemented in `daromadar-runtime` (brief §6.1, spec 12 §6). `daromadar-runtime` depends on this
crate, and `daromadar-providers` and `daromadar-mcp` must not depend on `daromadar-tools` (spec 00 rule R12), so the
trait and its data types are declared in `daromadar-types::dispatch` (re-exported as `daromadar_tools::dispatch`),
the one crate below providers, mcp, tools and runtime. Spec 00 owns the placement and spec 16 §6.1/§7.1 owns the field semantics; this spec uses them as follows
(`async_trait`, object-safe):

```rust
// daromadar_types::dispatch (declared there, spec 00 §15.2 / spec 16 §6.1, §7.1; the parts this crate uses)
#[async_trait::async_trait]
pub trait ToolDispatcher: Send + Sync + 'static {
    /// Brief §6.1 steps 2–9 for an already-authenticated caller. Every failure is a ToolResult.
    async fn dispatch(&self, req: DispatchRequest) -> ToolResult;
}
pub struct DispatchRequest {
    pub binding: TurnBinding,          // API providers: the binding passed in ToolExposure::InProcess
    pub tool: String,                  // catalog name; unknown names are answered by the dispatcher
    pub arguments: serde_json::Map<String, serde_json::Value>,
    pub vendor_call_id: Option<String>, // API providers always send one, scoped to the model request (§8.1; sheet B14)
    pub origin: CallOrigin,            // this crate always sends CallOrigin::Api
    pub progress: Option<Arc<dyn ProgressHook>>, // this crate sends None
    pub cancel: CancelSignal,
}
pub struct ToolResult {
    pub status: ResultStatus,          // Ok | PendingApproval | Paused | Denied | Indeterminate | TimedOut |
                                       // QuestionSent | VaultSealed | InvalidArguments | Error
    pub is_error: bool,
    pub structured: serde_json::Map<String, serde_json::Value>, // has the key "status" (spec 16 §6.1)
    pub text: String,                                           // always describes images too (text mirror)
    pub images: Vec<ImagePart>,
    pub turn_effect: Option<TurnEffect>,
}
pub enum TurnEffect { PausedForApproval { approval_id: ApprovalId }, AskedUser { question_id: NotificationId } }
pub struct ToolDescriptor { pub name: String, pub title: String, pub description: String,
                            pub input_schema: serde_json::Value, pub annotations: ToolAnnotations,
                            pub latency: ToolLatency }
/// One per turn attempt, cloneable: Waiting -> Open -> Closed; Closed is final (spec 00 §15.2, spec 16 §7.1).
pub struct AttemptGate { /* waiting(), already_open(), open(), close(), state(), async wait_open(..) */ }
```

CLI providers never call the dispatcher: their calls arrive at the daromadar MCP server (spec 16), which calls the
same trait with `CallOrigin::Mcp`. There is no `ToolBridge` port; the earlier draft's `DispatchCall` /
`DispatchResult` / `Disposition` are replaced by these types.

## 4. Shared CLI machinery

### 4.1 Profiles and directories

| provider | profile root | vendor env pointing at it |
|---|---|---|
| `claude` | `<data>/providers/claude/` | `CLAUDE_CONFIG_DIR=<data>/providers/claude/config` |
| `codex` | `<data>/providers/codex/` | `CODEX_HOME=<data>/providers/codex/home` (must exist before use [research: codex Q3c]) |
| `agy` | `<data>/providers/agy/` | `HOME=<data>/providers/agy/home` — **Probe:** P-AG-01 |

Profile directories are created 0700 (`TurnDir::ensure_dir`, §3.2) by `daromadar
providers login` (until `m6-router`: by `daromadar init`, §14.5) or at boot.
daromadar never reads, copies or writes vendor credential files inside them; it only creates the directory and
passes the env var. A dedicated
`CLAUDE_CONFIG_DIR` also gets its own credentials file and its own macOS Keychain entry, so the profile needs its own
login through the official binary [research: claude, skeptic gap 1]. Copying `~/.codex/auth.json` is not used: one
`auth.json` must have one consumer [research: codex Q3c, Q8b].

Per-call scratch directory: `<data>/run/<run_id>/<turn_no>-<attempt>-<turn_id>/` created 0700, empty, not a git
repository, nothing else in it except the generated files listed per provider. `turn_id` is the attempt's
`turns.turn_id`, or for an auxiliary call (tribunal reviewer, compaction; spec 12 D-10) the call's own fresh id with
`attempt = 0`. The id makes every path unique, so `TurnDir::create` (must not exist) never collides between parallel
reviewers or a re-run step. `TMPDIR=<turn-dir>/tmp`. After the attempt ends
the directory is removed except `stream.jsonl` and `stderr.log` (both 0600, scrubbed, §4.5), which are kept for
diagnosis and fixture capture until the turn dir itself is removed `retention.run_scratch` after the run ends
(daromadar.toml, spec 10 §9.2, default `"7d"`). This crate deletes nothing: both removals are done by spec 12
§10.3's `ScratchSweeper` port, implemented by `daromadar-daemon` over this layout, with `keep_logs_until_ms`
derived from `retention.run_scratch`. This crate has no retention key (no `providers.raw_stream_retention`).

### 4.2 Environment

The environment is built from an allowlist, never inherited (`CLAUDE_CODE_SAFE_MODE` and similar variables pass to
children [research: claude, skeptic gap 7]):

| variable | value |
|---|---|
| `PATH` | `/usr/bin:/bin:/usr/sbin:/sbin` plus the directory of the resolved vendor binary |
| `HOME` | the owner's home (claude, codex); profile home for agy (P-AG-01) |
| `USER`, `LOGNAME` | copied from the daemon's environment at boot |
| `LANG` | `C.UTF-8` on Linux, `en_US.UTF-8` on macOS |
| `TERM` | `dumb` |
| `TMPDIR` | `<turn-dir>/tmp` |
| `DBUS_SESSION_BUS_ADDRESS`, `XDG_RUNTIME_DIR` | Linux only, copied at boot (Secret Service keyring for agy [research: agy Q1c]) |
| provider-specific | see §5.2, §6.2, §7.2 |

Never present unless the provider is configured `auth = "api_key"` for that vendor: `ANTHROPIC_API_KEY`,
`ANTHROPIC_AUTH_TOKEN`, `OPENAI_API_KEY`, `GEMINI_API_KEY` (an API key silently outranks the subscription in
`claude -p` [research: claude Q7e]). `CLAUDE_CODE_OAUTH_TOKEN` only in Claude `oauth_token` mode (§14.1).

### 4.3 Version and binary resolution

At boot and whenever the binary's `(path, size, mtime)` changes (re-checked every `providers.version_check_interval`,
daromadar.toml, spec 10 §9.2, default `"15m"`), the harness resolves the absolute path (configured `binary` or first
match on the daemon's PATH), computes SHA-256 of the file (`ProcessInspector::binary_identity`, §3.2) and reads the
version. The resolved path is the file itself: every symlink is followed, and the spawn runs that file, never the
symlink. Claude's installer keeps one file per version (`~/.local/share/claude/versions/<version>`) and points
`~/.local/bin/claude` at the current one; step P saw that symlink move from 2.1.332 to 2.1.333 between two runs while
the old file stayed (P-CL-12, one change, cause unknown). Each check resolves the configured name again, and a
different resolved file is a version change (§4.10), whatever version it prints. A pinned file that has been removed
fails the spawn; the next check resolves again. The version commands:
`claude --version` (prints `2.1.332 (Claude Code)`), `codex --version` (prints `codex-cli 0.172.0`), `agy --version`
(prints `1.5.18`) [local help, 2026-11-29]. The version is also cross-checked per turn: Claude
`system/init.claude_code_version` [research: claude Q7f]; agy records the version per run because it self-updates
in the background unless `AGY_CLI_DISABLE_AUTO_UPDATE=true` [research: agy Q7e]. A mismatch with the certified
version moves the provider to `uncertified` (§10) and triggers §4.10.

### 4.4 Spawn sequence (all CLI providers)

1. `router` picked the provider; acquire the provider's concurrency slot (default 1; FIFO; wait ≤
   `defaults.slot_wait`, default `"10m"`, else `Busy`). Every `codex` process takes the codex slot, not only turns
   (`features list`, `login status`, the §6.8 quota probe), so at most one `codex` process uses the profile's
   `auth.json` at a time (spec 14 decision 8). Then take the provider's profile lock
   `<data>/run/provider-<name>.lock` (created 0600; `std::fs::File` locks through `ProfileLocks`, §3.2; opened
   O_CLOEXEC so the vendor child never inherits it): shared (`try_lock_shared`) for a claude or agy turn, self-test
   command or status probe (including agy `/usage`), and exclusive (`try_lock`) for every codex process. The step P
   runner `cargo xtask probes run` (spec 11 §3.2, decision 53) is not a daemon turn and takes the claude lock
   exclusively, because it plants canaries in the profile. Poll every
   250 ms within the same `defaults.slot_wait` budget, else `Busy`. Both waits also select on `gate.wait_closed()`
   (closed-gate rule below). A lock held by another process (a `providers
   login`) is not a routing skip; the turn waits like a slot wait. The lock serializes against processes outside
   this daemon (a `providers login` in the owner's terminal, a second daemon instance, a restart); the in-memory
   slot only orders this daemon's own callers.
2. Check certification (§4.10) and login state from `provider_status` (cached; no spawn).
3. Create the turn dir; write generated files (per provider) with `TurnDir::write_private`.
4. Open one `ChunkScrubber` each for stdout and stderr from the injected `LogScrubber` (§3.2). The runtime has
   already registered the per-turn MCP token as an ephemeral scrub pattern (spec 16 §4.1), so it is redacted from
   both logs.
5. Build argv + env; emit `Spawned` with `argv_digest` (digests below).
6. Check `gate.state()` (closed-gate rule below), then spawn with `new_process_group = true`; read
   `ProcessInspector::identity(pid)` and `boot_id()` immediately; write `<turn-dir>/child.pid` (0600, TOML): `pid`,
   `pgid`, `spawned_at_ms`, `boot_id`, `start_time`, `exe` (as read for the child, so a vendor binary that is a script
   records its interpreter), `binary` (the resolved vendor path of §4.3).
7. Run the provider's protocol (§5–§7): write input, gate, read stream until the terminal event. The order of input
   and gate is the provider's (Claude reports its tools only after the input, §5.5). `gate.state()` is checked once more
   right before the prompt is written (closed-gate rule below).
8. Close stdin; wait for exit ≤ 10 s, but before the init gate passed no longer than the startup limit (§4.8); else the
   interrupt ladder (§4.7) with `Kill` (which closes the attempt's gate first, §4.6a). The receipt's `end` stays what
   the terminal event said.
9. Build the receipt; release the profile lock and then the slot, both only after the child has been reaped (step 8
   wait or §4.7 `Kill` returned); remove generated files (token-bearing files first).

The child, the slot and the lock are owned by a task of `src/cli/mod.rs`, not by the `execute_turn` future. When that
future is dropped or panics, the task closes the gate, runs the `Kill` ladder and does step 9.

Closed-gate rule. The runtime may close the attempt's gate (run cancel, lease loss, shutdown; §4.6a), and
`interrupt(..)` may latch a kind, while the turn is queued or starting. When steps 1 to 7 find the gate `Closed`, or a
latched kind, before the prompt was written, nothing more is started: no spawn, and no prompt. A process that was
already spawned is stopped with the `Kill` ladder, and `child.pid` and the generated files are removed as in step 9. The
slot and the lock are released, and `execute_turn` returns `Ok(TurnReceipt)` with `end = Interrupted`, `prompt_sent =
false` and `init_gate = NotReached` (`NotApplicable` without an inventory). The `kind` is `Kill` when a signal was sent,
else the latched kind of `interrupt(..)`, else `Graceful`. No provider status event follows. API providers do the same
before their first request (§8.1).

Boot reaper: at daemon start, for every `child.pid` left under `<data>/run/` (`TurnDir::child_pid_files`):

1. Parse it; a file that does not parse, or lacks `boot_id`/`start_time`, is deleted without signalling.
2. If `boot_id` differs from the current `boot_id()` (host rebooted), delete the file without signalling.
3. `identity(pid)`: `None` → delete without signalling. Otherwise require `start_time` equal to the recorded value
   and `exe` equal to the recorded `exe` (when both are known); any mismatch means the pid was reused → delete
   without signalling and log `Warning{StalePidReused}`.
4. Only on a full match: SIGTERM to the recorded `pgid`, re-check the identity after 5 s, SIGKILL the group if the
   same process is still alive. Then delete the file.

All reads happen in the system module (`FsTurnDir`, `OsProcessInspector`). The reaper completes before the router
serves its first `route()` and before any profile lock is taken, so an orphan left by a crashed daemon (whose lock
the kernel released when the daemon died) is signalled before a new vendor process can start. This reaper is the
only code that signals an orphan; spec 12 §10.1 step 4 relies on it and never signals a stored pid itself. An orphan
has no live gate (§4.6a); the token revocation described next takes its place. The token hash survives a
restart, but the startup reconciler abandons every attempt left open (revoking its token) before the MCP listener
starts (spec 16 §4.3, spec 12 §10.3), so a surviving child's tool calls fail with 401 even when the reaper could not
signal it.

Digests. Each is `canon::digest` (spec 00 §10) with its own domain, which spec 00 §10.4 lists:
- `argv_digest = digest("daromadar.provider.argv.v1", 1 List<Str> argv)`: the argv exactly as passed to
  `ProcessSpawner::spawn`, program path first. The environment is not included, because it may hold a secret.
- `baseline_digest = digest("daromadar.provider.baseline.v1", 1 Str provider_id, 2 Json init_baseline)`: the
  `init_baseline` that a certification stores (§4.10), carried in `provider.version_certified` (spec 08 §4.6).
- `config_digest = digest("daromadar.provider.config.v1", 1 Str provider_id, 2 Json config_snapshot)` (§4.10's
  profile column).
- `system_prompt_digest = digest("daromadar.provider.system-prompt.v1", 1 Str text)`: the exact system prompt text the
  harness delivers (claude's `--system-prompt-file` content, codex's and agy's instructions text, an API provider's
  system message).
- `terms_digest = digest("daromadar.provider.terms.v1", 1 Str provider_id, 2 U32 quote_set_version, 3 List<Str>
  quotes)` over the shipped `TERMS_QUOTE_SETS` entry (§14.4, §15), quotes in their listed order.

### 4.5 Stream framing

- stdout is read as bytes, split on `\n`; a line is decoded only when complete, so multi-byte UTF-8 split across
  reads is reassembled. Max line length 16 MiB; longer → `ProtocolError`.
- Each line is parsed as JSON and dispatched on the discriminator (`type`/`subtype` for claude and codex, `event` for
  agy). Unknown discriminators and unknown fields are ignored and counted (`Warning{UnknownEvent}` once per type per
  turn) [research: claude Q2a, codex Q7]. Exceptions, which fail closed as §4.6 violations instead: a codex
  `item.started` / `item.updated` / `item.completed` whose item type is outside the §6.5 allowlist (including a
  missing or unparseable item type), and an agy `step_update` whose `step_type` is outside the §7.5 allowlist, that
  carries `subagent_info`, or that lacks the nested `step_update` object (§7.5 parse path).
  Non-JSON lines are counted; more than 100 → `ProtocolError`.
- The raw stream is appended to `<turn-dir>/stream.jsonl` after passing the stdout `ChunkScrubber` (§4.4 step 4;
  per-turn token plus active vault patterns, spec 04 §12).
- stderr is read line by line, passed through the stderr `ChunkScrubber` into `stderr.log` and handed to the
  provider's stderr classifier (agy
  soft-deny notices §7.6, keyring and auth messages). stderr text never enters the transcript or span attributes.

### 4.6 Lockdown gate (generic rule)

A turn's tool calls are executed only if the provider proves, before or at the start of the turn, that the only
callable tools are the daromadar MCP tools. Per provider the evidence differs (§5.5, §6.5, §7.5). Claude gives its
evidence only after it received the prompt, so there the gate protects what daromadar executes and accepts, not what
the vendor is sent (§5.5, spec 14 INV-06 and R-01; owner decision 2026-12-01). A violation needs affirmative
evidence (§5.5 rule 2, §7.5): an extra tool, server, plugin, skill or agent, a foreign `tool_use`, model output before
init, or a checked field with a wrong, absent or unparseable value. The faults of rows 2 to 4 of §5.5 rule 2 are missing
evidence and no violation. Violation handling is the
same for all; every path closes the attempt's gate (§4.6a) before it signals:

1. If the prompt has not been written yet (never the case for Claude): do not write it. Close the gate, SIGTERM the
   group; `execute_turn` returns `Err(ProviderError{LockdownViolation})` (nothing reached the vendor beyond process
   start).
2. If the prompt was already written (gate evidence arrives after input, or a violation is observed mid-stream):
   close the gate and send SIGTERM immediately (`Kill` ladder of §4.7, no graceful SIGINT), receipt `end =
   ProviderError{LockdownViolation}`, `prompt_sent = true` in the audit event. Usage is reconciled as for any attempt
   that reached the vendor: what the stream reported is counted, unknown usage charges the reservation (§9.2, spec 12
   §4.2 step 10).
3. `provider_status` → `uncertified` with `last_error_class = lockdown_violation` (audited separately as
   `provider.status_changed`), at once; one audit event `provider.lockdown_violation` (string and payload owned by spec
   08 §4.2: `turn_id`, `provider_id`, `provider_version`, `phase`, `prompt_sent:bool`, `violations[]`). This crate has no
   audit port: it returns a `LockdownReport` in the receipt or the error, and the caller writes the event (last sentences
   of this rule). The report has `phase = init_gate` when the init evidence failed (violation codes of §5.5 / §7.5:
   `unexpected_tool:<name>`, `mcp_server_missing` (only beside another code), `mcp_server_error` (likewise, unless it
   names a foreign server), `extra_skill`, `extra_plugin`, `api_key_source_mismatch`,
   `baseline_mismatch`; model output before init (§5.5 rule 1), a second differing init (rule 3), version, cwd,
   permission-mode, skills/plugins/agents/slash-command and agy `init.tools` mismatches with the baseline are
   `baseline_mismatch` unless a more specific code applies), or `phase = mid_stream` when a native or foreign tool,
   any tool in a tool-less Claude turn, or a non-allowlisted codex item or agy step type, was observed in the stream
   (`unexpected_tool:<name>` for a tool, `native_item:<type>` for a codex item or agy step type; names and types only,
   never arguments); owner notification. The event and the notification are written once, in the transaction that ends
   the attempt: `end_turn`, from the attempt's `LockdownReport`; or, when the daemon died or the attempt was abandoned
   after `turns.stop_violation` was committed, `abandon_turn`, with `phase = unknown` and the code `unknown`, because
   neither is stored. That transaction also applies the status change above, which the dead
   process may not have written (spec 12 §10.1 step 1). A call without a `turns` row (reviewer, summarizer, canary) has
   no such transaction: when it returned, its caller writes `provider.aux_lockdown_violation` from the report, and the
   notification; the status change is the same.
4. The router fails over (§12.3). The provider stays out of routing until a self-test passes (§4.10).

A `LockdownViolation` outranks every other end of the attempt (§4.7). Spec 12 §4.4 ranks it first too, above pending
approvals, and a `Refusal` directly after it, but `refusal_seen` fails the run in both cases (§5.6); spec 12 owns what
happens to approvals that the attempt opened before.

The guarantee daromadar makes is that every daromadar-dispatched effect is mediated; the CLI lockdown is verified
application-level defence for one certified binary version and configuration, not an OS sandbox
[consult: codex Q11] [consult: agy Q11].

### 4.6a Attempt gate

`AttemptGate` (§3.4; spec 00 §15.2 and spec 16 §7.1 own the type and its state rules) decides whether the dispatcher
admits tool calls of one turn attempt. The runtime makes it, passes it in `TurnRequest.gate` and keeps a clone in its
`AttemptRegistry` entry (spec 12 §6.1). It starts `Waiting` when `capabilities().reports_tool_inventory` is true
(claude, agy) and `Open` otherwise (codex, `api:*`). For calls this crate starts itself (tribunal reviewers §13,
canary §4.10) the caller in this crate makes the gate by the same rule; it has no registry entry. What the dispatcher
and the MCP server do in each state is spec 12 §6.2's and spec 16 §7.1's: `server/discover` and `tools/list` are
served while `Waiting`, a tools/call waits for `Open` for at most `mcp.init_gate_wait`, and nothing is admitted once
`Closed`.

This crate has two duties:

1. **Open.** Only the harness opens the gate. It calls `gate.open()` synchronously in the stdout reader, as soon as
   the init gate (§5.5, §7.5) passed and before it emits `GatePassed`. The event is informational: it goes through a
   queue and opens nothing. `open()` after `close()` does nothing, so an init that arrives after a stop began admits
   no call.
2. **Close before signal.** The harness calls `gate.close()` synchronously before the first signal of every stop:
   `Graceful` step 1 and again step 4, `Kill` step 1, a lockdown violation (§4.6), an init that fails without a
   violation (§5.5 rule 2), a refusal marker (§5.6), the deadline, idle and startup stops (§4.8), pause-grace expiry
   (§4.9), a stream `ProtocolError` (§4.5), owner cancel, lease loss and daemon shutdown (`interrupt(..)`), a dropped or
   panicked `execute_turn` (§4.4), the closed-gate rule of §4.4 and the reap after `result` (§4.4 step 8). This is the
   one list of stops; specs 12, 14 and 16 refer to it. An error result or an exit before init (§5.5 rule 5) closes the
   gate too, with no signal in front of it. All signals to a turn's process group go through one function of
   `src/cli/mod.rs` that closes the gate first, so no path can forget it. Nothing is awaited between close and signal,
   and in particular no database write stands in front of a signal. The runtime persists the token revocation right
   after it, with retry (spec 12 §4.3, §6.1), and also closes the gate itself at run cancel, lease loss and
   shutdown, before it calls `interrupt(..)`, and at token expiry (below). The harness waits for that call: until it
   comes, a process that ends under a gate that somebody else closed is `Interrupted`. Only when it finds the gate
   closed, no kind latched and `deadline_ms` passed does it start its deadline stop (§4.8); the startup limit still ends
   the process (§4.8). An API harness closes the
   gate before it drops the response stream of a cancelled or timed-out turn (§8.1).

During the pause grace the gate stays open: the model may still end its turn normally, and a call it makes is answered
PAUSED by the dispatcher. A call held for `Open` is not an in-flight dispatch: it does not count in
`TurnSignal.inflight_calls` and does not suspend the idle timer (§4.8).

A closed gate is our own doing, so its effects are no evidence against the vendor. Once the gate is `Closed`, by
anyone, the MCP client gets 401. The reverse holds too: the MCP server refuses no request of a live attempt for an
expired token, and stops answering at shutdown, only after the attempt's gate was closed (spec 12 §6.1, spec 09 §10).
The token expires after `deadline_ms` (§4.8), so an expiry is the deadline stop that a sleeping machine delayed. A
`system/init` (or agy `init`) read from then on is no violation for a missing or
unconnected `daromadar` server, a missing expected tool or `mcp_server_errors` that name only it, and a missing init is
none either. Every
other check of the gate table still counts: extra tools, servers, plugins, skills or agents, a wrong `apiKeySource`
(`none` excepted) or version, and a foreign `tool_use` at any time. A second init is checked by the same rule then, and
is not compared with the first (§5.5 rule 3).

Why the gate closes before SIGINT and SIGTERM: in step P (2026-11-30; F1 to F7 are listed in spec 11 decision 55) F3
showed that Claude 2.1.332 answered a SIGTERM during a running tools/call by sending the same call again, at most
78 ms after the signal (after a new `server/discover` at most 47 ms after it; both measured from just before the
runner sent the signal), with the same `claudecode/toolUseId` and a new JSON-RPC id (one run, a read-only idempotent
call). A destructive call was not repeated in one run each after SIGTERM and after a dropped connection (2026-12-01,
PR-16-11); that is no proof, and the gate is closed first for every call. With a closed gate that repeat
is refused. A handler that had already started is governed by spec 16 §8.2, not by the gate.

### 4.7 Interrupt ladder

| step | `Graceful` | `Kill` |
|---|---|---|
| 0 | close the attempt's gate (§4.6a) | close the attempt's gate (§4.6a) |
| 1 | SIGINT to the process group | SIGTERM to the process group |
| 2 | wait ≤ `interrupt_grace` (default `"10s"`) for the terminal event or exit | wait ≤ `kill_grace` (default `"5s"`) for exit |
| 3 | close stdin, wait ≤ `kill_grace` | SIGKILL |
| 4 | close the gate (already closed; repeated), SIGTERM, wait ≤ `kill_grace` | — |
| 5 | SIGKILL | — |

Both keys are in `routing.toml [defaults]` (§11). This ladder is the only one: spec 12 calls
`interrupt(turn, Graceful | Kill)` and has no ladder or grace keys of its own.

Before init only `Kill`. From the prompt until the init gate passed (a provider with `reports_tool_inventory`), every
stop uses the `Kill` ladder: owner cancel, `interrupt(.., Graceful)` and a refusal marker too. So the prompt runs
without a passed gate for at most `startup_timeout + kill_grace` (default 25 s + 5 s = 30 s) while the daemon runs
(§4.8, spec 14 R-01).

Claude: "If you stop a `claude -p` run with SIGTERM ... Claude Code exits with code 143. Claude Code leaves the turn
that was in progress unfinished and records no result for it. To end the turn instead, send SIGINT" [research:
claude Q3b]. Measured in step P, 2026-11-30, one run each, during a running tools/call: SIGINT gave a `result` with
`error_during_execution` and `terminal_reason: aborted_tools`, exit 0, and no repeated call (F4); SIGTERM gave no
result, exit 143 about 0.6 s later, and one repeat of the running call (F3, §4.6a). On 2026-12-01 (Sonnet 5.5) a
SIGTERM during a destructive call gave the same exit 143 and no result, no repeat, and an error `tool_result` that the
client wrote itself (one run; no proof that a repeat never comes). Neither signal made the client send
`notifications/cancelled` (F5, SIGTERM twice); nothing in daromadar relies on that notification after a stop. The
`tool_result` lines the client writes after a stop are not true: after SIGINT it said that the user rejected the call
although the server had started it, after SIGTERM that the tool may have run. No later turn sees them, because an
interrupted turn does not end cleanly and its session is never resumed (§4.11). Codex and agy
signal behaviour: **Probe:** P-CX-08, P-AG-12. `Graceful` is used for owner cancel, the
pause grace (§4.9), deadline and idle expiry and a refusal marker (§5.6), after the init gate passed; `Kill` for every
stop before that, for lockdown violations, the startup
limit and an init without a connected `daromadar` (§5.5 rule 2), a stream `ProtocolError` (§4.5), the closed-gate rule
and a dropped `execute_turn` (§4.4), lease loss and daemon shutdown.

Stop mapping. The harness records why it stops a turn before it signals. That cause, not the vendor's `result` or the
exit status, decides the `end` of a stopped turn:

| cause of our stop | `end` |
|---|---|
| lockdown violation (§4.6) | `ProviderError{LockdownViolation}` |
| refusal marker (§5.6) | `ProviderError{Refusal}`, also when a `success` result follows |
| wall-clock deadline, idle timeout or startup limit (§4.8) | `ProviderError{Timeout}` |
| init without a connected `daromadar`, or with `apiKeySource` `none` (§5.5 rule 2) | `ProviderError{ToolTransportFailed}`, `ProviderError{AuthRequired}`, also when a `success` result follows |
| stream `ProtocolError` (§4.5) | `ProviderError{ProtocolError}`, also when a `success` result follows |
| pause-grace expiry (§4.9) | `Completed` if a terminal success event arrived, else `Interrupted` |
| owner cancel, lease loss, daemon shutdown (`interrupt(..)`, or a gate that the runtime closed, §4.4, §4.6a) | `Interrupted` |
| reap after `result` (§4.4 step 8) | as the `result` says; `ended_cleanly = false` |

The first cause stands, with two exceptions: a lockdown violation observed at any time replaces it, and a refusal
marker replaces a deadline, startup, idle, pause-grace or `ProtocolError` cause and an init failure without a violation
(§5.5 rules 2 and 3) (otherwise the retries of §12.3 would
repeat a refused request). When both were observed, in either order, the violation decides the end, the kill,
`uncertified` and the audit event, and `TurnReceipt.refusal_seen` is set as well. The `kind` of `Interrupted` is
`Graceful` when SIGINT was the last signal sent, and `Kill` when SIGTERM or SIGKILL was sent. So for Claude our SIGINT
followed by `error_during_execution` / `aborted_tools` / exit 0 is `Interrupted{Graceful}` (or `Timeout`, `Refusal`, or
the pause rule of §4.9), and our `Kill` followed by 143 without a result is `Interrupted{Kill}` (or `LockdownViolation`,
`ProtocolError`); neither is ever `ProcessFailed`, which would start the transient retries of §12.3 for a stop we asked
for.

Exit status mapping, when this daemon stopped nothing: `0` → normal; `143`/signal 15 → `ProcessFailed`;
signal 9 → `ProcessFailed`; agy `3` → `Timeout` (`--print-timeout`)
[research: agy Q3, skeptic gap 6]; agy `1`/`2` → `ProtocolError` (malformed/unsupported input) [research: agy Q3];
claude `1` with `stop_reason: "tool_deferred_unavailable"` cannot occur (defer is not used); any other non-zero
without a terminal event → `ProcessFailed`.

### 4.8 Timeouts

- Wall clock: `deadline_ms` (= turn start + `defaults.turn_timeout`, default `"30m"`) → `Graceful`
  interrupt, `end = ProviderError{Timeout}`. This is the only turn deadline; spec 12 has no separate key.
- Idle: no stdout line AND no in-flight dispatch for this turn (from `TurnSignal`, §4.9) for
  `defaults.idle_timeout` (default `"5m"`) → `Graceful` interrupt, `Timeout`.
- Startup (every provider with `reports_tool_inventory`: claude, agy): no `system/init` (agy: `init`) within
  `defaults.startup_timeout` (default `"25s"`) after the prompt was written, whatever other lines arrived → gate closed,
  `Kill` ladder (SIGTERM), `Timeout`. It is no violation and the provider stays certified: a slow disk or a lost network
  gives no evidence. In step P init came 36 to 124 ms after the prompt (F1); the limit leaves room for a slow start.
  With the `kill_grace` of the ladder it bounds the time in which the prompt runs without a passed gate: at most
  `startup_timeout + kill_grace` = 30 s (spec 14 R-01) while the daemon runs, machine sleep not counted. A process
  orphaned by a daemon crash is stopped by the next start's boot reaper (§4.4), with its token revoked. The timer runs until the init gate passed or the process is
  gone. A closed gate, an error result (§5.5 rule 5) or a logged-out init (rule 2) does not stop it: if no ladder has
  begun by then, `Kill` begins, and the end stays the one of the earlier cause. The injected timer is monotonic and
  stands still while the machine sleeps. When it fires, the harness first reads and parses everything already readable
  on stdout (a biased select, reader first); only then is the init missing, so a daemon that was late does not blame the
  vendor. The gate never opened, so no tools/call ran and nothing was accepted.
- MCP client timeouts: spec 16 owns the MCP timeout budget. The generated configs take their value from
  `ToolExposure::Mcp.client_timeout_ms`, which the runtime fills from `daromadar.toml` `mcp.client_timeout`
  (duration string in spec 10 §9.2's value format, default `"600s"`, spec 16 §4.5) converted to ms: Claude
  `timeout` = that value in ms, Codex `tool_timeout_sec` and agy `timeoutSeconds` = that value / 1000. Without them
  Claude HTTP servers abort at 60 s to first byte and 5 min idle, Codex at 60 s, agy at 180 s [research: mcp
  Q3c–Q3f]. The server-side backstop is spec 16's derived per-call limit `max_call = mcp.client_timeout − 60 s`
  (default 540 s, not configurable), and per-tool limits sit below it (spec 16 §4.5). This crate has no MCP timeout
  key of its own. Approval waits stay ≤ `approval.inline_wait` (brief §1) and correctness never depends on the
  raised timeouts. For Claude, whether the per-server `timeout` is honoured at all is P-CL-08 (PC-8), which the owner
  let M2 start without and which must be run and settled before M2 closes (spec 11 decision 62, decision 82). Until it
  passes, nothing relies on it: every Claude call that M2 serves is a `Fast` tool that answers within the 60 s
  default, an inline approval below 50 s (`approval.inline_wait`, default 20 s) and the init-gate hold of at most
  10 s included (`mcp.init_gate_wait`; spec 16 §3.5, §10), and a
  call that took longer would end on the client side, with the ledger keeping the server's outcome (spec 16 §4.5).
- An in-flight dispatch suspends the idle timer, so a long tool call is bounded by spec 16's `max_call`, not by the
  idle timeout; it still counts against the turn deadline.
- The per-turn MCP token expires at attempt start + `defaults.turn_timeout` + `daromadar.toml` `mcp.token_grace`
  (spec 16 §4.1, minted by spec 12 §4.2); `defaults.turn_timeout` is the only turn-length key, so the token always
  outlives the deadline above.

### 4.9 Pause signal from the dispatcher

`TurnSignal { paused: bool, asked_user: bool, inflight_calls: u32 }` is published by the dispatcher for the turn
attempt. When `paused` or `asked_user` becomes true, the model has been told to end its turn (brief §6.1 step 7). The
harness waits `defaults.pause_grace` (default `"30s"`; the only pause-grace key, spec 12 has none) for the
vendor's terminal event; if the model keeps going, the harness interrupts with `Graceful`. The receipt is then
`end = Completed` if a terminal success event arrived, otherwise
`Interrupted{Graceful}` (`Interrupted{Kill}` if the ladder had to go past SIGINT, §4.7); a Claude
`error_during_execution` result that answers our SIGINT is such an interrupt; the runtime maps either to
`PausedForApproval` / `AskedUser` from the ledger.

### 4.10 Certification and self-test

`daromadar.provider_profiles` (DDL in spec 13; one row per provider, primary key `provider_id`, no `workspace_id`,
§3.3) carries exactly these columns, with these semantics. `ProviderProfileRow` maps them one to one (same names,
`Option` for NULL columns). The list is the union of this spec's columns and those spec 13 adds (`profile_dir`,
`credential_handle`, `config_snapshot`, `config_digest`, `cli_version`, `binary_sha256`, `login_status`,
`login_detail`, `context_window_tokens`, `last_selftest_*`, `last_failed_canary_report`), so both specs show one column set. There is no
`transport` column: CLI versus API is derived from `kind`.

| column | type | meaning |
|---|---|---|
| `provider_id` | text PK | `ProviderId` (id CHECK per spec 13) |
| `kind` | text NOT NULL CHECK (`kind IN ('claude_cli','codex_cli','agy_cli','anthropic_messages','openai_chat')`) | `ProviderKind` snake_case; CLI kinds only for ids `claude`/`codex`/`agy` (`kind = provider_id || '_cli'`), API kinds only for `api:<name>` (§11) |
| `auth_mode` | text NOT NULL CHECK in (`subscription`, `oauth_token`, `api_key`, `none`) | `AuthMode` |
| `profile_dir` | text NULL | `<data>/providers/<name>/` (§4.1); NOT NULL ⇔ a `*_cli` kind |
| `binary_path` | text NULL | resolved absolute path (§4.3); NULL for API kinds |
| `credential_handle` | text NULL | vault handle (brief §4 regex): `vault://providers/claude-oauth-token` for `oauth_token`; the `api_key_handle` for `api_key` on `agy_cli` and API kinds; NULL otherwise, including `api_key` on `claude_cli` / `codex_cli`, where the vendor's own login stores the key (§14.1, §14.2). Spec 13 CHECKs: `auth_mode NOT IN ('api_key','oauth_token') OR credential_handle IS NOT NULL OR (auth_mode = 'api_key' AND kind IN ('claude_cli','codex_cli'))`, and `NOT (auth_mode = 'api_key' AND kind IN ('claude_cli','codex_cli')) OR credential_handle IS NULL` |
| `config_snapshot` | jsonb NOT NULL | the `routing.toml` `[providers.<id>]` table applied at boot; display and audit only, never read for decisions |
| `config_digest` | bytea NOT NULL, 32 bytes | `config_digest` of §4.4 (domain `daromadar.provider.config.v1`) over `config_snapshot` |
| `cli_version` | text NULL | version observed at the last resolution (§4.3); NULL for API kinds |
| `binary_sha256` | bytea NULL, 32 bytes | SHA-256 observed at the last resolution (§4.3); NULL for API kinds |
| `certified_version` | text NULL | last version whose self-test passed (`daromadar doctor` reads this, spec 10) |
| `certified_binary_sha256` | bytea NULL, 32 bytes | SHA-256 of that binary |
| `certified_at_ms` | bigint NULL | NULL ⇔ `certified_version` NULL |
| `init_baseline` | jsonb NULL | certified init snapshot (claude/agy; claude's `apiKeySource` per auth mode, §4.10; agy also the `call_mcp_tool` server-name argument key, §7.3) or certified feature list plus per-model catalog record `models[]` and `codex_home_entries` (codex, §6.1, §6.5), plus `confirmed_flags` (§5.1) |
| `login_status` | text NOT NULL CHECK in (`logged_in`, `logged_out`, `keyring_locked`, `api_key`, `unknown`) | `LoginStatus` variant (§14.4), snake_case |
| `login_detail` | jsonb NOT NULL DEFAULT `{}` | `method`, `expires_at_ms` from `LoginStatus`; never credentials |
| `terms_ack_at_ms` | bigint NULL | §14.4 |
| `terms_digest` | bytea NULL, 32 bytes | `terms_digest` of §4.4 (domain `daromadar.provider.terms.v1`) of the quote set the owner accepted |
| `terms_quote_set_version` | integer NULL | version of the §15 quote set shown; CHECK `(terms_ack_at_ms IS NULL) = (terms_quote_set_version IS NULL)` (and the same for `terms_digest`) |
| `context_window_tokens` | bigint NULL, > 0 | owner override of the context window used by spec 12 §11.4 |
| `last_selftest_at_ms` | bigint NULL | last `self_test` of either kind |
| `last_selftest_ok` | boolean NULL | NULL ⇔ `last_selftest_at_ms` NULL |
| `last_selftest_report` | jsonb NULL | `SelfTestReport` (codes, and the names in `differences[]`; no other stream content), including `self_test_id` (string, the id returned by `ProviderService::self_test`; spec 09 `ProviderView.last_self_test.self_test_id` reads it and the CLI matches on it) |
| `last_failed_canary_report` | jsonb NULL | `SelfTestReport` of the last failed canary; set only by a failed canary, cleared only by a passed one (with the certification). A `Static` run leaves it alone |
| `updated_at_ms` | bigint NOT NULL | |

`self_test(Static)`: version + SHA-256; profile directory layout; login status (§14); provider-specific static checks
(codex: `CODEX_HOME` entry check §6.1, `features list`, unknown-key check and per-model catalog record, §6.5).
`SelfTestReport` carries `self_test_id` (above), `mode`, `passed` and `failures[]` codes (e.g. `config_drift`,
`code_mode_active`), `lockdown: Option<LockdownReport>`, `at_ms`, `auth_mode`, `version` and `binary_sha256` (the
resolved pair that was tested, absent for `api:*`; the SHA-256 as lowercase hex) and `differences[]`: `{ field, change,
name }` with `field` = `skills | agents | slash_commands | api_key_source` and `change` = `added | removed`, each
difference of the candidate from `previous` (for `api_key_source`, `name` = `<auth_mode>:<value>`), sorted, without
duplicates; empty for `Static`.
A run writes one report, at its end. In a run with both phases (spec 09 `canary: true`) the `Static` phase writes none of
its own: if it fails, the run ends without a canary and its report has `mode = static`; otherwise the canary's report is
the run's. So a run never replaces the report that its own `--accept-changes` needs.
When a requested run's canary is skipped after a passed `Static` phase, the run still writes `last_selftest_report` with
its `self_test_id`, `mode = static`, `passed = false` and the code `canary_skipped:<reason>` (`exhausted` or
`mcp_unavailable`), so a caller that waits for the id gets its answer. This is not a failed canary: it leaves
`last_failed_canary_report` and the provider status alone, sends no notification, and a due canary stays due.
`self_test(Canary)`: one turn with the full lockdown recipe, the daromadar MCP endpoint with a canary bearer, prompt
`"Reply with the single word OK. Do not call any tool."`, and the model of `[providers.claude] models.default` (§11;
the template sets `claude-sonnet-5-5`, decision 85; the vendor's default when empty); passes if the gate passes with
the certification expectation below, the turn ends successfully, no native tool event occurs and usage parses. A
canary that ends as `Refusal` (§5.6) certifies nothing, whatever the init showed: the test fails with the code
`canary_refused`, the report and the notification name the model that refused (`original_model` of the refusal marker,
else `system/init.model`) and tell the owner to set `models.default` to another model and run `daromadar providers
self-test claude` again. It is not a violation and
changes nothing else. In step P the default model, Fable 5.1, refused this prompt in 2 of 2 turns (PC-2 and PC-13,
2026-11-30), and Sonnet 5.5 answered it in 3 of 3 (decision 75). The canary turn also has its own
`AttemptGate` (§4.6a). Its endpoint comes from the harness's injected `Arc<dyn CanaryTokens>`
(`daromadar_types::dispatch`, spec 16 §4.2a): `open(provider, deadline + token grace)` gives the fields of
`ToolExposure::Mcp` (`catalog_digest` all zero: the session is never resumed), the MCP server answers every tool call
with spec 16 §6.6's fixed self-test text in every gate state, and the guard is dropped after the process is reaped.
`CanaryUnavailable` skips the test with `mcp_unavailable`: nothing is spawned and no canary report is written, so a
canary that is due stays due (below). A `tools/call` of a daromadar tool is
refused and does not fail the test. After a Claude update that §4.3 noticed it is the first turn of the new version, so
a built-in tool that the update brought back shows up with the canary prompt and not with the owner's. A canary turn
costs a small amount of subscription quota and is skipped for providers whose status is `exhausted`.

**Certification expectation.** A canary checks init against the candidate and not against what is certified, because a
new version can never equal `certified_version`. The gate takes a `GateExpectation`: `Certified(&InitBaseline)` in every
turn and reviewer call (§5.5, §7.5 as written), `Candidate { version, binary_sha256, previous: Option<&InitBaseline>,
strict: bool }` in a canary, where `strict` says that (version, SHA-256) equals the certified pair or that the provider
is `uncertified` with `last_error_class = lockdown_violation`, whatever the binary, and

| check | rule for a candidate |
|---|---|
| version, binary | the reported version equals the one that §4.3 resolved from the binary just before the spawn; its SHA-256 is resolved again after the turn and must be equal, else `binary_changed` |
| tools, mcp_servers, cwd (claude) | as in §5.5: the permitted inventory is fixed and needs no baseline |
| plugins (claude), `permissionMode` / `permission_mode` | equal to `previous`; without one (first enrollment) recorded (agy: `request-review`) |
| `apiKeySource` (claude) | equal to the value of `previous` for the configured auth mode (`none` instead: `AuthRequired`, §5.5). A mode without a value (first enrollment, or the owner changed `auth_mode`) has it recorded, the other modes keep theirs, and it is listed in the report and the notification |
| skills, agents, slash_commands (claude) | with `strict`: equal to `previous` when there is one, so neither a canary nor a vendor update accepts what a turn just refused; a difference is listed in the failed report and its notification. Otherwise recorded, and every difference from `previous` is listed in the report and in the notification of `provider.version_certified`. In both cases a field with a wrong type, or absent although `previous` has it, fails |
| `init.tools` (agy) | ⊆ `previous.tools`, or without one ⊆ the names of the P-AG-03 fixture, plus `mcp_daromadar_*`; a new name fails as `unexpected_tool:<name>` |

**Owner certification.** After a violation the owner may accept what a changed binary brings:
`providers self-test <name> --accept-changes` runs a canary in which the skills, agents and slash commands row is
recorded instead of compared, if
(version, SHA-256) differs from the certified pair and `last_failed_canary_report` is of this same pair and its
`differences[]` hold every difference in these three fields now seen. Otherwise the flag changes nothing. Every other row
stays as it is, and `provider.version_certified` says `owner_accepted` and names the differences and the owner.

`none` can be recorded as a mode's `apiKeySource`, because it is what a subscription login reports (P-CL-03: all 24
logged-in inits of step P, 2026-11-30 and 2026-12-01; the `api_key` and `oauth_token` modes were not measured, and
their first canary records their value). A logged-out profile reports `none` too (P-CL-19, one run), so in the
subscription mode `apiKeySource` does not tell a missing login; §5.6 does (the CLI's `authentication_failed` line). A
logged-out profile cannot pass, because the canary turn must end successfully. A claude provider whose
baseline has no value for the configured auth mode is not certified for it: §12.2 skips it as `Uncertified`, and no turn
runs, until a canary passed.

A failed row that §5.5 rule 2 calls affirmative is a `LockdownViolation` as ever; the other rows of that rule fail the
test with their class. Only after the whole canary passed does one transaction, the one `ProviderStateStore::certify`
call (§3.3), store `certified_version`, `certified_binary_sha256`, `init_baseline`, the state change out of
`uncertified` (the status event `SelfTestPassed { canary: true }`, §10.3) and `provider.version_certified`; until then
every turn still meets the old certification, so nothing routes to the new version.

Triggers: first enrollment (`providers login`), an `auth_mode` change, version or SHA-256 change, a lockdown violation,
and `daromadar providers self-test <name>`. All but the last are read from stored state, so a crash loses none. A canary
is **due** for an enabled CLI provider while one of these holds:
(a) the certified pair is absent or differs from the resolved (version, SHA-256) (§4.3);
(b) `claude`: the baseline has no `apiKeySource` for the configured auth mode;
(c) its `provider` row is `uncertified` with `last_error_class = lockdown_violation`;
(d) its `provider` row is `uncertified` with any other `last_error_class`, or none: for example after `config on`
(§10.3), after a `ConfigDrift`, or for a provider that was never certified;
unless it was answered: `last_failed_canary_report` has the resolved pair and the configured `auth_mode`, and, for (c)
and (d), its `at_ms` is not earlier than the row's `observed_at_ms` (a canary writes both with the same time when it
fails). So a provider that `config on` re-enabled without a violation outstanding gets its canary at the next `serve`
start, where config is read (only there until `m6-router` builds the routing reload, §11), even when a canary failed
before it was disabled, because `config on` writes the row with that start's time (§10.3); after a violation (c) applies
as before. A report whose failure is `auth_required` or `keyring_locked` answers nothing: the login ended the test, so
the canary is due again and waits for a login like any due canary. With `on_version_change = "disable"` nothing is due
while the certified pair is present and differs from the resolved pair, whichever of (a) to (d) holds: only the owner's
self-test certifies the new pair. An absent pair (first enrollment) stays due. A `Static` run answers nothing, and an
automatic canary that was skipped, or any that was cut off, writes nothing. A due canary starts only when §12.2 would
not skip the provider for its terms, its login or a sealed vault; until then it stays due. Other events keep the two
status columns (§10.3). Due-ness is checked, after the binary was resolved (at boot also after the login status was
read, §14), at boot after the startup reconciler (spec 12 §10.3), once the MCP listener serves (spec 16 §2.4), every
`providers.version_check_interval`, and at once after a violation, a login or an `auth_mode` change. Policy
`on_version_change = "self_test" | "disable"` (routing.toml, default `self_test`): every self-test is audited as
`provider.self_test` (`kind` = `static|canary`, `passed:bool`, `version`, `binary_sha256`, `failures[]` codes; spec 08
§4.6); on pass the new version becomes certified, which is audited as `provider.version_certified` in the same
transaction as the `certified_*` / `init_baseline` update and the status change (the one `certify` call, §3.3;
notification `provider_certified`, severity `warning` when `differences[]` is not empty, else `info`); on fail the
provider stays `uncertified` (notification `provider_lockdown_failed` for a violation, else `provider_degraded`; the
text lists `differences[]`). A detected version or SHA-256 change is audited as spec 08's `provider.version_changed`
(`old_version?`, `new_version`, `binary_sha256`). For claude and agy the gate in every turn compares `init` against
`init_baseline`, so a passed canary is required before the new baseline is stored.

### 4.11 Vendor session resume versus transcript replay

`resume_verdict` is the single resume decision: spec 12 §13 calls it and does not restate the rule. It returns
`Resume` only if ALL hold; otherwise `Replay{reason}` and the runtime assembles a full context (spec 12) into a
`Fresh` session:

0. `ctx.resume_enabled`: `routing.toml sessions.resume` (default true) AND `[providers.<id>] resume` (default true
   for `claude` from M2b, false until then; `false` for `codex` and
   `agy` until their resume probes pass — P-CX-04/P-CX-05, P-AG-11 —
   sheet B16; not allowed for API kinds, which always replay). Until M2b (`m2b-claude-resume`,
   spec 11 §3.4b) builds conditions 1 to 9, `[providers.claude] resume = true` is a
   `routing.toml` validation error (§11), so the verdict is always `Replay` (decision 83).
1. `prior.provider == self.id()` and `prior.auth_mode == ctx.auth_mode`.
2. `prior.ended_cleanly`: the vendor process emitted its terminal success event and exited 0, and the attempt was
   not recovered from a crash, not interrupted and not ended by the interrupt ladder. For Claude it is also false when
   the stream carried a refusal marker, or a `user` line that is not our replayed input and has any block that is not a
   tool result (§5.6): the vendor session may then hold text the owner never wrote, and `--resume` would replay it. The
   harness sets it in `TurnReceipt.vendor_session` from the process facts; the runtime clears it before storing
   `runs.vendor_session` when the derived outcome is not `Completed`, `PausedForApproval` or `AskedUser` (spec 12 §13);
   the runtime stores it via `AttemptEnd.run_vendor_session` (spec 13 §12).
3. `ctx.attempt == 1` (crash-recovery attempts always replay with the receipts block, brief §6.2).
4. `Some(prior.vendor_version) == ctx.certified_version`.
5. Digests unchanged: `system_prompt_digest`, `catalog_digest`, `rules_digest` and `skill_digest` of `prior` equal
   those of `ctx` (Claude reuses the recorded system prompt on resume [research: claude Q5a]). `catalog_digest` is
   spec 16 §5.1's `ToolRegistry::catalog_digest()`, so any change to the model-visible tool list forces `Replay`.
6. No transcript compaction since the prior turn: `ctx.compacted_since_turn_no` is `None` or ≤ `prior.last_turn_no`.
7. `Some(prior.last_turn_id) == ctx.previous_turn_id` (no other provider ran a turn in between).
8. `!ctx.session_in_use` (one process per vendor session [research: claude Q5a]).
9. `ctx.now_ms − prior.last_used_at_ms ≤ ctx.max_idle_ms`, from `routing.toml sessions.resume_max_idle`
   (default `"1h"`). Vendor retention is an upper bound that the default stays far below: Claude
   transcripts are swept after `cleanupPeriodDays`, which daromadar sets to 30 [research: claude Q5a]; Codex and agy
   session retention is **Probe:** P-CX-05, P-AG-11.

A failed resume (vendor reports the session missing) returns `end = ProviderError{SessionUnavailable}`, also when the
report comes as an error result before init (§5.5 rule 5); the runtime
retries the same provider once with `Replay` before any failover. Vendor session files are a cache; daromadar's
transcript (`daromadar.messages`) is authoritative. Cross-provider failover always replays; vendor session files are
never copied between vendors.

## 5. Claude adapter (`claude`, certified 2.1.332)

### 5.1 Command

```
claude -p
  --input-format stream-json --output-format stream-json --verbose --replay-user-messages
  --tools ""
  --mcp-config <turn-dir>/mcp.json --strict-mcp-config
  --allowedTools "mcp__daromadar__*"
  --permission-prompts none
  --restricted
  --disable-slash-commands
  --settings <turn-dir>/settings.json
  --system-prompt-file <turn-dir>/system-prompt.md
  [--model <model>]
  ( --session-id <uuid> | --resume <vendor_session_id> )
```

Sources: [research: claude Q1a, Q1b, Q1e, Q3a, recommendations]; `--permission-prompts none` [research: claude Q7a]
(documented "when nobody is available to answer permission prompts, for example in a scheduled job").

Probe-gated flags. These appear in local `claude --help` 2.1.332 but not in the research record, and an unknown flag
makes `claude -p` exit with an error, so they are NOT in the default argv. Each is added only after its probe
fixture confirms it on the certified version (the probe result is stored in `init_baseline.confirmed_flags`). The
build knows the confirmed set as a constant, `CONFIRMED_FLAGS` (flag and certified version, from the settled probe
registry); a passed canary (§4.10) copies the entries for the version it certifies into `init_baseline.confirmed_flags`,
and the argv builder reads only that baseline field, so a flag never reaches a version it was not confirmed on:

| flag | use when confirmed | probe | behaviour until confirmed |
|---|---|---|---|
| `--no-chrome` | every turn | P-CL-16, confirmed on 2026-12-01 (one run: accepted, exit 0, `system/init.tools` unchanged); enters the argv once its scrubbed fixture is committed | omitted; the init gate (§5.5) already rejects any browser tool |
| `--effort <low\|medium\|high\|xhigh\|max>` | when routing sets an effort for claude, from M6 on | P-CL-17, pending with consumer M6 (owner decision 2026-12-02): only `low` was run, and no field of `system/init` or `result` shows the applied level (`per_turn_effort_active` is `true` with and without the flag) | never passed before M6; `effort_applied = false` recorded on the turn |

Never passed: `--json-schema`. The assumption that a tool-less turn with it keeps `tools == []` was refuted in step P
(2026-11-30, F6, PC-14): `init.tools == ["StructuredOutput"]`, and the model calls it as a `tool_use`. Allowing it
would put an exception into the inventory check and the stream watch, so `capabilities().structured_output` is
`false` for claude and §13's prompt fallback is the path.

Not used: `--bare` (never reads OAuth [research: claude Q7f]), `--safe-mode` (it dropped the `--mcp-config` server:
`mcp_servers == []`, no request at the server, P-CL-15, one run, 2026-12-01; whether it drops `--settings` hooks was
not measured), `--betas` (API key users only [research: claude Q8b]), `--dangerously-skip-permissions`,
PreToolUse `defer` hooks (brief §1). Every flag is passed again on `--resume` (`-p --resume` "starts the run in the
permission mode a new `claude -p` run would start in" [research: claude Q5a]). Tool-less turns (§13) omit
`--mcp-config` and `--allowedTools`; `--strict-mcp-config` stays.

### 5.2 Environment additions

```
CLAUDE_CONFIG_DIR=<data>/providers/claude/config
CLAUDE_CODE_DISABLE_CLAUDE_MDS=1
CLAUDE_CODE_DISABLE_AUTO_MEMORY=1
ENABLE_CLAUDEAI_MCP_SERVERS=false
ENABLE_TOOL_SEARCH=false
MCP_DISCOVERY_CACHE=0
CLAUDE_CODE_OAUTH_TOKEN=<from tijori EnvVarSink>   # oauth_token mode only (§14.1)
```

[research: claude Q1d, Q1f, Q6a]. The child environment is built inside the `EnvVarSink` closure (§14.1). The
vault's `UseGate` commits `vault.secret_used{sink: env_var}` (spec 08) before the delivery exists, so the closure
only ever sees a delivery whose use is already durable. On `AuditUnavailable` (`VaultUseDenied{reason:
audit_unavailable}`, spec 04, spec 08) the child is not spawned and `execute_turn` returns
`Err(ProviderError{InvalidRequest})` with detail `vault_use_denied:audit_unavailable` (`VaultSealed` for a sealed
vault); the harness never spawns without the variable and never falls back to another credential or auth mode for
that turn. Never set: `CLAUDE_AUTO_BACKGROUND_TASKS` (a moved call's result is lost when a
`-p` run ends [research: claude Q6c]), `CLAUDE_CODE_RETRY_WATCHDOG` (daromadar waits for quota durably instead,
§10), `CLAUDE_CODE_RESUME_INTERRUPTED_TURN`, `MCP_SDK_GENERATION` (with `v1` the client connects through
`initialize`, PR-16-01b; whether it then sends the `claudecode/toolUseId` that spec 16 §7.4 step 5 requires was not
measured).

### 5.3 Generated per-turn files

`mcp.json` (0600; literal token; deleted at turn end):

```json
{"mcpServers":{"daromadar":{"type":"http","url":"http://127.0.0.1:<port>/mcp",
  "headers":{"Authorization":"Bearer <per-turn token>"},"timeout":600000,"alwaysLoad":true}}}
```

`timeout` is `ToolExposure::Mcp.client_timeout_ms` (from `mcp.client_timeout`, 600 000 by default); spec 16 §4.4
is normative for this file and the golden test compares byte-exactly against it.

`type` is mandatory; an invalid entry is skipped and reported in `mcp_server_errors` [research: claude Q6a]. Whether
`timeout` in a `--mcp-config` file behaves like `.mcp.json`: **Probe:** P-CL-08. Until it passes, nothing relies on
it (§4.8).

`settings.json` (0600, no secrets):

```json
{"cleanupPeriodDays":30,"autoMemoryEnabled":false,"disableClaudeAiConnectors":true,"strictMcpConfig":true}
```

[research: claude Q1d, Q5a]. `system-prompt.md` (0600): `TurnRequest.system_prompt`.

### 5.4 Input

One stdin line right after the spawn, before the gate (§5.5), then nothing until `result`:

```json
{"type":"user","message":{"role":"user","content":"<rendered TurnInput>"},"parent_tool_use_id":null,"uuid":"<uuid>"}
```

[research: claude Q3a]. `--replay-user-messages` echoes it (`type:"user"`, `isReplay:true`) as acknowledgement. Only a
`user` line with `isReplay:true` and exactly the `uuid` we sent acknowledges the input. There is no throwaway first
message: it would cost a turn, and would still send the system prompt and a resumed history before the gate. After
the first `result` the harness closes stdin and waits for exit (a later `result` can follow a task notification
[research: claude Q2a]; with no tools besides daromadar's none is expected). **Probe:** P-CL-02 (whether an
`initialize` control request must be the first stdin line; startup failure `initialize_not_first` exists since
2.1.317 [research: claude Q3a]). P-CL-13 is confirmed: after a successful `result` and the close of stdin the CLI
exited within 383 to 732 ms in 15 of 15 captures (2026-11-30 and 2026-12-01), far below §4.4 step 8's 10 s.

### 5.5 Init gate

Evidence: the `system/init` message. Fields: `session_id, apiKeySource, claude_code_version, cwd, tools[],
mcp_servers[{name,status,source?}], model, permissionMode, slash_commands[], output_style, skills[], plugins[],
agents[], plugin_errors?, mcp_server_errors?, capabilities?` [research: claude Q2a] (`agents[]` and the plugin entries
`{name, path, source}` as recorded in step P, P-CL-03). Plugins are compared with the baseline as whole entries; agents,
skills and slash commands as lists of names.

Order. In every session of step P that got a prompt (13 on 2026-11-30, 12 on 2026-12-01; F1) the CLI printed no init and
no model output until the first user message was written to stdin; `system/init` came 36 to 124 ms after it and before
any assistant message. The 5 sessions started without a prompt on 2026-11-30 printed nothing for 60 s. A `--resume` of a
missing session printed an error `result` without init before any prompt (P-CL-19). Before init the client had already
done `server/discover` and `tools/list`, in the sessions with the MCP server. So the prompt is written first. The rules
are then:

1. Until `system/init` passed the checks below, the attempt's gate is `Waiting` (§4.6a): no tools/call is executed,
   and no model output is accepted. An `assistant` message or a success `result` before init is a §4.6 violation. It is
   not stored, not streamed to any surface, and never becomes `final_text`. No content-bearing event is
   emitted before init, and the echo of our input does not open the gate.
2. An init that fails the checks below is classified by the first row that fits. In every row the gate closes and never
   opens, nothing is accepted as text, `prompt_sent = true` and usage is reconciled.

   | evidence | end | process |
   |---|---|---|
   | affirmative: an extra tool, server, plugin, skill or agent, `mcp_server_errors` that name another server, or a checked field with a wrong value (an `apiKeySource` that is neither the baseline value nor `none` included), whatever else is missing; a list that only lacks entries is the next row | §4.6 violation (rule 2 there): `LockdownViolation`, `uncertified` | SIGTERM (`Kill` ladder) |
   | entries only missing: `agents`, `plugins`, `skills` or `slash_commands` lack entries of the baseline, nothing is extra, every other checked field is right (at most the faults of row 4 besides; with row 3's fault as well, row 3 decides) | the gate stays closed and the next `assistant` or `result` line decides (`user` lines such as the replay acknowledgement, `rate_limit_event`, `system/*` and `command_lifecycle` lines before it are read past, as in row 3; a foreign `tool_use` stays a violation at any time): a line of the CLI's own (`is_api_error_message`, model `<synthetic>`) is no model output and is classed by its `error`: `authentication_failed` → `AuthRequired`, `rate_limit` → `QuotaExhausted`, another → rule 5's class, none of them a violation; any other `assistant` line, a `tool_use` or a success `result` → row 1 (`LockdownViolation`); an error `result` → rule 5's class; none within the startup limit → `Timeout` | read on as in row 3 until that line, then the `Kill` ladder |
   | `apiKeySource` is `none` and the baseline value is not; otherwise at most the faults of row 2 (lists that only lack entries) and row 4. A subscription login itself reports `none` (24 of 24 logged-in inits, P-CL-03), so in that mode this row never matches and a missing login is told by §5.6 | `AuthRequired` | read on until the terminal result, the exit or the startup limit (§4.8), then `Kill`; `assistant` and `result` lines are no violation, whatever the result says |
   | the only faults: `daromadar` is missing from `mcp_servers` or not connected, `mcp_server_errors` name only it, expected tools are absent | `ToolTransportFailed` | `Kill` ladder |
   | no init within the startup limit (§4.8) | `Timeout` | `Kill` ladder |

   An absent or unparseable checked field, other than the faults of row 4, counts as a wrong value (row 1); row 4 needs
   readable `tools` and `mcp_servers` lists, and only `mcp_server_errors` and a field that the baseline lacks too may be
   absent. Only the first row is a violation (row 2 becomes row 1 when its next `assistant` or `result` line is model
   output); the others leave the provider certified and give `init_gate = NotReached`. A foreign `tool_use` is a
   violation at any time.
3. Exactly one init per process start. While the gate is `Open`, a second `system/init` that differs from the first in
   `session_id` or in a field of the gate table below (`mcp_server_errors` included) is a §4.6 violation (`phase =
   init_gate`); if the only difference is the fourth row of rule 2, it is `ToolTransportFailed` instead, with
   `init_gate` still `Passed`. Other fields are
   not compared; a different `model` gives `Warning{InitModelChanged}`. An equal one is ignored and counted. Once the
   gate is `Closed`, §4.6a's closed-gate paragraph applies instead.
4. For a stop that began before init, whether the harness signalled (§4.7) or the runtime closed the gate (§4.6a):
   `assistant` and `result` lines are not accepted as text and are no violation under rule 1, and rule 2's last row does
   not apply (the startup timer still starts the `Kill` ladder, §4.8). The usage they report is still counted, and the
   stream watch still applies: a foreign `tool_use` is a violation. A late init opens nothing. It is checked under the
   closed-gate paragraph of §4.6a, so it can still be a violation, but not for what our own stop caused. A stop that
   began after init follows §4.7; its second init, rule 3.
5. An error `result` before init (`is_error`, or a subtype other than `success`), and an exit by itself before init, are
   no model output. They close the gate. Nothing is stored or streamed, the text of the result included, and no signal
   is sent unless the process does not exit (§4.4 step 8, at the startup limit at the latest). The end is the class of
   the error by §5.6 and the stderr classifier (§4.5): `SessionUnavailable` for a `--resume` whose session is missing
   (§4.11), `AuthRequired` for a logged-out profile, otherwise `ProcessFailed` unless §5.6 names another class.
   `init_gate = NotReached`; the prompt was written, so this is an `Ok(TurnReceipt)`. P-CL-19 (2026-12-01, one run
   each): a missing session gave exactly this, an `error_during_execution` result without init 0.5 s after the spawn,
   before a prompt was written, and exit 1 at 1.0 s; a logged-out profile gave init first and its error after it
   (§5.6), so it does not end by this rule. Both orders stay covered.
   A logged-out init can also lack entries: in a new, empty profile the `agents` lacked `web-fetch` (P-CL-19, one run;
   why is not known). That is rule 2's second row: the gate stays closed, and the CLI's own `authentication_failed`
   line that followed makes it `AuthRequired`, stopped and not counted (decision 72, owner decision). With equal agents
   the init passes, and §5.6 gives the end.

The accepted risk is spec 14 R-01: if a Claude update brought back a built-in tool, the vendor would already have the
prompt, and that tool could act with the owner's user rights until the kill that follows a failed init has ended the
process. Every stop before a passed init is the `Kill` ladder (§4.7), so this lasts at most `defaults.startup_timeout +
defaults.kill_grace` = 30 s after the prompt while the daemon runs (§4.8), also when init does not come. A gate before the prompt would be
better, and this spec adopts one if a certified version offers it; P-CL-20 (the `initialize` control request) is
where that is found out. For 2.1.332 it found none (one run, 2026-12-03, decision 80): the `control_response` to the
request came before the prompt and listed no tools, and `system/init` came only after the prompt. So the gate stays
after the prompt, and R-01 is unchanged.

Pass only if:

| check | rule |
|---|---|
| tools | every entry is `mcp__daromadar__<name>` or `EndConversation` [research: claude Q1a]; every name in `expected_tools` is present |
| mcp_servers | exactly one entry, `name == "daromadar"`, status connected; `mcp_server_errors` absent or empty |
| skills / plugins / agents / slash_commands | equal to `init_baseline` (built-ins observed at certification; step P saw no skills and no slash commands, 4 built-in plugins and 6 agents, P-CL-03; that profile skills, hooks and memory do not load: **Probe:** P-CL-09) |
| apiKeySource | equals the baseline value for the configured auth mode (subscription: `none`, P-CL-03; the other modes are recorded by their first canary, §4.10) |
| permissionMode | equals baseline (manual mode is the `-p` default since 2.1.302 [research: claude Q1e]) |
| claude_code_version | equals `certified_version` |
| cwd | equals the turn dir |

On a pass the harness opens the gate and then emits `GatePassed` (§4.6a). That init precedes any assistant message is
part of the same measurement (P-CL-01: in every session with a prompt). Tool-less turns require `tools == []` and
`mcp_servers == []` (`""` removes `EndConversation` when no MCP tools remain [research: claude Q1a]), and any `tool_use`
in them is a §4.6 violation with `phase = mid_stream`, `EndConversation` and `StructuredOutput` included.

### 5.6 Stream mapping

| stdout message | ProviderEvent / effect |
|---|---|
| `system/init` | `Init`, `VendorVersion`, `VendorSession{session_id}`; gate §5.5; a second, differing one → §5.5 rule 3 |
| `system/status` (`status:"compacting"`) | `Warning{Compacting}` |
| `system/compact_boundary` | `Compaction{trigger, pre_tokens}`; `compactions += 1` [research: claude Q2d] |
| `system/api_retry` | `Retry{attempt, max_retries, delay_ms: retry_delay_ms, category: error}`; category `rate_limit` → also `RateLimit{status: Hint}` [research: claude Q2c] |
| `system/permission_denied` | `NativeToolDenied{source: PermissionDenials}` |
| `system/model_refusal_fallback`, `system/model_refusal_no_fallback` | `Warning{Refusal}`, then the refusal rule below |
| `system/informational`, `command_lifecycle` | known; ignored, not counted as unknown; their text is never stored |
| `assistant` | before the gate passed → §4.6 violation (§5.5 rule 1; dropped after a logged-out init, rule 2, and after our own stop, rule 4); text blocks → `AssistantMessage`; `tool_use` blocks → `ToolCallObserved` (name not `mcp__daromadar__*`/`EndConversation`, or any in a tool-less turn → §4.6 violation); `message.usage` → `UsageProgress` deduplicated by `message.id`; `error:"rate_limit"` → `RateLimit{Hint}` [research: claude Q2b, Q2c]. A line with `is_api_error_message: true` is the CLI's own message (model `<synthetic>`, with an `error` field: 7 of 7 limit and logged-out lines, 2026-12-01) and not model output: its text gives no `AssistantMessage` and is never stored, and its `error` is read (`rate_limit` above, `authentication_failed` below). Before init it stays a violation (§5.5 rule 1), and a `tool_use` in it is still watched |
| `user` with tool_result blocks | `ToolResultObserved`; any other block in the line is dropped, with `Warning{UnexpectedUserLine}` without content and `ended_cleanly = false` |
| `user`, `isReplay:true` and the `uuid` of §5.4 | input acknowledged |
| any other `user` line | dropped: never stored, streamed or replayed as owner input; `Warning{UnexpectedUserLine}` without content; `ended_cleanly = false` |
| `rate_limit_event` | `RateLimit(..)` (§10.2) |
| `result` | before the gate passed: success → §4.6 violation (§5.5 rule 1), error → §5.5 rule 5, after a logged-out init → rule 2, after our own stop → rule 4; else terminal: `final_text = result` (none when `is_error`: that text is the CLI's notice, for example a limit notice with the owner's time zone, and is never stored), `structured_output` not read (the field exists: PC-14, 2026-11-30), usage §9.3, `stop_reason`, `terminal_reason`, `permission_denials` (count → `native_denials`), `api_error_status`, `is_error`, subtype, `safety_stops` (refusal rule below) |
| `stream_event` | ignored (`--include-partial-messages` is not passed) |
| anything else | ignored, counted |

Refusal rule (step P, 2026-11-30, F7, 4 turns with Fable 5.1: after a vendor safety classifier stopped a reply, the
CLI emitted a `system/informational` event, an injected user message (`isSynthetic`, `refusal_retry`) and only then
`system/model_refusal_fallback` (`scope: "session"`), and a fallback model answered, wrongly in one of the four; the
`result` had `safety_stops: 2`, against 0 in every other turn). The injected line comes before the marker and is
dropped like any other `user` line (above). On either marker the harness closes the gate, starts the `Graceful` ladder
(SIGINT; before the init gate passed the `Kill` ladder, §4.7) and fixes `end = ProviderError{Refusal}`, even if a
`success` result follows. A `result` with `safety_stops` above 0 has the same effect on the end and `refusal_seen` when
no marker came before it (not seen; a late second signal, decision 78).
Nothing after the marker is accepted: no `AssistantMessage`, no `final_text`; a foreign `tool_use` after it is still a
§4.6 violation. `refusal_seen = true`, whatever the end (§4.7), and `ended_cleanly = false`. There is no failover
(§12.3): the router does not shop a refused request around, and the vendor's own fallback must not do it either. Usage
of all models in `modelUsage` is counted (§9.2; rule 3 there when no result came). Handlers that already started settle
normally (spec 16 §8.2). The run fails as `Refused` and has no further turn: spec 12 §4.4 ranks the refusal directly
after a lockdown violation, above pending approvals and questions, and closes those by its rule for a run that ends
failed. Nothing of them is executed, also when the stop itself parked the call.

A turn that this daemon stopped takes its end from §4.7's stop mapping, and the following rules apply to the rest.
`result` subtype → end: `success` and not `is_error` → `Completed` (a limit and a missing login came as `success` with
`is_error: true` and `terminal_reason: "api_error"`, 7 of 7 on 2026-12-01, so the subtype alone decides nothing);
`error_max_turns`, `error_max_budget_usd`, `error_max_structured_output_retries` → `ProviderError{InvalidRequest}`;
`error_during_execution` → `ProviderError{ProcessFailed}` (only when we sent no signal, §4.7; may carry zeroed usage
[research: claude Q5b]), except on a `Resume` turn whose error result came before init with `errors[0]` starting
`No conversation found with session ID` (stderr has the same text): `SessionUnavailable` (§4.11; P-CL-19, one run;
the same error after init, or with the prompt already written, was not seen); `api_error_status == 429` or a
rate-limit event whose `status` is `rejected` in this turn → `QuotaExhausted` (§10.2); 401/403 → `AuthRequired`; an
`assistant` line with `is_api_error_message: true` and `error: "authentication_failed"` after a passed init →
`AuthRequired`, also when the result is `success` with `is_error: true` and `api_error_status: null` (P-CL-19, one
run); 5xx/overloaded → `Overloaded`. A `success` result with `is_error: true` after a passed init that none of these
classes → `ProviderError{Unknown}`.

## 6. Codex adapter (`codex`, certified 0.172.0)

### 6.1 Command

Fresh:

```
codex exec --json --skip-git-repo-check -C <turn-dir> -s read-only
  --ignore-user-config --ignore-rules --strict-config
  <lockdown -c list>  <mcp -c list>  -m <model>  [--output-schema <turn-dir>/schema.json]
  -
```

Resume (same exec-level options, then the subcommand):

```
codex exec --json --skip-git-repo-check -C <turn-dir> -s read-only --ignore-user-config --ignore-rules
  --strict-config <lockdown -c list> <mcp -c list> resume -m <model> [--output-schema <turn-dir>/schema.json]
  <vendor_session_id> -
```

Flags from local `codex exec --help` / `codex exec resume --help` 0.172.0. `resume` lists `-c`, `-m`,
`--output-schema`, `--json`, `--skip-git-repo-check`, `--ignore-user-config`, `--ignore-rules`, `--strict-config`,
`--ephemeral` but not `-s`/`-C`; whether exec-level `-s`/`-C` apply to `resume` is **Probe:** P-CX-04, which is why
`sandbox_mode="read-only"` is also passed as `-c`. `-m` and `--output-schema` are always passed on resume exactly as
on a fresh turn; a resumed turn never inherits the session's earlier model or schema. `-m <model>` is required on
every turn (§6.5 "Model catalog and tool mode"). No `--ephemeral`: sessions are kept so `codex exec resume <id>` works (brief §7); the resume
form is used only when `[providers.codex] resume = true`, which the template leaves `false` until P-CX-04 and
P-CX-05 pass (sheet B16). The prompt is
read from stdin (`-`), then stdin is closed. `--ignore-user-config` skips only `$CODEX_HOME/config.toml` (local
help); it does not skip global AGENTS.md, skills, rules, the model cache or managed/system config. Two measures cover
those inputs. First, the profile `CODEX_HOME` is created by daromadar and must contain no `config.toml`, `AGENTS.md`,
`skills/`, `rules/` or `*.config.toml`; `self_test` lists the directory (`TurnDir::codex_home_entries`, names and
types only, §3.2) and fails with `ConfigDrift` on any entry outside the vendor-written allowlist (`auth.json`,
`sessions/`, logs, caches), recorded in `init_baseline.codex_home_entries`. Second, the empty per-turn cwd (§4.1) and
the `-c` settings on argv cover the rest. The vendor's managed/system config is outside daromadar's control and is a
spec 14 R-02 residual.

Every `codex` process daromadar spawns or tells the owner to run (exec turns, resume, `features list`, `login`,
`login --device-auth`, `login --with-api-key`, `login status`, `app-server`) carries
`-c cli_auth_credentials_store="file"` and `CODEX_HOME=<data>/providers/codex/home`.

Lockdown `-c` list (brief §7, [research: codex Q3a, recommendations]):

```
-c sandbox_mode="read-only"            -c approval_policy="never"          -c approvals_reviewer="user"
-c features.shell_tool=false           -c web_search="disabled"            -c features.view_image=false
-c features.image_generation=false     -c features.apps=false              -c features.plugins=false
-c features.multi_agent=false          -c features.multi_agent_v2=false    -c agents.enabled=false
-c features.memories=false             -c features.hooks=false             -c features.goals=false
-c features.sleep_tool=false
-c features.tool_suggest=false         -c features.browser_use=false       -c features.computer_use=false
-c features.in_app_browser=false       -c skills.bundled.enabled=false     -c skills.include_instructions=false
-c project_doc_max_bytes=0             -c history.persistence="none"       -c cli_auth_credentials_store="file"
```

`features.multi_agent` is Deprecated at 0.172.0 but kept; `features.multi_agent_v2=false` is added beside it, and
`agents.enabled=false` stays. `apply_patch` and the code-mode `exec`/`wait` executors cannot be removed by a flag:
both are selected by the model catalog (`apply_patch_tool_type`, `tool_mode`), not by `features.*`. The read-only
sandbox blocks `apply_patch` writes [research: codex Q3a]; code mode is handled by the §6.5 "Model catalog and tool
mode" rule. MCP resource helper tools are registered whenever an MCP server is configured; the
daromadar server exposes no resources. `approval_policy="never"` sends no approval requests at all
[research: codex Q2b, Q2c].

MCP `-c` list:

```
-c mcp_servers.daromadar.url="http://127.0.0.1:<port>/mcp"
-c mcp_servers.daromadar.bearer_token_env_var="DAROMADAR_MCP_TOKEN"
-c mcp_servers.daromadar.required=true
-c mcp_servers.daromadar.default_tools_approval_mode="approve"
-c mcp_servers.daromadar.tool_timeout_sec=600          # client_timeout_ms / 1000 (spec 16 §4.4–4.5)
-c mcp_servers.daromadar.startup_timeout_sec=30        # spec 16 §4.5
```

`required=true` fails the run if the server does not initialise; `default_tools_approval_mode="approve"` is needed
because under `approval_policy="never"` an MCP call that needs approval is denied with "MCP tool call requires
approval, but approval policy is never", and unannotated tools need approval [research: codex Q4a, Q4d]. Spec 16
also annotates every tool explicitly (brief §5). Tool-less turns omit the MCP list.

### 6.2 Environment additions

```
CODEX_HOME=<data>/providers/codex/home
DAROMADAR_MCP_TOKEN=<per-turn token>
```

### 6.3 Instructions, model, effort

No documented `codex exec` flag carries a system prompt. v1 sends `TurnRequest.system_prompt` as a delimited preamble
at the top of the stdin prompt (`<daromadar-instructions>…</daromadar-instructions>` followed by the rendered input).
The keys are `developer_instructions` ("Developer instructions inserted as a `developer` role message",
config.schema.json @0.172.0) and `model_reasoning_effort`; whether they take effect in `exec` is **Probe:** P-CX-09.
Until it passes, the stdin preamble stays, `effort` is ignored for codex and the router records
`effort_applied = false`. When it passes, `system_prompt` goes as `-c developer_instructions=<TOML string>` only if
it carries no secret (argv is visible to same-user processes), otherwise the preamble stays; `effort` is checked
against the pinned model before it is passed as `-c model_reasoning_effort=<value>`.

### 6.4 Input

`<preamble>\n\n<rendered TurnInput>` on stdin, UTF-8, then EOF.

### 6.5 Gate

`codex exec` reports no tool inventory, so the gate is a static pre-flight plus a stream watch:

- Static (self-test, not per turn): `codex --strict-config features list <lockdown -c list>` (no
  `--ignore-user-config`: `features list` accepts only `-c`/`--enable`/`--disable`, and `--ignore-user-config` and
  `--ignore-rules` are `codex exec`-only; `features list` rejects them and exits 2 on 0.172.0, local `--help`).
  `--strict-config` is a top-level `codex` option and goes before the subcommand. It runs with the §6.2 `CODEX_HOME`
  and the process cwd set to a fresh, empty 0700 per-self-test directory under `<data>/run/selftest-<id>/`, removed
  afterwards, and it takes the codex slot and the exclusive profile lock (§4.4 step 1). `features list` loads
  `$CODEX_HOME/config.toml`, so before spawning the self-test asserts (from the §6.1 entry check) that `CODEX_HOME`
  contains no `config.toml` and no `*.config.toml` profile layer; otherwise it fails as `ConfigDrift`. That absence is
  what makes this run equivalent to a turn's `--ignore-user-config`. Parse name, stage and effective boolean for each
  feature. Every feature in the deny set must report disabled, and any feature name not in the certified
  `init_baseline.features` fails the self-test as `ConfigDrift`, so new features after an upgrade get reviewed
  (output format **Probe:** P-CX-03). `features list` reports only `features.*`; the non-feature lockdown keys are
  verified only by the Canary turn and the stream watch.
- Unknown-key rejection (self-test): `codex --strict-config -c daromadar_selftest_unknown_key=1 features list`
  under the same `CODEX_HOME` and cwd must exit non-zero. If P-CX-03 shows that `--strict-config` does not reject
  unknown `-c` keys, that check is dropped and daromadar never relies on `--strict-config` for `-c` keys: the adapter
  instead checks every lockdown and MCP key against a compiled-in allowlist of exact key spellings certified for the
  pinned version, and refuses to spawn (`ConfigDrift`) on any mismatch. The self-test never asserts that a
  misspelled key "produces no error", and `--strict-config` is never probed through a `config.toml` file (turns
  ignore `config.toml`).
- Model catalog and tool mode (self-test and every turn): `features list` does not report tool mode. The model
  catalog's `tool_mode` overrides `features.code_mode` / `features.code_mode_only` (pinned `core/src/tools/mod.rs`
  `requested_tool_mode`). The 0.172.0 bundled catalog sets `tool_mode = "code_mode_only"` for nearly every model,
  `gpt-6.2-sol` and `gpt-6.2-astra` included. That registers native `exec`/`wait` code-mode executors (plus MCP
  resource helpers) that are independent of `features.shell_tool` and emit no exec JSONL item type. Two rules follow.
  First, every codex turn passes `-m <model>`, and `<model>` must be in `init_baseline.models`; `[providers.codex]
  models.default` must be non-empty (validation error otherwise, §11), and a codex `Use` with no model, or with an
  uncertified one, is skipped as `Uncertified` (§12.2). Second, for each certified model the self-test records
  `{slug, tool_mode, apply_patch_tool_type, shell_type, multi_agent_version, catalog_sha256}` from the catalog the
  process will actually use (method **Probe:** P-CX-14) into `init_baseline.models[]`. A model whose effective
  `tool_mode` is `code_mode` or `code_mode_only` is not certifiable, and the self-test fails with code
  `code_mode_active`, unless P-CX-14 shows that a daromadar-owned `-c model_catalog_json=<profile>/catalog.json` with
  `tool_mode` removed takes effect for that model. Until then a codex profile whose only available models use code
  mode stays `uncertified`.
- Refuted P-CX-14 (spec 11 entry PX-9; branch defined in spec 11 §3.8 and §3.10 and recorded in spec 11 "Decisions
  taken"): if no daromadar-owned catalog override takes effect, and no certifiable model without code mode exists for
  the plan, codex ships `uncertified`, and the shipped `routing.toml` template sets `[providers.codex] enabled = false`
  (decision 15). The adapter code, the self-test and the stream watch stay as specified. The self-test keeps failing
  with `code_mode_active`. The router skips codex (`Disabled`, or `Uncertified` if the owner sets `enabled = true`,
  §12.2). Tribunal eligibility skips it too (§13). Spec 11 replaces codex's live M6/M8 rows with these
  uncertified-gate tests. Neither this spec nor spec 11 picks a workaround: the owner is asked at that point (spec 11
  G4). The same branch applies if a later codex version brings code mode back for the certified model.
- Attempt gate: codex reports no inventory, so its `AttemptGate` starts `Open` (§4.6a). The harness only closes it.
- Stream watch (per turn), an allowlist that fails closed (spec 14 decision 18, R-02, SEC-LOCK-04): on every
  `item.started`, `item.updated` and `item.completed`, the item's `type` must be one of

  | allowed item type | condition |
  |---|---|
  | `agent_message` | — |
  | `reasoning` | — |
  | `mcp_tool_call` | `server == "daromadar"` (and never in a tool-less turn, which configures no MCP server) |
  | `todo_list` | plan updates; no host effect |
  | `error` | — |

  Any other item type → §4.6 violation: SIGTERM to the group, `end = ProviderError{LockdownViolation}`, provider
  `uncertified`, audit `provider.lockdown_violation` with `phase = mid_stream` and violation
  `native_item:<type>` (`unexpected_tool:<server>/<tool>` for a foreign MCP server's call). This covers the known native types
  `command_execution`, `file_change`, `web_search` and `collab_tool_call` [research: codex Q6] and also any item
  type the 0.172 JSONL mapper emits that is not allowlisted, a missing `type`, and an item that does not parse. The
  mapper drops item kinds it does not represent (`_ => None`), so a new native tool can be invisible to this watch.
  The §4.5 "unknown → ignored" rule does not apply to codex items; it still applies to unknown top-level event types,
  which carry no item.
- Residual risk, documented in spec 14: a native tool that runs without emitting any item (including item kinds the
  mapper drops), a catalog-selected code-mode executor whose cells emit no JSONL item, and effects that happen
  between the item's emission and the SIGTERM (**Probe:** P-CX-01, P-CX-02, P-CX-14).

### 6.6 Stream mapping

Events from `exec_events.rs` @0.172 (tag `type`) [research: codex Q6]:

| event | ProviderEvent / effect |
|---|---|
| `thread.started{thread_id}` | `VendorSession{vendor_session_id: thread_id}` (usable by `resume`: **Probe:** P-CX-05) |
| `turn.started` | none |
| `item.started` / `item.updated` | `mcp_tool_call` → `ToolCallObserved{server, tool}`; item type outside the §6.5 allowlist → violation |
| `item.completed` `agent_message{text}` | `AssistantMessage`; the last one is `final_text` |
| `item.completed` `reasoning{text}` | `ReasoningSummary` |
| `item.completed` `mcp_tool_call{server,tool,status,error}` | `ToolResultObserved{is_error: error.is_some() or status failed}` |
| `item.completed` `todo_list` | ignored |
| `item.completed` `error{message}` | `Warning{VendorItemError}` |
| `turn.completed{usage}` | terminal success; usage §9.3 |
| `turn.failed{error{message}}` | terminal failure; classify §6.7 |
| `item.completed` of any other type | §6.5 violation |
| `error{message}` | `Warning`; if the process exits without `turn.completed` → classify the last message |

Field names are snake_case in exec and camelCase in app-server; only exec is used [research: codex Q6].

### 6.7 Error classification

`error` and `turn.failed.error` carry only `message: String`; there is no structured code or reset time in exec
[research: codex Q5b]. Classification is by case-insensitive substring tables kept in
`testdata/probes/codex/error_texts.toml` and filled from P-CX-07: `usage_limit` → `QuotaExhausted{resets_at_ms:
parsed if the text carries a reset time, else None}`; `rate_limit` → `QuotaExhausted{window: Unknown}`;
`unauthorized` / login messages → `AuthRequired`; context-window messages → `ContextOverflow`; otherwise
`Unknown`. An unparsed reset time uses the unknown-reset cooldown (§10.3), unless the §6.8 quota probe supplies one.

### 6.8 Optional quota probe (`quota_probe = "app_server"`)

`codex exec` has no rate-limit snapshot [research: codex Q5b]. With `[providers.codex] quota_probe = "app_server"`
(default `"none"`; sheet B5), the harness reads quota state from a short-lived, read-only `codex app-server` session.
Turns never use app-server (brief §1).

- When: after every codex `QuotaExhausted`, and before a codex turn when the stored observation is older than
  `[providers.codex] usage_poll_max_age` (default `"10m"`), after the previous codex process released the slot.
  Only with `auth = "subscription"` (plan limits); `quota_probe = "app_server"` with `auth = "api_key"` is a
  validation error (§11).
- Process: argv `codex app-server --listen stdio:// -c cli_auth_credentials_store="file"` with the codex env of
  §6.2 minus `DAROMADAR_MCP_TOKEN`, cwd = an empty per-probe dir under `<data>/run/`, spawned through
  `ProcessSpawner` while holding the codex slot and the exclusive profile lock (§4.4 step 1). The client sends
  `initialize {clientInfo:{name:"daromadar", version:<crate version>}}` (clientInfo only, no
  `capabilities.experimentalApi`), waits for its result, and checks that `result.codexHome` equals the profile's
  `CODEX_HOME` (otherwise it is a handshake error). It then sends the notification `initialized` and exactly one
  request `account/rateLimits/read` [research: codex Q1a, Q1b], waits ≤ `defaults.kill_grace` for the response with
  the same id, and only then closes stdin and waits ≤ `defaults.kill_grace` before the §4.7 `Kill` ladder. Messages
  carry no `jsonrpc` field and the codec does not require one on input. It sends no thread, turn, login or
  `account/rateLimitResetCredit/consume` request: the probe client's outbound message type is a closed enum with
  exactly `Initialize`, `Initialized` (notification) and `RateLimitsRead`.
- Mapping [research: codex Q5a]: the response `{rateLimits, rateLimitsByLimitId, rateLimitResetCredits}`; for each
  `RateLimitWindow` (`primary`, `secondary`): `windowDurationMins` 300 → `FiveHour`, 10080 → `SevenDay`, other →
  `Unknown`; `usedPercent / 100` → `utilization`; `resetsAt` (Unix seconds) × 1000 → `resets_at_ms`. A non-null
  `rateLimitReachedType` → `RlStatus::Rejected` for every window with `usedPercent ≥ 100` (the `Unknown` window if
  none), otherwise `Allowed`. Source `UsageCommand`.
  Whether a subscription login answers with populated windows, and that no quota is spent: **Probe:** P-CX-13.
- Failure (spawn error, handshake error, timeout, unparsable response) → no observation, `Warning{QuotaProbeFailed}`;
  the error-text path (§6.7) and the cooldown rule stay in force.

## 7. Antigravity adapter (`agy`, certified 1.5.18)

### 7.1 Command

```
agy -p --input-format stream-json --output-format stream-json
  --settings <turn-dir>/agy-settings.json
  --disable-slash-commands
  --sandbox
  --print-timeout <deadline − now, in seconds>s
  [--model <model>] [--effort <low|medium|high|xhigh|max>]
  [--json-schema <turn-dir>/schema.json]
  [--conversation <vendor_session_id>]       # only with [providers.agy] resume = true (sheet B16; P-AG-11)
```

cwd = the turn dir. Flags from local `agy --help` 1.5.18 and [research: agy Q3, Q4b]. `--mode` is not passed: in
1.5.18 its choices are `accept-edits, auto, plan` and `plan` only prepends a prompt prefix [research: agy Q4b]; the
mode is pinned through `agentMode: ""` (Default) in settings instead (§7.3). `--sandbox` confines terminal commands
only and is defence in depth [research: agy Q4b]. Never used: `--dangerously-skip-permissions`, `--override_user_agent_name`,
`--cloud_code_endpoint` (client spoofing under the Terms [research: agy, skeptic gap 6]), `agy acp` (brief §1).
Whether `-p` needs a prompt argument with stream-json input: **Probe:** P-AG-13.

### 7.2 Environment additions

```
HOME=<data>/providers/agy/home        # profile isolation, Probe P-AG-01
AGY_CLI_DISABLE_AUTO_UPDATE=true      [research: agy Q7e]
GEMINI_API_KEY=<from tijori EnvVarSink>  # auth = "api_key" only, together with settings modelProvider (§7.3)
```

`GEMINI_API_KEY` follows the §5.2 `EnvVarSink` rule: the vault's `UseGate` commits `vault.secret_used{sink:
env_var}` before the delivery exists; on `AuditUnavailable` the child is not spawned and the turn fails with the
vault error (`Err(ProviderError{InvalidRequest})`, detail `vault_use_denied:audit_unavailable`), never with a
fallback to the subscription login.

Profile isolation stays **Probe:** P-AG-01 (sheet B5). If it shows that overriding `HOME` breaks the keyring login
(macOS Keychain item `Antigravity CLI` [research: agy Q1c]), agy stays unroutable (`uncertified`) and the owner is
asked at that point, not before, to choose between the owner's real `HOME` with the owner's own agy login (then the
global `~/.gemini/config/mcp_config.json` servers may load and only the hook (§7.3) and the gate (§7.5) keep calls
to other servers out) and `auth = "api_key"`.

### 7.3 Generated per-turn files

`agy-settings.json` (0600):

```json
{
  "agentMode": "",
  "toolPermission": "strict",
  "allowNonWorkspaceAccess": false,
  "useG1Credits": false,
  "permissions": {
    "allow": ["mcp(daromadar/*)"],
    "deny":  ["command(*)", "write_file(*)", "read_url(*)", "execute_url(*)", "unsandboxed(*)"]
  }
}
```

plus `"modelProvider": "gemini"` when `auth = "api_key"` ("Only setting a `GEMINI_API_KEY` environment variable on
its own has no effect" [research: agy Q1c]). Keys from the published settings schema [research: agy Q4a, Q4c, Q1b].
Deny overrides allow ("Deny > Ask > Allow"), so `mcp(*)` is never in `deny`.

`agentMode` is the empty string, the schema's value for default mode ("set "" to always start in default mode");
`"default"` is not in the enum (`""`, `accept-edits`, `auto`, `plan`), and since v1.5.7 an unset mode means Auto
[local: agy 1.5.18 CHANGELOG, settings schema]. `""` is the value the 1.5.18 `/config` writes for the Default mode;
it must be reported as `init.permission_mode == "request-review"`, and any other value fails the init gate
(**Probe:** P-AG-06).

`toolPermission` stays `"strict"` (brief §7) until P-AG-05 answers. The schema says `strict` "asks before every
tool action ... even if an allow rule matches", which headless would soft-deny daromadar's own calls. If P-AG-05
confirms that (expected), the recipe switches to `"toolPermission": "request-review"`: that value asks before write,
bash, web and MCP tools unless an allow rule covers them, so `mcp(daromadar/*)` proceeds and everything else is
soft-denied headless; the expected `init.permission_mode` stays `"request-review"`. The switch is recorded in
`init_baseline.confirmed_flags` like a Claude probe-gated flag. When P-AG-04 confirms eager tools work,
`read_file(*)` is added to `deny`.

`.agents/mcp_config.json` (0600, literal token — env expansion in headers is not documented [research: mcp Q2b]):

```json
{"mcpServers":{"daromadar":{"serverUrl":"http://127.0.0.1:<port>/mcp",
  "headers":{"Authorization":"Bearer <per-turn token>"},"timeoutSeconds":600,
  "tools":{"<tool>":{"eager":true}, "...": {"eager":true}}}}}
```

`timeoutSeconds` = `client_timeout_ms / 1000` (spec 16 §4.4 is normative for this file). Every daromadar tool is
declared `eager`, so it is presented as `mcp_daromadar_<tool>` and no schema-file read or
`call_mcp_tool` indirection is needed [research: agy Q5, skeptic gap 3] (**Probe:** P-AG-03, P-AG-04). Whether the
workspace file in the turn dir is picked up: **Probe:** P-AG-09.

`.agents/hooks.json` (0600) is exactly:

```json
{"daromadar-lockdown":{"PreToolUse":[{"matcher":".*","hooks":[{"type":"command",
  "command":"<absolute path of the running daromadar executable> provider-hook agy-pre-tool-use","timeout":10}]}]}}
```

If the executable path contains a space or a shell metacharacter, the adapter refuses to certify agy
(`ConfigDrift`). `"type":"command"` is the only hook type. `decision` is never a config key: the command prints it.
The matcher matches every tool, and the allow/deny choice is made in Rust, not in the regex (agy matchers are Go RE2
regexes over tool names [research: agy Q4a], and RE2 has no lookahead). The command (hidden subcommand, spec 09)
reads one JSON object from stdin and takes `toolCall.name` and `toolCall.args`. Using a pure function
`daromadar_providers::agy::hook::decide(&[u8]) -> HookDecision` (no I/O, no network, no vault, no DB), it prints
exactly one line:

- `{"decision":"allow"}` when `toolCall.name` matches `^mcp_daromadar_[a-z0-9_]+$`;
- `{"decision":"allow"}` when `toolCall.name == "call_mcp_tool"` and the server-name argument in `toolCall.args`
  equals `"daromadar"` (the argument key is recorded from the P-AG-07 fixture in `init_baseline`; while it is
  unknown, or if the key is absent or not a string, deny);
- otherwise `{"decision":"deny","reason":"disabled by daromadar"}`.

Unparseable stdin, a missing `toolCall.name`, or any internal error prints the deny line. The command always exits
0. Both forms of a daromadar call stay allowed, because the lockdown must keep the lazy `call_mcp_tool` path working
(brief §7; spec 16 §4.4). The step watch (§7.5) stays the backstop for a hook that fails open, and it still requires
every observed `call_mcp_tool` to name `ServerName == "daromadar"`, treating any other server as a §4.6 violation
(**Probe:** P-AG-07). Hooks in `~/.gemini/antigravity-cli/settings.json` are not loaded; workspace
`.agents/hooks.json` is [research: agy, skeptic gap 4].

The model can read files in its workspace by default [research: agy Q4c]; the turn dir holds the per-turn token in
`.agents/mcp_config.json`. The token authorises only this turn attempt against daromadar's own server and is revoked
at turn end; this exposure is recorded in spec 14.

### 7.4 Input

One stdin line `{"event":"user","message":{"content":"<system preamble + rendered TurnInput>"}}` (`text` is the only
block type) [research: agy Q3]; close stdin after `result`. No documented headless flag carries a system prompt, so
the same delimited preamble as codex is used.

### 7.5 Init gate

Evidence: the `init` event (`conversation_id`, `init.cwd`, `init.tools`, `init.permission_mode`, optional `model`,
`agent`) [research: agy Q3]. Pass only if: `init.cwd` is the turn dir; `init.tools` ⊆ `init_baseline.tools`
(content **Probe:** P-AG-03) and contains every `mcp_daromadar_<expected tool>`; `permission_mode` equals the
baseline (expected `request-review`); version recorded per turn equals `certified_version`. On a pass the harness
opens the attempt's gate (§4.6a), which starts `Waiting` for agy as it does for Claude. An `init` whose only fault is
absent expected tools is `ToolTransportFailed`; every other failed check is affirmative (§5.5 rule 2).

Rules 1 to 5 of §5.5 hold for agy with its own event names. Before `init` no model output is accepted: an
`agent_response` or `tool` step, or a `result` with `status: "SUCCESS"`, is a §4.6 violation. So is, while the gate is
`Open`, a second `init` that differs from the first in `conversation_id` or a gate field above (absent expected tools
alone: `ToolTransportFailed`); an equal one is ignored and counted. A `result` with another status before `init`, and an
exit, end with the class of their error (§7.6, §7.7). If the certified agy prints `init` before it gets input, the
harness waits for it, the startup limit counts from the spawn, and a violation is §4.6 rule 1; the other ends of §5.5
rule 2 are then an `Err` of their class, with nothing sent.

Parse path (§7.5 and §7.6): each stream line is `{"event":"step_update","step_update":{...}}`. `step_type`,
`tool_name`, `tool_info`, `text_delta`, `usage`, `state` and `subagent_info` are read from `line.step_update`; a
top-level `step_type` or a missing `step_update` object is a parse failure, and so a §4.6 violation (shape
confirmed by **Probe:** P-AG-17).

During the turn, every `step_update` is checked against a `step_type` allowlist that fails closed:

| allowed `step_type` | condition |
|---|---|
| `user_input` | — |
| `agent_response` | — |
| `checkpoint` | — |
| `tool` | `tool_name` is `mcp_daromadar_*`, or `call_mcp_tool` naming `ServerName == "daromadar"` (§7.3) |

A `tool` step naming any other tool is recorded as `NativeToolDenied{source: Hook}` if the hook denied it (no result
follows) and as a §4.6 violation if it ran. A `step_update` whose payload carries a non-null `subagent_info` field
is a §4.6 violation whatever its `step_type` (an allowlisted one included), because a subagent can use native tools
and its steps are not guaranteed to reach this watch; `step_type:"subagent_info"` is a violation too. So is any
`step_type` not in the table, a missing `step_type`, and a step that does not parse. Violation handling is §4.6 (SIGTERM, `uncertified`, audit
`provider.lockdown_violation` with `phase = mid_stream`).

### 7.6 Stream and stderr mapping

| event | ProviderEvent / effect |
|---|---|
| `init` | `Init`, `VendorSession{conversation_id}`; gate §7.5 |
| `step_update` `step_type:"user_input"` | input acknowledged |
| `step_update` `step_type:"agent_response"` (`text_delta`) | `AssistantDelta`; `state:"DONE"` → `AssistantMessage` |
| `step_update` `step_type:"tool"` (`tool_name`, `tool_info`) | `ToolCallObserved` / `ToolResultObserved`; foreign tools per §7.5 |
| `step_update` with `usage` | `UsageProgress` |
| `step_update` `step_type:"checkpoint"` | ignored |
| `step_update` with `subagent_info` present, or any `step_type` not in §7.5 | §7.5 violation |
| line without a `step_update` object, or with top-level step fields | parse failure → §7.5 violation |
| `result` | terminal: `status`, `response` → `final_text`, `error`, `usage`, `num_turns`, `duration_seconds`, `structured_output`, `finished_reason` |

`result.status`: `SUCCESS` → `Completed`; `ERROR` → classify `error` (§7.7); `CANCELED` / `INTERRUPTED` →
`Interrupted`; `INVALID` → `ProtocolError`; `WAITING` / `RUNNING` as terminal → `ProtocolError`
[research: agy Q3]. `finished_reason: print_timeout` → `Timeout`.

stderr: headless soft-denies "exit `0`, and print a notice to `stderr` naming the tool and how to allow it"
[research: agy Q3b]. Each notice → `NativeToolDenied{source: Stderr}`; a soft-deny that names a daromadar tool means
the configuration is wrong → `end = ProviderError{ConfigDrift}` and provider → `uncertified`. Notice format:
**Probe:** P-AG-08. `authentication required` → `AuthRequired`; `secret keyring is locked` → `KeyringLocked`
[research: agy Q1c].

### 7.7 Quota

Quota is signalled by `status:"ERROR"` plus the `error` string; weekly-quota and spend-cap errors stop the turn
immediately, while model-API wait requests of up to about 4 minutes are retried inside the CLI [research: agy Q6].
Match table in `testdata/probes/agy/error_texts.toml` (seeded with `RESOURCE_EXHAUSTED` from a staff-flagged forum
post [research: agy Q6], completed by P-AG-10) → `QuotaExhausted`. Reset times: `agy -p "/usage"
--output-format json` prints quota "without starting an agent turn, spending quota or leaving a conversation
behind", with UTC timestamps [research: agy Q6] (JSON shape **Probe:** P-AG-10). It is run after every
`QuotaExhausted` and before a turn when the stored observation is older than `[providers.agy] usage_poll_max_age`
(default `"10m"`); it is an agy process and takes the agy slot (§4.4 step 1). On the API-key path `/usage` exits with code 2 [research: agy, skeptic gap 7]; then reset times come only
from the cooldown rule (§10.3).

## 8. API providers

### 8.1 In-process tool loop (both kinds)

```
messages = render(TurnInput::Replay)                      // §8.1a; API providers always replay (stateless)
for i in 1..=max_model_requests:
    resp = http.send(build_request(system_prompt, messages, tools, model, effort, max_output_tokens, stream=true))
                                                          // raced against turn_cancel and the deadline (below)
    stream → AssistantDelta events; collect text + tool calls (vendor id, name, raw arguments) in received order;
             usage of THIS response → turn usage += (per-request counts may be summed: each response reports its
             own request, not a running total)
    if HTTP 429 / rate-limit error → §10.2; if 5xx / overloaded → retry ≤ 2 with backoff 2 s, 8 s, then Overloaded
    if StreamAborted and no tool call parsed from this response → same retry path as 5xx; else ProtocolError
    if HTTP 3xx (never followed, spec 06 §7.4) → end = ProviderError{ProtocolError}, detail "unexpected redirect"
    if no tool calls → end = Completed, final_text = text; break
    append assistant turn to messages: one assistant message holding, in received order, the response's text and
        every tool call with msg_id(i, k, call) (below), name and raw arguments (Anthropic: content blocks `text` +
        `tool_use{id,name,input}` exactly as streamed but for an unusable id; OpenAI-compatible: `{role:"assistant",
        content: text|null, tool_calls:[{id, type:"function", function:{name, arguments:<raw string>}}]}`)
    record InputItem::AssistantText, then one InputItem::ToolCall{call_id: msg_id(i, k, call), ..} per call, into
        receipt.transcript_items
    results = []
    // ToolExposure::InProcess { dispatcher, binding, .. }
    for (k, call) in tool_calls (in model order, sequentially; k from 1):
        if call.args is not valid JSON → r = is_error result "arguments were not valid JSON"; no dispatch
        elif call.args is not a JSON object → r = is_error result "arguments must be a JSON object"; no dispatch
        else r = dispatcher.dispatch(DispatchRequest{binding: binding.clone(), tool: call.name,
                                arguments: call.args, vendor_call_id: Some(scoped_id(i, k, call)),  // below
                                origin: CallOrigin::Api, progress: None, cancel: turn_cancel.child()})
        results.push((msg_id(i, k, call), r))             // r.text, r.images, r.is_error
        record InputItem::ToolResult{call_id: msg_id(i, k, call), ..} into receipt.transcript_items
        match (r.turn_effect, r.status):
            (Some(PausedForApproval{..}), _) | (_, PendingApproval) → end = StoppedByTool{PendingApproval}
            (Some(AskedUser{..}), _) | (_, QuestionSent)            → end = StoppedByTool{AskedUser}
            (_, Paused) | (_, VaultSealed)                          → end = StoppedByTool{Paused}
        if control.borrow().paused or .asked_user → end = StoppedByTool{Paused} unless already set (§4.9)
    append results to messages:
        anthropic_messages → ONE user message with one tool_result block per call {tool_use_id, content, is_error},
                             in the order of the assistant's tool_use blocks
        openai_chat        → one {role:"tool", tool_call_id, content: r.text} message per call, in the order of
                             the assistant's tool_calls, immediately after that assistant message
    if end set → break (no further model request after a pause; brief §6.1 step 7)
if loop exhausted → end = ProviderError{InvalidRequest} with detail "max_model_requests reached"
```

Every call in an assistant turn gets exactly one result, and no message may come between an assistant turn and
its results. A call whose arguments were not valid JSON or not an object still appears in the assistant turn, with
its `msg_id`, and still gets an `is_error` result. Two calls of one response with one id keep both results, in order.
The loop records `InputItem::AssistantText` / `ToolCall` / `ToolResult`
in the same order in `TurnReceipt.transcript_items`, so a later Replay renders the same messages (§8.1a).

Call ids. An id names a call only within the response that holds it: an OpenAI-compatible backend may use the same ids
(`call_0`) again in its next response. So the id that the dispatcher dedupes by carries the model request. `i` and `k`
are the loop's counters, both from 1:

| `call.id` in the response | `vendor_call_id` (`scoped_id`) | id in the messages and `transcript_items` (`msg_id`) |
|---|---|---|
| 1..=128 bytes of printable ASCII (`0x21..=0x7E`) | `r{i}:{id}` | `id`, unchanged |
| absent, empty, longer, or with another byte | `r{i}#{k}` | `r{i}-{k}`, or the first unused of `r{i}-{k}-2`, `r{i}-{k}-3`, … |

A replacement `msg_id` is chosen when the whole response was read, and it is never an id that a call of that response
carries. The separators of `scoped_id` differ, so its two forms never collide, and both fit spec 13's column. A repeated HTTP request (5xx or
`StreamAborted` above) keeps its `i`: no call of the failed response was dispatched. The same id twice in one response
is a duplicate delivery (spec 12 §6.2): one execution for equal tool and arguments, else `ERROR conflict`. In two
responses it is two calls, each with its own row and policy evaluation. The loop reads each response once and never
delivers a call again by itself, so nothing is lost by the narrower scope (spec 14 INV-09).

Cancellation: each `http.send` and each read from its body stream is raced against `turn_cancel` and the turn
deadline. The attempt's gate starts `Open` for API providers (§4.6a); closed before the first request → no request
(§4.4 closed-gate rule). On cancel, the provider closes it, drops the
body stream (aborting the HTTP/2 stream or closing the connection), dispatches nothing further and ends the turn
`Interrupted` (owner cancel) or `ProviderError{Timeout}` (deadline). A body larger than
`ModelHttpRequest.max_response_bytes` ends the turn `ProviderError{ProtocolError}` with detail "response too large".

Remaining calls of a batch after a pausing result are still dispatched (the dispatcher answers PAUSED without
executing, brief §6.1 step 4) so every vendor call id gets a result in the transcript. Tool results are already
scrubbed and untrusted-wrapped by the dispatcher. `r.text` always describes any images (spec 16 text mirror), so a
text-only backend sends `r.text` alone. Owner cancel and the turn deadline cancel `turn_cancel`, which in-flight
dispatches observe (spec 16 §8). API keys never pass through this crate: requests carry
`AuthInjection { handle, scheme }` and the egress client injects the value for the pinned origin (spec 04 §10–§11,
spec 06 §7.3). The key is a tijori secret pinned to the provider's API origin: kind `ApiKeyHeader { header:
"x-api-key" }` for `anthropic_messages`, `BearerToken` for `openai_chat` (spec 04 §8.1). `ModelHttpError::VaultSealed`
on the first request → `Err(ProviderError{VaultSealed})` (the run waits `waiting_unseal`, spec 12); `PinMismatch`,
`Policy` and `ApprovalRequired` → `ProviderError{InvalidRequest}` with the code in `detail`. Every
`ModelHttpRequest` of a turn carries `run = Some(RunAttemptRef{run_id, turn_id, attempt})` from the `TurnRequest`.

### 8.1a Rendering InputItems

`render(TurnInput::Replay)` turns `InputItem`s into vendor messages with the same grouping as the live loop:

- `UserText` → one user message (consecutive `UserText` items are separate messages, in order).
- Consecutive `AssistantText` followed by `ToolCall` items form one assistant message (Anthropic: `text` blocks then
  `tool_use{id, name, input}` blocks; OpenAI-compatible: `content` = the text or null, `tool_calls` with
  `function.arguments` = `raw_arguments` when present, else the canonical JSON of `arguments`).
- The `ToolResult` items that follow are grouped per §8.1: Anthropic → one user message with one `tool_result` block
  per call, in the order of the preceding `tool_use` blocks; OpenAI-compatible → one `{role:"tool", tool_call_id,
  content}` message per call, in the order of the preceding `tool_calls`.
- Calls and results are matched within one assistant message and its results only, by id, equal ids by their order.
  A `ToolResult` without a matching `ToolCall` there, or a `ToolCall` without a result, makes `render()` fail →
  `end = ProviderError{ProtocolError}` before any request is sent.

Rendering is a pure function; the same items always give byte-identical request bodies.

### 8.2 `api:anthropic` (Anthropic Messages)

Wire details below are not in the research files and are all **Probe:** P-API-01: `POST <base_url>/v1/messages`
(default base `https://api.anthropic.com`); headers `anthropic-version` and the API key header `x-api-key`
(injected); body `{model, max_tokens, system, messages:[{role, content:[blocks]}], tools:[{name, description,
input_schema}], stream:true}`; tool calls arrive as `tool_use` blocks (`id`, `name`, `input`), results go back as a
`user` message with `tool_result` blocks (`tool_use_id`, `content`, `is_error`); SSE events `message_start`,
`content_block_start`, `content_block_delta` (`text_delta`, `input_json_delta`), `content_block_stop`,
`message_delta` (`stop_reason`, `usage.output_tokens`), `message_stop`; usage `input_tokens`, `output_tokens`,
`cache_creation_input_tokens`, `cache_read_input_tokens`; `stop_reason` `end_turn` / `tool_use` / `max_tokens`;
rate limiting by HTTP 429 with `retry-after`; overload by 529. Optional prompt caching (`prompt_caching = true`):
system prompt and tool list marked cacheable (**Probe:** P-API-01).

### 8.3 `api:<name>` OpenAI-compatible Chat Completions (OpenAI, Ollama, Gemini compatible endpoint)

Wire details are **Probe:** P-API-02..04: `POST <base_url>/chat/completions` with `Authorization: Bearer` (injected;
omitted for a keyless local Ollama); body `{model, messages:[{role: system|user|assistant|tool, ...}],
tools:[{type:"function", function:{name, description, parameters}}], stream:true,
stream_options:{include_usage:true}}`; tool calls in `choices[0].delta.tool_calls[{index, id, function{name,
arguments}}]` (arguments streamed as string fragments, concatenated per `index`, parsed as JSON at the end; invalid
JSON → the call is answered with an `is_error` result "arguments were not valid JSON" without dispatch); results as
`{role:"tool", tool_call_id, content}` (text only: `ToolResult.text`, which already describes any image, since
text-only tool messages are assumed); `finish_reason` `stop` / `tool_calls` / `length`; final usage
chunk `prompt_tokens`, `completion_tokens`, `total_tokens`, `prompt_tokens_details.cached_tokens`,
`completion_tokens_details.reasoning_tokens`. Defaults by `flavor`: `openai` base `https://api.openai.com/v1`,
`ollama` base `http://127.0.0.1:11434/v1` (reachable only with the operator allowlist entry of §3.3), `gemini` base
`https://generativelanguage.googleapis.com/v1beta/openai` (all **Probe**). Gemini's endpoint may accept only a subset of JSON Schema in tool parameters; the adapter strips
keywords listed in `[providers."api:<name>"].schema_strip` before sending (**Probe:** P-API-04).

## 9. Usage normalisation

### 9.1 Type (`daromadar_types::usage`)

There is one usage type in the workspace, `daromadar_types::usage::Usage` (name owned by spec 00 §15.3; declaration
and helpers in spec 08 §13.3). It lives in `daromadar-types::usage` so that this crate, policy (spec 07 budgets),
otel (spec 08) and store-pg (spec 13 `turns` columns) share it without extra DAG edges. This spec owns the
per-vendor conversion into it (§9.2). Field names follow the GenAI semantic-convention names of brief §10
(`cache_read_input_tokens`, `cache_write_input_tokens`, `reasoning_output_tokens`); spec 08's `normalise` / `delta`
helpers and `CacheAccounting` / `ReasoningAccounting` are free functions over this type, and spec 07 derives
`uncached_input = input_tokens − cache_read_input_tokens − cache_write_input_tokens` from it. The block below
restates spec 08 §13.3 for the fields this crate fills; spec 08 is normative where they differ.

```rust
// daromadar_types::usage (declared there, spec 08 §13.3)
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UsageSource { Reported, Derived, #[default] Unavailable }

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct UsageField { pub value: Option<u64>, pub source: UsageSource } // value None ⇔ source Unavailable

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Usage {
    pub input_tokens: UsageField,              // INCLUSIVE of cache reads and cache writes
    pub cache_read_input_tokens: UsageField,   // cache reads (subset of input_tokens)
    pub cache_write_input_tokens: UsageField,  // cache writes (subset of input_tokens)
    pub output_tokens: UsageField,             // INCLUSIVE of reasoning, always (ReasoningAccounting in normalise)
    pub reasoning_output_tokens: UsageField,   // subset of output_tokens; Unavailable when the vendor reports none
    pub total_tokens: UsageField,
    pub cost_estimate_usd_micros: UsageField,  // list-price estimate, never billing
    pub context_window: UsageField,
    pub raw: serde_json::Value,                // the vendor's own usage object(s), verbatim, for recomputation
}
// daromadar_providers
pub struct UsageSnapshot { pub provider: ProviderId, pub vendor_session_id: String,
                           pub raw: daromadar_types::RawUsage /* spec 08 §13.3, includes cost_usd_micros */ }
/// Declared per vendor and per field in §9.2.
pub enum UsageScope { PerTurn, PerProcess, CumulativeSession }
```

Normalised semantics: `input_tokens` and `output_tokens` are both inclusive. Each adapter maps the vendor's wire
fields into spec 08's `RawUsage` and calls `normalise(raw, CacheAccounting, ReasoningAccounting, source)` with the
accounting pair declared per vendor in §9.2; an adapter never adds reasoning to output itself. Per-vendor mapping is
a pure function with a unit test per fixture. Where a vendor's inclusion semantics are not verified, the mapping is
marked in code (`#[doc = "Probe: P-USAGE-n"]`) and the raw object is always kept, so totals can be recomputed after
step P.

### 9.2 Per-vendor rules

| field | claude (`result`) | codex (`turn.completed.usage`) | agy (`result.usage`) | anthropic API | openai-compatible |
|---|---|---|---|---|---|
| input | Σ over `modelUsage[m]` of `inputTokens + cacheReadInputTokens + cacheCreationInputTokens` (`inputTokens` excludes the cache counts: P-CL-14, 2026-11-30) | `input_tokens` (inclusive of `cached_input_tokens`: **Probe** P-CX-06) | `input_tokens` (+cache: **Probe** P-AG-11) | `input_tokens + cache_read + cache_creation` (P-API-01) | `prompt_tokens` |
| cache read | Σ `cacheReadInputTokens` | `cached_input_tokens` | `cache_read_tokens` | `cache_read_input_tokens` | `prompt_tokens_details.cached_tokens` |
| cache write | Σ `cacheCreationInputTokens` | `cache_write_input_tokens` | Unavailable | `cache_creation_input_tokens` | Unavailable |
| output | Σ `outputTokens` | `output_tokens` | `output_tokens` | `usage.output_tokens` (message_delta) | `completion_tokens` |
| reasoning | Σ `thinkingTokens` (2.1.332, P-CL-14; the research record had no such field [research: claude Q2b]); Unavailable when no model has the field | `reasoning_output_tokens` | `thinking_tokens` | Unavailable | `completion_tokens_details.reasoning_tokens` |
| total | Derived (input + output) | Derived | `total_tokens` | Derived | `total_tokens` |
| cost estimate | `total_cost_usd` (client-side estimate [research: claude Q2b]) | Derived from optional user price table, else Unavailable | same | same | same |
| context window | `modelUsage[m].contextWindow` | Unavailable | Unavailable | Unavailable | Unavailable |
| `UsageScope` (per field) | the token counts of `modelUsage` (`inputTokens`, `outputTokens`, `thinkingTokens`, `cacheReadInputTokens`, `cacheCreationInputTokens`) and `total_cost_usd` `CumulativeSession` (P-CL-05 confirmed on 2.1.332, 2026-11-30, two resumes of one session [research: claude Q5a]); `contextWindow` and `maxOutputTokens` are limits, equal in every result, and never differenced | all fields `PerTurn` (**Probe** P-CX-06; the pinned 0.172 producer copies the thread's total token usage, so a fresh `exec` thread = this turn, and if P-CX-06 confirms the total is thread-cumulative across `resume`, codex becomes `CumulativeSession` and rule 2 applies against the stored same-thread snapshot) | all fields `CumulativeSession` [research: agy Q3] | `PerTurn` (per response, summed) | `PerTurn` (per response, summed) |
| `normalise` accounting | `InputExcludesCache`, `OutputIncludesReasoning` (P-CL-14: `outputTokens` includes `thinkingTokens`, two turns with thinking, 2026-11-30 and 2026-12-01) | `InputIncludesCache`, `OutputIncludesReasoning` (both **Probe** P-CX-06) | both decided from `total_tokens` (**Probe** P-AG-11) | `InputExcludesCache`, `OutputIncludesReasoning` (P-API-01) | `InputIncludesCache`, `OutputIncludesReasoning` (P-API-02..04) |

Rules:

1. Accounting comes only from the terminal event (claude `result`, codex `turn.completed`, agy `result`) or, for API
   providers, from each response's final usage. Claude per-assistant-message `output_tokens` is a `message_start`
   placeholder and is never used for accounting [research: claude Q2b] (P-CL-14: 9 and 19 against 165 in the
   result). Claude's `result.usage` is not used either: after a refusal fallback it was not the sum of `modelUsage`
   (PC-9, 2026-11-30, one recording); `modelUsage` covers every model of the turn.
2. A `CumulativeSession` field is never summed. When `TurnRequest.session` is `Resume` and `prior_usage_snapshot`
   is `Some` with the same `provider` and `vendor_session_id`, the per-turn value = `delta(current, prior.raw)` field
   by field (cost included), source `Derived`. If `session` is `Fresh`, the current value is the turn value, source
   `Reported`. If `session` is `Resume` but the snapshot is `None` or names another session, or any field
   decreased, the current value is taken as the turn value, source `Derived`, and `Warning{UsageCounterReset}` is
   emitted. That is an over-count, never an under-count. A `PerProcess` or `PerTurn` field is never differenced. The
   harness fills `TurnReceipt.usage_snapshot` (and `VendorSessionRef.usage_snapshot`) with the current
   cumulative raw counters when any field of the provider is `CumulativeSession`, except in the cases of rules 3 and 4,
   which give no snapshot.
3. Claude with no `result` (SIGTERM, crash): input/cache fields = Σ over distinct `message.id` of assistant
   `message.usage` input and cache counts (each is one API request), source `Derived`; output, reasoning and cost
   `Unavailable`. These values are the turn's own, not cumulative: they are never differenced and give no
   `usage_snapshot` (with `CumulativeSession` a difference against the prior snapshot would under-count). After a
   refusal marker (§5.6) they are only a lower bound, because the refused requests and their retry gave no assistant
   line (PC-9, 2026-11-30: the visible messages sum to 34 input and 17 516 cache-write tokens, `modelUsage` to 98 and
   50 364; PC-2, PC-4 and PC-13 alike). Codex/agy without a terminal event: all `Unavailable`.
4. An error result (`is_error`, whatever its subtype) may carry zeroed usage [research: claude Q5b], an empty
   `modelUsage` and `total_cost_usd: 0`: all 8 limit, logged-out and missing-session results of 2026-12-01 did. Zero
   values and an empty `modelUsage` in an error result are stored as `Unavailable`, not `Reported(0)`, and give no
   `usage_snapshot`. An error result may also carry real usage (the SIGINT result of PC-10 did); non-zero values are
   kept. Such a turn's usage is then unknown, so spec 07 §12.4 charges its reservation (fail closed).
4b. A codex `turn.completed.usage` whose fields are all 0 is stored as `Unavailable`, not `Reported(0)`, because the
   producer defaults to zeros when no usage update arrived.
5. A field the vendor does not have is `Unavailable` (NULL in PostgreSQL and ClickHouse, spec 08, spec 13), never 0.
6. Optional per-provider price table (`[providers.<id>.price]`, USD per million tokens, entered by the owner) yields a
   `Derived` cost estimate; daromadar ships no prices.
7. Costs are integer micro-dollars (`cost_estimate_usd_micros`). A vendor cost given as a decimal number of dollars
   (claude `total_cost_usd`) and a price-table estimate are converted to micros by rounding half to even at the sixth
   decimal place. Rule 2's resume delta is taken on the micros (current micros minus prior micros), never on the
   decimals, so the deltas of a session add up exactly to its cumulative cost.

## 10. Rate limits and quota state

### 10.1 Model

```rust
pub enum QuotaWindow { FiveHour, SevenDay, SevenDayModel(String), Overage, Api, Unknown }
pub enum ProviderState { Available, Warning, Exhausted, Backoff, AuthRequired, Uncertified, Disabled }

pub struct RateLimitObservation {
    pub window: QuotaWindow,
    pub status: RlStatus,                 // Allowed | AllowedWarning | Rejected | Hint
    pub utilization: Option<f64>,         // normalised 0.0..=1.0
    pub resets_at_ms: Option<EpochMs>,
    pub source: RlSource,                 // RateLimitEvent | ErrorText | UsageCommand | HttpHeaders | CooldownDefault
    pub observed_at_ms: EpochMs,
}
```

`daromadar.provider_status` (DDL in spec 13 §6.2; per installation, no `workspace_id`, §3.3) holds one row per
`(provider_id, quota_window)`; the column is `quota_window` because `window` is an SQL keyword:

| column | type | meaning |
|---|---|---|
| `provider_id` | text NOT NULL, FK `provider_profiles` | PK part 1 |
| `quota_window` | text NOT NULL | PK part 2: `five_hour`, `seven_day`, `seven_day_model:<name>`, `overage`, `api`, `unknown` (`QuotaWindow` snake_case), or `provider` for state that is not per window (auth, certification, disabled, backoff) |
| `state` | text NOT NULL CHECK in (`available`, `warning`, `exhausted`, `backoff`, `auth_required`, `uncertified`, `disabled`) | `ProviderState` snake_case; spec 08 `provider.status_changed` `from`/`to` use the same strings |
| `utilization` | double precision NULL, 0.0–1.0 | `f64`, as `RateLimitObservation.utilization` |
| `resets_at_ms` | bigint NULL; NOT NULL when `state = exhausted` | |
| `backoff_until_ms` | bigint NULL; NOT NULL when `state = backoff` | |
| `consecutive_failures` | integer NOT NULL DEFAULT 0 | transient failures in a row |
| `cooldown_step` | integer NOT NULL DEFAULT 0 | unknown-reset cooldown exponent |
| `source` | text NULL | `RlSource` snake_case (`rate_limit_event`, `error_text`, `usage_command`, `http_headers`, `cooldown_default`); NULL for changes that do not come from a vendor signal (auth, certification, disable, backoff), in particular every `provider` row |
| `last_error_class` | text NULL | `ProviderErrorClass` snake_case |
| `observed_at_ms` | bigint NOT NULL | |
| `detail` | jsonb NULL | scrubbed; no prompt text, no stderr text |

`ProviderStatusRow` (used by `ProviderStateStore::load_status` and `decide`, §12.2) has one field per column, with
the column names:

```rust
pub enum StatusWindow { Window(QuotaWindow), Provider }   // column quota_window; Provider = "provider"
pub struct ProviderStatusRow {
    pub provider_id: ProviderId,
    pub quota_window: StatusWindow,
    pub state: ProviderState,
    pub utilization: Option<f64>,
    pub resets_at_ms: Option<EpochMs>,
    pub backoff_until_ms: Option<EpochMs>,
    pub consecutive_failures: u32,
    pub cooldown_step: u32,
    pub source: Option<RlSource>,
    pub last_error_class: Option<ProviderErrorClass>,
    pub observed_at_ms: EpochMs,
    pub detail: Option<serde_json::Value>,
}
```

Expiry is lazy and uses `now` from the request: a row with `state = Exhausted` and `resets_at_ms ≤ now`, or with
`state = Backoff` and `backoff_until_ms ≤ now`, reads as `Available` (no timer needed). The next status event for
that row writes it back. A Backoff row read as Available keeps its `consecutive_failures`, so the next transient
error continues the §10.3 exponent. A row's `utilization` is *active* only while `resets_at_ms > now`, or, when
`resets_at_ms` is NULL, while `observed_at_ms + defaults.max_unknown_reset_cooldown > now`. An inactive utilization
is ignored by §10.4 and §12.2. The provider's effective state is the worst row after lazy expiry (order: `Disabled` >
`Uncertified` > `AuthRequired` > `Exhausted` > `Backoff` > `Warning` > `Available`). Its *blocked-until* time is the
maximum `resets_at_ms` over its unexpired Exhausted rows and its unexpired `backoff_until_ms`. That is the earliest
moment when none of those rows still blocks it.

### 10.2 Signals per provider

- Claude: `rate_limit_event.rate_limit_info{status: allowed|allowed_warning|rejected, resetsAt?, utilization?,
  rateLimitType?, unifiedWindows?, overageStatus?, overageDisabledReason?, isUsingOverage?, overageEnabled?,
  errorCode?}`. The wire names, the unit of `resetsAt` and the range of `utilization` were measured on 2.1.332
  (P-CL-04: 24 events of one account, 2026-11-30 and 2026-12-01, Fable 5.1 and Sonnet 5.5); `errorCode` and the
  Python SDK's window list `five_hour, seven_day, seven_day_opus, seven_day_sonnet, overage` are from [research: claude
  Q2c] and were not seen. `unifiedWindows` maps a window name to `{utilization, resetsAt, status,
  surpassedThreshold?}`. One event gives one observation per entry of `unifiedWindows` and one for `rateLimitType`
  from the top-level fields. For the same window the worse status wins (an `allowed_warning` event had `allowed` in
  its entry), and the entry supplies a utilization or reset time that the top level lacks (only the 5
  `allowed_warning` events had a top-level `utilization`, and only they had `overageEnabled`). A window name maps as
  a whole: `five_hour` → `FiveHour`, `seven_day` → `SevenDay`, `overage` → `Overage`, `seven_day_<x>` →
  `SevenDayModel(<x>)` when `<x>` matches spec 13's `quota_window` CHECK (`[A-Za-z0-9._-]{1,64}`), anything else or no
  name → `Unknown` (such names share the `unknown` row, and the worst status wins). `<x>` is the vendor's label, not a
  model id: `seven_day_overage_included` (in all 19 events with Fable 5.1, in none of the 5 with Sonnet 5.5) is
  `SevenDayModel("overage_included")`, not `Overage`. `resetsAt` is epoch seconds (a value ≥ 10^11 is still read as
  ms); `utilization` is 0..1, also as a JSON integer (`1`; a value > 1.0 is still read as a percentage). Only `status`
  and an entry's `status` are window states: `overageStatus` was `rejected` in all 24 events, the allowed ones included,
  and is never read as a rejection. `rejected` → `Exhausted{window}`. A window named exactly `overage` (as
  `rateLimitType` or as an entry of `unifiedWindows`), `isUsingOverage: true` (neither seen) or `errorCode:
  credits_required` is treated as `Exhausted` unless `allow_overage = true` (default false) — daromadar never spends
  paid overage silently. Confirmation signals: `system/api_retry` category `rate_limit`, assistant `error:"rate_limit"`,
  result `api_error_status == 429`. A limit that was reached before the turn's first answer ended the turn at once
  (6 of 6 on 2026-12-01, one weekly limit of one account: a `rejected` event, an `assistant` line of the CLI's own with
  `error: "rate_limit"`, a `result` with subtype `success`, `is_error: true` and `api_error_status: 429`, exit 1, 0.5 to
  0.8 s after the prompt; no wait). A limit reached in the middle of a turn was not seen (P-CL-07, `not-run`: it
  cannot be provoked; it is re-checked when it is first seen). Both outcomes are covered: an immediate error result
  ends the turn as above, and a CLI that waits is ended by the idle timeout (§4.8) as `Timeout`, with the row set to
  `Exhausted` by a `rejected` event if one came.
  A `SevenDayModel` row blocks the whole `claude` provider until its reset, like every other row (§10.1, §12.2),
  although another model of the same plan may still answer (Sonnet 5.5 did on 2026-12-01 while the Fable window was
  full). That is safe and only under-uses the plan; routing other models around such a row is a later option
  (decision 69).
- Codex: error text (§6.7); no utilization from exec (no rate-limit snapshot [research: codex Q5b]). With
  `quota_probe = "app_server"`, windows, utilization and reset times come from the read-only probe (§6.8).
- agy: error text + `/usage` (§7.7); `useG1Credits: false` keeps paid AI credits off [research: agy Q1b].
- API: HTTP 429 with `retry-after` (seconds) and vendor rate-limit headers (P-API-01/02) → `Exhausted{window: Api,
  resets_at = now + retry_after}`; `retry-after ≤ 60` is retried inside the turn once instead.

### 10.3 State machine (per row; `now` from the injected clock)

| state \ event | RL allowed | RL warning(u) | RL rejected(t?) | quota error text(t?) | turn ok | transient error | auth failure | gate/self-test fail | self-test pass | login ok | config off/on |
|---|---|---|---|---|---|---|---|---|---|---|---|
| Available | Available | Warning | Exhausted | Exhausted | Available | Backoff | AuthRequired | Uncertified | Available | Available | Disabled / – |
| Warning | Available | Warning | Exhausted | Exhausted | Warning | Backoff | AuthRequired | Uncertified | Warning | Warning | Disabled / – |
| Exhausted | Available | Warning | Exhausted (t updated) | Exhausted | Available | Exhausted | AuthRequired | Uncertified | Exhausted | Exhausted | Disabled / – |
| Backoff | Available | Warning | Exhausted | Exhausted | Available (failures=0) | Backoff (failures+1) | AuthRequired | Uncertified | Backoff | Backoff | Disabled / – |
| AuthRequired | – | – | – | – | Available | AuthRequired | AuthRequired | Uncertified | AuthRequired | Available | Disabled / – |
| Uncertified | – | – | – | – | – | – | Uncertified | Uncertified | Available | Uncertified | Disabled / – |
| Disabled | – | – | – | – | – | – | – | – | – | – | – / Uncertified until self-test |

Only a passed self-test ends `Uncertified`, for a CLI provider a passed canary; no login or auth event does. While the
`provider` row is `uncertified` with `last_error_class = lockdown_violation`, every event except another lockdown
violation or a finished canary leaves its `last_error_class` and `observed_at_ms` unchanged (auth failures,
`ConfigDrift`, `VersionUncertified`, a `Static` run and config off/on included), so the canary stays due (§4.10).
Another lockdown violation keeps the state and the class and moves only `observed_at_ms`, to the time it is recorded, so
a canary that failed before that violation is due again (§4.10 (c)); the recovery path `abandon_turn` does the same
(spec 13 §12). A canary that fails without a violation leaves `last_error_class`, so the next one is still strict; one
that fails with `AuthRequired` or `KeyringLocked` leaves both. `apply` and `MemProviderStateStore` both do this.
`config on` leaves the row `uncertified` until a self-test passes, and makes a canary due (§4.10 (d), or (c) after a
violation). The login state of a provider is `provider_profiles.login_status` (§4.10), whatever its row says: an auth
failure of a CLI provider also sets it to `logged_out` (`keyring_locked` for `KeyringLocked`), and a login or a status
refresh (§14.4; one also follows a turn that ends well while the field says otherwise) sets what the vendor reports.
§12.2 reads both, so an `Uncertified` provider that logged out needs a login and a passed self-test.

`t?` missing → unknown-reset cooldown: `resets_at = now + min(base × 2^cooldown_step, cap)`, base
`defaults.unknown_reset_cooldown` (default `"15m"`), cap `defaults.max_unknown_reset_cooldown` (default `"4h"`);
`cooldown_step` increments on each consecutive unknown-reset exhaustion and resets on a successful turn. Backoff for
transient errors: `backoff_until = now + 2 000 × 2^failures` ms, cap 300 000. This is the only transient retry and
backoff policy: spec 12 retries a provider error only through §12.3 and has no retry keys of its own. Every
transition writes an audit event `provider.status_changed` (sys scope; its `window` field carries the row's
`quota_window`, including `provider`) and an outbox row (spec 08). A transition is a change of the row's `state`; a
write that changes only other columns (such as another violation's `observed_at_ms` above) is not one and writes
neither.

### 10.4 Reserve utilization

`reserve_utilization` (0.0–1.0, subscription providers) keeps headroom for the owner's own interactive use of the
same plan: `claude -p` shares the five-hour and weekly windows with interactive use [research: claude Q7d]. A
provider whose active utilization (§10.1) on any window ≥ `reserve_utilization` is skipped for unattended runs
(`Scheduled`, `Followup`; the same set as spec 07's `Ctx.unattended`). Interactive daromadar runs may use it up to
`interactive_ceiling` (default 1.0). A reserve skip is a deferral, not a failure (spec 14 SEC-BUD-03). Its wake time
is the `resets_at_ms` of the window that reached the reserve, or `observed_at_ms +
defaults.max_unknown_reset_cooldown` when that reset is unknown. When a provider reports no utilization (codex with `quota_probe = "none"`; agy
without a recent `/usage`), the reserve cannot be enforced; `daromadar doctor` warns if `allow_unattended = true` and
`reserve_utilization < 1.0` for such a provider.

## 11. `routing.toml`

```toml
version = 1

# Durations are unit strings (ms|s|m|h|d) and sizes B|KiB|MiB|GiB, parsed by daromadar_types::config; key names carry
# no unit suffix (spec 10 §9.2 value rule, sheet A5).
[defaults]
role = "general"                     # role used when a run names none
sticky = true                        # prefer the previous turn's provider while eligible
max_transient_retries = 2            # same provider, before failover (backoff §10.3)
on_all_exhausted = "sleep_until_earliest_reset"   # | "fail"
unknown_reset_cooldown = "15m"
max_unknown_reset_cooldown = "4h"
turn_timeout = "30m"                 # the turn deadline (§4.8) and the base of the MCP token expiry; spec 12 has no turn.max_wall
idle_timeout = "5m"
startup_timeout = "25s"              # §4.8 prompt written -> init, for providers that report a tool inventory;
                                     # with kill_grace: at most 30 s without a passed gate (spec 14 R-01)
pause_grace = "30s"                  # §4.9; spec 12 has no end-turn grace key
interrupt_grace = "10s"              # §4.7 SIGINT -> next step
kill_grace = "5s"                    # §4.7 SIGTERM -> SIGKILL
slot_wait = "10m"                    # §4.4 step 1
# MCP client timeout and token grace are not here: daromadar.toml mcp.client_timeout, mcp.token_grace (spec 16 §10)

[sessions]
resume = true                        # §4.11 condition 0 (master switch; per-provider `resume` below)
resume_max_idle = "1h"               # §4.11 condition 9; the only resume-age key

[roles.general]
chain = ["claude", "codex", "agy", "api:anthropic"]

[roles.planning]
chain = ["claude", "codex"]
models = { claude = "opus" }
effort = { claude = "high", agy = "high" }

[roles.unattended]                   # used by schedules unless a schedule names a role
chain = ["api:ollama", "codex", "claude"]

[providers.claude]
kind = "claude_cli"
enabled = true
auth = "subscription"                # subscription | oauth_token | api_key
allow_unattended = false
reserve_utilization = 0.8
interactive_ceiling = 1.0
allow_overage = false
max_concurrent_turns = 1
resume = true                        # §4.11 condition 0 (sheet B16)
binary = ""                          # "" = resolve on PATH at boot
on_version_change = "self_test"      # self_test | disable
models = { default = "claude-sonnet-5-5" }   # canary and turn model (decision 85); "" = vendor default
effort = ""                          # low|medium|high|xhigh|max|""; never passed before M6 (P-CL-17, §5.1)

[providers.codex]
kind = "codex_cli"
enabled = true
auth = "subscription"                # subscription | api_key (codex login --with-api-key)
allow_unattended = false
reserve_utilization = 1.0            # enforceable only with quota_probe = "app_server" (§10.4)
max_concurrent_turns = 1             # must be 1: one auth.json consumer (§15.2, spec 14 decision 8)
resume = false                       # until P-CX-04 / P-CX-05 pass (sheet B16)
quota_probe = "none"                 # none | app_server (read-only account/rateLimits/read, §6.8; sheet B5)
usage_poll_max_age = "10m"           # §6.8, used only with quota_probe = "app_server"
models = { default = "<certified codex model>" }   # required, always passed as -m; must be in init_baseline.models (§6.5)

[providers.agy]
kind = "agy_cli"
enabled = true
auth = "subscription"                # subscription | api_key (GEMINI_API_KEY via vault)
api_key_handle = ""                  # vault://providers/gemini-api-key when auth = "api_key"
allow_unattended = false
reserve_utilization = 0.8
max_concurrent_turns = 1
resume = false                       # until P-AG-11 passes (sheet B16)
usage_poll_max_age = "10m"           # §7.7

[providers."api:anthropic"]
kind = "anthropic_messages"
enabled = false
auth = "api_key"
api_key_handle = "vault://providers/anthropic-api-key"
base_url = "https://api.anthropic.com"
allow_unattended = true
models = { default = "<model id>" }
max_output_tokens = 8192
max_model_requests = 25
prompt_caching = true

[providers."api:ollama"]
kind = "openai_chat"
flavor = "ollama"                    # openai | ollama | gemini | generic
enabled = false
auth = "none"                        # api_key | none (none only for loopback base_url)
base_url = "http://127.0.0.1:11434/v1"
allow_unattended = true
models = { default = "<local model>" }

[providers."api:anthropic".price]    # optional, owner-entered, USD per million tokens
input = 0.0
output = 0.0
cache_read = 0.0
cache_write = 0.0

[tribunal]                           # transport keys only; enabled + actions live in daromadar.toml (spec 12 §19)
reviewers = ["claude", "codex", "agy"]
quorum = 2
timeout = "120s"                     # per review, all reviewers in parallel
```

Validation (at load; errors name the key path; the daemon refuses to start on error, `daromadar doctor` prints all):

- `version == 1`; every chain entry names a defined provider; `defaults.role` exists; at least one role.
- `kind` ↔ id: CLI kinds only under ids `claude`/`codex`/`agy` (one profile per vendor; no account rotation, §15);
  API kinds only under `api:<name>`.
- `auth`: `oauth_token` only for `claude_cli`; `none` only for `openai_chat` with a loopback `base_url`; `api_key`
  for API kinds requires `api_key_handle` matching the brief §4 handle regex; for `agy_cli` `api_key` requires
  `api_key_handle`; for `claude_cli`/`codex_cli` `api_key` uses the vendor's own stored login (§14).
- `reserve_utilization`, `interactive_ceiling` in `[0,1]`, `reserve ≤ ceiling`; every duration parses under the
  spec 10 §9.2 rule and is > 0; `startup_timeout ≤ idle_timeout ≤ turn_timeout`; `max_concurrent_turns ≥ 1`, and exactly
  1 for `codex_cli`; `tribunal.quorum` in `1..=len(reviewers)` and every reviewer a defined provider.
- `resume` only for CLI kinds (default `true` for `claude_cli` from M2b
  and `false` before it, `false` for `codex_cli` / `agy_cli` when absent);
  until M2b `resume = true` for `claude_cli` is an error naming M2b (§4.11 condition 0); `quota_probe`
  only for `codex_cli`, and `"app_server"` only with `auth = "subscription"`; `usage_poll_max_age`
  only for `codex_cli` and `agy_cli`.
- Removed names are unknown-key errors whose message names the replacement: `mcp_tool_timeout_ms` →
  `mcp.client_timeout` (daromadar.toml); `resume_max_age_ms`, `resume_max_idle_ms` → `sessions.resume_max_idle`;
  `resume_vendor_sessions` → `sessions.resume`; every unit-suffixed key of an earlier draft (`turn_timeout_ms`,
  `idle_timeout_ms`, `pause_grace_ms`, `interrupt_grace_ms`, `kill_grace_ms`, `slot_wait_ms`,
  `unknown_reset_cooldown_ms`, `max_unknown_reset_cooldown_ms`, `usage_poll_max_age_ms`, `tribunal.timeout_ms`) →
  the same name without the suffix, as a unit string.
- `models` / `effort` keys in roles name providers in that role's chain; effort values in the enum.
- `codex_cli` requires a non-empty `models.default` (the §6.5 model pin); a role's `models.codex`, when set, must be
  non-empty too. Whether the model is certified is checked at route time against `init_baseline.models` (§12.2),
  not at load.
- `base_url` must be `https://` except loopback `http://127.0.0.1` / `http://[::1]` / `http://localhost`.
- Unknown keys are errors (`#[serde(deny_unknown_fields)]`).

Changes are picked up on `SIGHUP` / `daromadar config reload` (spec 09); a reload never affects a turn in flight.
Routing reload arrives with `m6-router`; until then the file is read at boot only, and a SIGHUP that finds it changed
and valid stops `serve` (spec 09 §10's interim row).
The Rust fields that carry these values (`TurnLimits.deadline_ms`, `ResumeContext.max_idle_ms`, …) are milliseconds
converted at load; only the file keys follow the unit-string rule.

Until `m6-router` (spec 11 §3.4; decision 83) the file holds only `claude`: the template `daromadar init` writes has
`[defaults]`, `[sessions]`, `[roles.general] chain = ["claude"]` and `[providers.claude]` without a `resume` key (a
comment says that resume is on from M2b, so an installation made at M2 resumes after the M2b upgrade without an
edit) and with `models = { default = "claude-sonnet-5-5" }`, so the canary runs on the model that answered its
prompt in step P (§4.10, decision 85). Validation adds three interim errors, each naming its milestone: a provider id
other than `claude`, or a kind other than `claude_cli`, names M6; `[providers.claude] resume = true` names M2b;
`auth = "oauth_token"` names M4 (the token lives in the vault, §14.1, which arrives with `m4-vault-wiring`).

## 12. Router and failover

### 12.1 Request and decision

```rust
pub struct RouteRequest {
    pub role: Option<String>,
    pub trigger: TriggerOrigin,
    pub needs: RouteNeeds,              // tools: Mcp|InProcess|None-ok, structured_output, image_input
    pub previous_provider: Option<ProviderId>,
    pub exclude: BTreeSet<ProviderId>,  // failed this turn with a non-quota error
    pub now_ms: EpochMs,
    pub vault_sealed: bool,             // Vault::state() != Unsealed (spec 04 §5), read by the runtime at route time
}
/// decide never returns `WaitUntil { at_ms }` with `at_ms ≤ req.now_ms`.
pub enum RouteDecision {
    Use { provider: ProviderId, model: Option<String>, effort: Option<Effort>, sticky: bool },
    WaitUntil { at_ms: EpochMs, skipped: Vec<(ProviderId, SkipReason)> },
    WaitForUnseal { skipped: Vec<(ProviderId, SkipReason)> },
    WaitForLogin { skipped: Vec<(ProviderId, SkipReason)> },
    NoEligibleProvider { skipped: Vec<(ProviderId, SkipReason)> },
}
pub enum SkipReason {
    Disabled, Held, TermsNotAcknowledged, UnattendedNotAllowed, AuthRequired, KeyringLocked, VaultSealed,
    Uncertified, Exhausted { resets_at_ms: EpochMs /* provider blocked-until, §10.1 */ },
    Backoff { until_ms: EpochMs /* provider blocked-until, §10.1 */ },
    ReserveReached { utilization: f64, wake_at_ms: EpochMs /* §10.4 */ }, MissingCapability, Excluded,
}

/// The harnesses by id, built by the daemon from routing.toml.
pub struct Harnesses(pub BTreeMap<ProviderId, Arc<dyn ProviderHarness>>);

pub struct Router { /* std::sync::RwLock<Arc<RoutingConfig>> (no arc-swap: spec 00 row 27 does not list it; a read
                       clones the Arc and drops the lock at once), Arc<dyn ProviderStateStore>, Arc<Harnesses>
                       (capabilities), hold set, Arc<dyn Clock> */ }
impl Router {
    /// Loads status rows and profiles through ProviderStateStore, then runs the pure §12.2 function. A store failure
    /// is returned as Err, never turned into a decision: spec 12 §9 retries the step on Store(Unavailable | Backend).
    pub async fn route(&self, req: RouteRequest) -> Result<RouteDecision, StoreError>;
    /// §12.4. hold = true resolves once the provider has no turn or other vendor process running.
    pub async fn hold(&self, provider: &ProviderId, hold: bool) -> Result<(), HoldError /* Busy | UnknownProvider */>;
    pub fn reload(&self, cfg: RoutingConfig);    // SIGHUP / config reload (§11)
}
/// The §12.2 algorithm; no I/O, no clock (now from the request).
pub fn decide(cfg: &RoutingConfig, caps: &BTreeMap<ProviderId, ProviderCapabilities>,
              profiles: &[ProviderProfileRow], status: &[ProviderStatusRow], held: &BTreeSet<ProviderId>,
              req: &RouteRequest) -> RouteDecision;
```

### 12.2 Algorithm (pure function of config + status rows + request)

```
chain = routing.roles[req.role or defaults.role].chain
unattended = req.trigger ∈ {Scheduled, Followup}           // = spec 07 Ctx.unattended; Interactive, Api attended
if defaults.sticky and req.previous_provider ∈ chain: move it to the front
for p in chain:
    skip Excluded            if p ∈ req.exclude
    st = effective_state(p, req.now_ms)                       // §10.1, lazy expiry of Exhausted and Backoff
    skip Disabled            if !cfg[p].enabled or st == Disabled   // a row not yet moved by §10.3's config on
    skip Held                if p ∈ held                                              (§12.4)
    skip TermsNotAcknowledged if cfg[p].kind is CLI and !(profile.terms_ack_at_ms is Some
                                  and profile.terms_digest == TERMS_QUOTE_SETS[p].digest)   (§14.4; const table, so
                                                                                             decide stays pure)
    skip UnattendedNotAllowed if unattended and !cfg[p].allow_unattended
    skip MissingCapability   if !caps[p] satisfies req.needs
    model = role.models[p] or cfg[p].models.default
    skip Uncertified         if st == Uncertified
                                or (cfg[p].kind is claude_cli and no baseline apiKeySource for its auth_mode)   (§4.10)
                                or (cfg[p].kind is CLI and (profile.certified_version is None
                                    or profile.certified_version != profile.cli_version
                                    or profile.certified_binary_sha256 != profile.binary_sha256))
                                or (cfg[p].kind is codex_cli and model ∉ profile.init_baseline.models)   (§6.5)
    skip KeyringLocked       if profile.login_status == keyring_locked
    skip AuthRequired        if st == AuthRequired
                                or (cfg[p].kind is CLI and profile.login_status in (logged_out, unknown))
    skip VaultSealed         if req.vault_sealed and profile.credential_handle is not None
    skip Exhausted{resets_at_ms = blocked_until(p)}   if st == Exhausted
    skip Backoff{until_ms = blocked_until(p)}         if st == Backoff
    u = max active utilization over p's windows (§10.1; None if none is active)
    skip ReserveReached{u, wake_at_ms}  if u ≥ (unattended ? reserve_utilization : interactive_ceiling)   (§10.4)
    return Use{p, model, effort = role.effort[p] or cfg[p].effort}
times = [s.resets_at_ms | s.until_ms | s.wake_at_ms for each skip of kind Exhausted, Backoff or ReserveReached]
                                                          // all > req.now_ms by construction
if times non-empty and defaults.on_all_exhausted == "sleep_until_earliest_reset": return WaitUntil{min(times)}
if any VaultSealed: return WaitForUnseal
if any AuthRequired/KeyringLocked: return WaitForLogin
return NoEligibleProvider
```

The `TermsNotAcknowledged` line is the §14.4 enrollment predicate; §13 tribunal eligibility and Scheduled/Followup
runs use it unchanged. A reserve skip is a deferral (§10.4): a chain whose providers are all reserve-skipped returns
`WaitUntil{min wake_at_ms}`, not `NoEligibleProvider`.

Ties do not exist (chain order). A busy provider (all slots taken, or its profile lock held by a login) is still
`Use`; the harness waits for the slot and the lock (§4.4 step 1). The runtime maps `WaitUntil` to `ctx.sleep_until("quota:{n}", at_ms)` and run status `waiting_quota`,
`WaitForUnseal` to `waiting_unseal`, `WaitForLogin` to `waiting_user` with a login notification, and
`NoEligibleProvider` to a failed run with the skip list in the error (spec 12).

### 12.3 Failover rules (applied by the runtime after each turn attempt, spec 12)

| turn end | provider status event | next step |
|---|---|---|
| `Completed` / `StoppedByTool` | turn ok | normal continuation (sticky) |
| `QuotaExhausted{t}` | RL rejected / quota error | re-route immediately (exhausted provider is now skipped) |
| `ProviderError{Transient, Overloaded, ProcessFailed, Timeout, ProtocolError, ToolTransportFailed, Unknown}` with `prompt_sent` and `init_gate = NotReached` (the gate never passed, §5.5) | transient error | no retry on the same provider for this turn, because each would run the prompt without a passed gate again (spec 14 R-01): add to `exclude` and re-route at once |
| `ProviderError{Transient, Overloaded, ProcessFailed, Timeout, ProtocolError, ToolTransportFailed, Unknown}`, otherwise | transient error | retry same provider ≤ `max_transient_retries` with the backoff of §10.3, then add to `exclude` and re-route |
| `ProviderError{AuthRequired, KeyringLocked}` | auth failure | re-route; notify owner to log in |
| `ProviderError{LockdownViolation, ConfigDrift, VersionUncertified}` | gate/self-test fail | re-route; self-test scheduled (a `LockdownViolation` outranks pending approvals of the attempt, spec 12 §4.4) |
| `ProviderError{SessionUnavailable}` | none | retry same provider once with `Replay`, also with `init_gate = NotReached` (the only retry allowed then), then as transient |
| `ProviderError{ContextOverflow}` | none | runtime compacts its transcript (spec 12 §11.6) and retries the same provider with `Replay` once per row of failed turns, if there is a turn to summarise (with `prompt_sent` and `init_gate = NotReached`: not the same provider, re-route at once); else re-route |
| `ProviderError{Refusal}`, or `refusal_seen` with any end (§5.6) | none (a violation: its own row) | no failover; no further turn, the run fails as `Refused` (spec 12 §4.4, §13), also with pending approvals or a question. Includes a turn in which the vendor switched to a fallback model after a refusal |
| `ProviderError{InvalidRequest}` | none | no failover; the run fails, unless the attempt has pending approvals or a question, which still pause it (spec 12 §4.4) |
| `ProviderError{Busy}` | none | re-route with the provider excluded |
| `ProviderError{VaultSealed}` | none | `WaitForUnseal` |
| `Interrupted` | none | no failover (owner cancel, lease loss or shutdown, also before the spawn, §4.4); a stop this daemon started is never `ProcessFailed` (§4.7) |

Until `m6-router` (spec 11 §3.4) `routing.toml` holds only `claude` (§11), so a re-route finds no other provider:
after an `exclude` or a skip (`Uncertified`, `Busy`) the route is `NoEligibleProvider`, after a quota end `WaitUntil`
the reset (`on_all_exhausted`), after an auth failure `WaitForLogin`. Rows that retry the same provider
(`SessionUnavailable`, transient retries before the exclusion) work as written.

A failover never happens while a tool call of the turn is executing: the turn has ended before routing runs. Any
re-routed attempt after a partial turn (tool calls already executed) starts a `Fresh` session with the receipts block
(brief §6.2). A provider change is recorded in `daromadar.turns` (spec 13) and as audit event `provider.failover`.

### 12.4 Provider hold

`Router::hold` arrives with `m6-router`, together with `providers login` and `providers
hold`; until then nothing holds a provider (spec 11 §3.4). Spec 09's `providers hold <id>`
and `POST /api/v1/providers/{id}/hold` (used around `providers login`, spec 09 §9.6)
call `Router::hold`. A held provider is skipped with `SkipReason::Held`; turns already running continue. `hold(id,
true)` returns once no turn and no other vendor process of that provider holds a slot (§4.4 step 1), or
`HoldError::Busy` after 60 s (spec 09 maps it to 409 `provider_busy`); the hold stays set either way until released.
The hold set is in memory only and is a routing convenience, not the serialization guarantee. Serialization against
a login comes from the §4.4 profile lock, which `providers login` holds exclusively for the whole vendor login
(§14). `providers login` sets the hold first and takes the lock only after `hold(id, true)` returned, so the drain
finishes before the lock is tried (§14 steps 2–3). A daemon restart therefore releases holds but not the lock: a turn routed to the provider during an
unfinished login waits on the lock (§4.4 step 1) and never runs beside the vendor login. A hold is not a status
transition and writes no `provider_status` row.

## 13. Tribunal transport

The tribunal workflow (spec 12) sends one review prompt to N reviewers in parallel and aggregates verdicts with a
quorum; it is advisory and never approves anything (brief §7). This crate provides the transport:

```rust
pub struct ReviewRequest { pub subject: ReviewSubject /* Plan | ApprovalIntent */, pub prompt: String,
                           pub trigger: TriggerOrigin, pub deadline_ms: EpochMs,
                           pub workspace_id: WorkspaceId, pub run_id: RunId,
                           pub turn_no: u32 /* turn of the reviewed call or plan */,
                           pub reviewers: Vec<ReviewerSlot> }
pub struct ReviewerSlot { pub provider: ProviderId, pub turn_id: TurnId }
pub struct ReviewVerdict { pub reviewer: ProviderId, pub verdict: ReviewDecision /* Approve | Reject | Abstain */,
                           pub confidence: Option<f64>, pub concerns: Vec<String>, pub summary: String,
                           pub usage: Usage, pub error: Option<ProviderErrorClass>,
                           pub lockdown: Option<LockdownReport> }
pub async fn review(router: &Router, harnesses: &Harnesses, req: ReviewRequest, sink: &dyn ProviderEventSink)
    -> Vec<ReviewVerdict>;
```

- `review()` runs exactly `reviewers`; it does not read `routing.toml [tribunal].reviewers` itself (the runtime
  builds the slots from that key or from spec 09's explicit provider list, spec 12). Each reviewer's `TurnRequest`
  uses the request's `workspace_id`, `run_id` and `turn_no`, `turn_id = slot.turn_id`, `attempt = 0` and
  `role = "tribunal"` (routing role only), so its scratch dir is unique (§4.1).
- Each reviewer runs `execute_turn` with `tools = ToolExposure::None`, `session = Fresh`, and `output_schema` =

  ```json
  {"type":"object","required":["verdict","confidence","summary","concerns"],"additionalProperties":false,
   "properties":{"verdict":{"type":"string","enum":["approve","reject","abstain"]},
                 "confidence":{"type":["number","null"]},"summary":{"type":"string"},
                 "concerns":{"type":"array","items":{"type":"string"}}}}
  ```

  This wire schema meets OpenAI strict Structured Outputs (all properties required, `additionalProperties:false`;
  codex sends `--output-schema` strict by default). The local validator then enforces `confidence` in [0,1] or
  null, `summary` ≤ 2000 chars, ≤ 10 concerns each ≤ 500 chars; any violation → `Abstain` with `ProtocolError`.

  Codex `--output-schema <file>` [research: codex Q6], agy `--json-schema` [research: agy recommendations]; Claude
  never gets `--json-schema` (§5.1) and always uses the prompt fallback below; API providers: OpenAI-compatible
  `response_format` with the schema where the backend supports it (**Probe:** P-API-05).
- Prompt fallback, used whenever the provider has no structured-output path or it is not confirmed (Claude always, an
  API backend without `response_format`, or a vendor flag rejected at runtime): the schema is appended to the review
  prompt with the instruction "Reply with exactly one JSON object matching this schema and nothing else", and the
  final text is parsed leniently: strip one surrounding Markdown code fence if present, take the first balanced
  top-level `{…}` object, parse it, then validate against the schema and the local validator. Lowercased `verdict`
  strings are accepted, and a missing `confidence` is accepted as null. A reviewer therefore does not need the
  `structured_output` capability.
- Output that does not validate on any path → `Abstain` with `error = ProtocolError`.
- A reviewer turn that ends `ProviderError{Refusal}`, also by a vendor refusal fallback (§5.6), → `Abstain` with
  `error = Refusal`; a fallback model's verdict is never counted. A `LockdownViolation` → `Abstain` with that class
  and its `LockdownReport`, which the runtime audits by `slot.turn_id` (spec 12 §9.5).
- `timeout` (routing.toml `[tribunal]`, default `"120s"`) is the deadline of each reviewer turn; a reviewer that
  misses it is interrupted (`Graceful`) and returns `Abstain` with `error = Timeout`. `reviewers` and `quorum` live
  in the same table (the runtime reads them and passes the slots, above); spec 12's daromadar.toml keeps only
  `tribunal.enabled` and `tribunal.actions`.
- Tool-less gates: claude `tools == []` and `mcp_servers == []`, and any `tool_use` is a violation (§5.5); agy
  `init.tools` equal to the certified tool-less baseline; codex: no MCP server configured and the §6.5 allowlist with
  `mcp_tool_call` removed. For claude the tool-less init without `--json-schema` was not recorded in step P (PC-14
  always passed the flag, which is refuted); it is first seen at M6, and an init that is not empty fails closed as a
  violation. Codex and agy: **Probe:** P-CX-12, P-AG-15.
- Eligibility per reviewer uses the router filters of §12.2 for that single provider (enabled, terms, unattended per
  the run's trigger, state, reserve); ineligible reviewers return `Abstain` with the skip reason. Reviewers share no
  context with each other; the subject content is marked untrusted data in the prompt (spec 12 renders it).
- Tribunal reviewer calls count against quota and budgets (one auxiliary reservation per reviewer, spec 12 §9.5).
  They write no `daromadar.runs` or `daromadar.turns` rows (spec 12 D-10, spec 13). Their usage is one `llm_turns`
  record each with `purpose = tribunal_review` (spec 08 §14.2).

## 14. Login, enrollment and terms acknowledgement

`daromadar providers login <name>` (spec 09 owns the syntax; from `m6-router`,
until then §14.5) runs in the owner's terminal, not in the daemon, with
`inherit_stdio = true`, the profile env of §4.1–§4.2 and cwd = the profile root. daromadar does not capture the
vendor's output. The order is fixed (spec 09 §9.6 lists the same steps):

1. Terms step (§14.4 steps 1–2) and, when the daemon is reachable, the acknowledgement (§14.4 step 3).
2. When the daemon is reachable, hold the provider (`POST /api/v1/providers/{id}/hold {"hold":true}`, §12.4). This
   stops new turns and waits for in-flight turns and other vendor processes of the provider to finish. Each of them
   releases its profile lock before its slot (§4.4 step 9), so once the hold returns no process of this daemon holds
   the lock. 409 `provider_busy` (still busy after 60 s) releases the hold and aborts with CONFLICT (spec 09 exit 6).
   When the daemon is unreachable this step is skipped.
3. Take `<data>/run/provider-<name>.lock` exclusively with `try_lock` (no wait; §4.4 step 1), whether or not the
   daemon is reachable. `WouldBlock` (another login, a second daemon instance, or a vendor process the hold does not
   cover) releases the hold and aborts with CONFLICT (spec 09 exit 6, "provider profile in use").
4. Spawn the vendor login and wait for it. The login child runs in the CLI's foreground process group, so terminal
   Ctrl-C reaches both.
5. Release the profile lock, then the hold (`{"hold":false}`; also on every abort and error path after step 2).
6. The §14.4 refresh and `self_test(Canary)`.

The hold comes before the lock on purpose. Taken the other way round, any in-flight claude or agy turn holds the
lock shared and the `try_lock` fails at once; and a turn that already holds its slot when the CLI wins the lock
polls the lock while keeping the slot (§4.4 step 1), so the hold's drain can never finish.

### 14.1 Claude

- `subscription` (default): `claude auth login --claudeai` (local `claude auth login --help` 2.1.332).
- `api_key`: `claude auth login --console` ("Use Anthropic Console (API usage billing)", local help) — the vendor's
  own flow stores the credential.
- `oauth_token`: the owner runs `claude setup-token` themselves ("Prints the token to the terminal without saving
  it" [research: claude Q7e]); `daromadar providers login claude --oauth-token` then reads the token from the
  terminal without echo and stores it as tijori secret `vault://providers/claude-oauth-token`, kind `BearerToken`
  (kind name `bearer`), with the single pin `env:CLAUDE_CODE_OAUTH_TOKEN` and no origin pin (spec 04 §8.1, §10.1:
  every secret has at least one pin, and `EnvVarSink` releases a value only for an `env:` pin equal to
  `EnvTarget.name`, spec 04 §11.1), injected only as `CLAUDE_CODE_OAUTH_TOKEN` into the child (brief §7). The token
  is the owner's own, for the owner's own use [research: claude, skeptic gap 3].
- Status: `claude auth status --json` → `loggedIn`, `authMethod`, `loginExpiresAt` [research: claude Q7e]. PC-11
  (2026-11-30, 2.1.332, in the dedicated `CLAUDE_CONFIG_DIR`): logged in, exit 0 with `loggedIn: true`, `authMethod:
  "claude.ai"` and `loginExpiresAt` an ISO 8601 UTC string (twice); logged out, exit 1 with the same JSON shape,
  `loggedIn: false`, `authMethod: "none"` and `loginExpiresAt: null` (once). The JSON is read whatever the exit status.
  `loggedIn: true` with `authMethod: "claude.ai"` → `LoggedIn{method: subscription, expires_at_ms}`; `loggedIn: false`
  → `LoggedOut`; any other `authMethod` with `loggedIn: true` (not seen; `setup-token` and the Console login were not
  measured) → `LoggedIn` with that `authMethod` as `method`; output that does not parse → `Unknown`. The output
  also holds the owner's e-mail, organisation id and name, plan, subscription type and directories: only these three
  fields are read, nothing else of it is stored or logged, and the `detail` of `Unknown` never holds the output.

### 14.2 Codex

Every command below runs with `CODEX_HOME=<data>/providers/codex/home` (§6.1 rule).

- `subscription`: `codex login --device-auth -c cli_auth_credentials_store="file"` (device code must be enabled in
  ChatGPT security settings [research: codex Q8b]); fallback `codex login -c cli_auth_credentials_store="file"`
  (browser).
- `api_key`: `codex login --with-api-key -c cli_auth_credentials_store="file"` reading the key from stdin (local
  help); the CLI prompts the owner without echo and pipes the key straight to codex; daromadar does not store it.
- Status: `codex login status -c cli_auth_credentials_store="file"`. Mapping from the pinned `login.rs`: output goes
  to stderr only; exit 0 = logged in, with the method read from the text ("Logged in using ChatGPT" → subscription,
  "API key configured" → `api_key`); exit 1 with "Not logged in" → `LoggedOut`; any other exit 1 → `Unknown`. The
  stderr text is parsed in memory and never written to `stderr.log`, `login_detail` or audit, because the API-key
  line contains the first 8 and last 5 key characters. **Probe:** P-CX-11 confirms this mapping and dedicated-home
  enrollment.

### 14.3 Antigravity

- `subscription`: interactive `agy` (TUI sign-in) or `agy acp --login` ("Log in with Google interactively, then
  exit", local `agy acp --help` 1.5.18) under the profile `HOME`; which one persists a login that `agy -p` under the
  same `HOME` finds: **Probe:** P-AG-02.
- `api_key`: the owner stores the key with `daromadar vault set vault://providers/gemini-api-key` (spec 09 §9.6
  owns the flags) as kind `Opaque` (kind name `opaque`) with the single pin `env:GEMINI_API_KEY` (spec 04 §8.1,
  §10.1); it is injected only through `EnvVarSink` as `GEMINI_API_KEY` (§7.2; spec 04 §11.1 allows `Opaque` only
  for `EnvVarSink`, so this key can never be released into an HTTP header); no vendor login.
- Status: `agy -p "/usage" --output-format json` (no turn, no quota [research: agy Q6]); `authentication required`
  → `LoggedOut`; `secret keyring is locked` → `KeyringLocked` (a daemon started by launchd outside a login session
  can hit this [research: agy Q1c]); exit 2 with `auth = "api_key"` → `ApiKey`.

### 14.4 Enrollment

```rust
pub enum LoginStatus { LoggedIn { method: String, expires_at_ms: Option<EpochMs> }, LoggedOut, KeyringLocked,
                       ApiKey { handle: Option<VaultHandle> }, Unknown { detail: String } }
```

A CLI provider is routable only when all hold: `enabled = true`; `login_status` is `LoggedIn` or `ApiKey`; the
provider is certified (§4.10); and `terms_ack_at_ms` is set with `terms_digest` equal to the digest of the current
quote set.

Terms step of `providers login <name>` (before the vendor login is spawned; spec 09 §9.6 owns the command syntax):

1. Print that vendor's quote set from §15 verbatim, with URLs. For agy the block is headed "Owner's risk decision
   D4, not Google policy" (the exact string spec 09 §9.6 prints).
2. Require the typed acceptance `I accept` on a TTY. A non-TTY run needs `--accept-terms`, which prints the same
   text to stderr first. Anything else aborts the login with no change.
3. `POST /api/v1/providers/{id}/terms-ack {terms_digest, quote_set_version}` (spec 09). The daemon checks that
   `terms_digest` equals the §4.4 terms digest of its own copy of the quote set (`TERMS_QUOTE_SETS`, a constant table in
   `login.rs` keyed by provider with `quote_set_version: u32`), stores `terms_ack_at_ms`, `terms_digest` and
   `terms_quote_set_version` in `provider_profiles`, and appends audit `provider.terms_acknowledged` (sys scope;
   payload `provider_id`, `terms_digest`, `quote_set_version`) in the same transaction.

When this spec's quoted text changes in a release, `quote_set_version` is incremented, `terms_digest` no longer
matches and the provider is skipped (`TermsNotAcknowledged`) until re-acknowledged with `daromadar providers terms
<id> --accept` (spec 09, steps 1–3 without a new login; until `m6-router` by running
`init` again, §14.5). The same rule applies to all three CLI providers. Spec 09
§9.6 holds the provider (§12.4) first and then takes the exclusive profile lock, in the order of §14 steps 2–5. After
login the CLI asks the daemon to refresh status
(`POST /api/v1/providers/{id}/refresh`, spec 09) and runs `self_test(Canary)`; a login-state or `auth_mode` change
is audited as spec 08's `provider.login_changed` (sys scope, same transaction as the `provider_profiles` update;
`state` per spec 08: `LoggedIn` → `logged_in`, `LoggedOut` → `logged_out`, `KeyringLocked` → `keyring_locked`,
`ApiKey` → `api_key_set`, a failed vendor login → `login_failed`; `Unknown` emits no event).

### 14.5 Until `m6-router`: Claude enrollment through `init`

`providers login`, `providers terms`, `providers hold` and the `terms-ack` route arrive with `m6-router` (spec 11
§3.4). Until then `daromadar init` has an interim step 11 for `claude` (spec 10 §6; decision 83). It never runs the
vendor login and never reads, copies or writes anything inside the profile (spec 14 INV-07):

1. Create `<data>/providers/claude/` and `<data>/providers/claude/config/`, mode 0700, through `TurnDir::ensure_dir`
   (§3.2, §4.1). Nothing is written inside them and nothing is read.
2. Terms: §14.4 steps 1 to 3, step 3 in its offline form (spec 09 §9.6 steps 1 and 2). `init` prints §15.1's quote set
   verbatim with its URLs. On a TTY the owner types `I accept`; off a TTY `--accept-terms claude` stands for it, and
   without it `init` exits 2. `init` takes `<data>/daemon.lock`, reads the row with
   `ProviderStateStore::load_profile` (§3.3), sets `terms_ack_at_ms`, `terms_digest` and `terms_quote_set_version`,
   and writes it back with one `save_profile` call, which writes the `provider.terms_acknowledged` event in the same
   transaction (spec 13 §6.2). Every other column is written back as read, so a re-run after a changed quote set
   keeps `certified_version`, `init_baseline`, the login columns and the self-test reports. When no row exists, the
   new row has `kind = claude_cli`, `auth_mode` from `routing.toml`, `profile_dir`, the `config_snapshot` and
   `config_digest` of the loaded `[providers.claude]` table (§4.4), `login_status = unknown`, and NULL in every
   certification and self-test column; `serve` fills the rest at boot (§4.10, §14.1).
   The step counts as done only while `terms_digest` equals the digest of the shipped `TERMS_QUOTE_SETS` entry, so a
   changed quote set makes it run again. When `serve` holds `daemon.lock`, the step exits 6 and says: stop
   `daromadar serve`, then run `daromadar init` again.
3. Print, never run, the vendor login for the configured `auth` mode (§14.1). The text is built by this crate
   (`cli/claude/login`, beside the command that `providers login` will spawn) and printed by `init`:
   ```
   cd '<data>/providers/claude' && env CLAUDE_CONFIG_DIR='<data>/providers/claude/config' '<claude>' auth login --claudeai
   ```
   with `--console` instead of `--claudeai` for `auth = "api_key"` (`auth = "oauth_token"` is refused at load until M4,
   §11). `<claude>` is the file daromadar will spawn, resolved as §4.3 does (symlinks followed), or `claude` when
   nothing resolves; the paths are single-quoted (a `'` inside one is written `'\''`). Below it `init` prints: "Run this
   once in your own terminal. The variable is set for this one command only; do not export it." The `env` form sets the
   variable for that one command without relying on a shell's own syntax for it, and the working directory is the
   profile root, as for `providers login` (§14).
4. `init` exits 0 even when the owner has not logged in yet. `serve` reads `claude auth status --json` (§14.1) into
   `provider_profiles.login_status` at boot; the canary starts only once logged in (§4.10).

Recovery until `m6-router`:
- After a logout the owner logs in again with the printed command and restarts `serve`. At boot `serve` reads the
  login status again; a due canary runs first (§4.10), and the startup and periodic reconciler resolves the
  `provider:{n}` waits whose route would now succeed (spec 12 §10.3). `runs show` of a run waiting on `provider:{n}`
  prints these two steps (spec 09 §9.3).
- After a changed quote set, `init --accept-terms claude` (or `init` on a TTY) re-acknowledges, because the step
  counts as done only while the digest matches.

The router still requires a login, a certification and a current acknowledgement (§14.4), and the owner runs exactly
the command that `providers login` would spawn; daromadar never runs a vendor OAuth flow, never passes an identity
flag and reads nothing in the profile.

## 15. Vendor terms and risk

Quoted verbatim from the research record. Quotes are evidence for the owner's decision, not legal advice; the risk
register in spec 14 tracks them.

### 15.1 Anthropic

- "Nothing changes for your plan: when you're signed in with your Claude plan, the Claude Agent SDK and `claude -p`
  still draw from your subscription limits." —
  https://support.claude.com/en/articles/15036540-use-the-claude-agent-sdk-with-your-claude-plan (update October 7,
  2026) [research: claude Q7a]
- "Update June 15, 2026: We've paused the previously-announced changes to Claude Agent SDK usage. For now, nothing
  has changed: Claude Agent SDK, `claude -p`, and third-party app usage still draw from your subscription limits." —
  same URL [research: claude Q7d]
- "Nor does it prevent an end user from signing in to the unmodified Claude Code binary with their own Claude
  subscription" — https://code.claude.com/docs/en/legal-and-compliance.md [research: claude Q7a]
- "OAuth authentication is intended exclusively for purchasers of Claude Free, Pro, Max, Ultra, Team, and Enterprise
  subscription plans and is designed to support ordinary use of Claude Code and other native Anthropic
  applications." "Advertised usage limits for Pro, Max, and Ultra plans assume ordinary, individual usage of Claude
  Code and the Agent SDK." "Anthropic reserves the right to take measures to enforce these restrictions and may do so
  without prior notice." — same URL [research: claude Q7a]
- "Developers building products or services that interact with Claude's capabilities, including those using the
  Agent SDK, should use API key authentication through Claude Console or a supported cloud provider. Anthropic does
  not permit third-party developers to offer Claude.ai login into their own applications, or to route requests
  through Free, Pro, Max, or Ultra plan credentials on behalf of their users. Moreover, developers may not collect,
  store, or intermediate Claude.ai credentials or session tokens — sign-in to a Claude account must complete through
  Anthropic's own flow." — same URL [research: claude Q7b]
- "Except when you are accessing our Services via an Anthropic API Key or where we otherwise explicitly permit it, to
  access the Services through automated or non-human means, whether through a bot, script, or otherwise." —
  https://www.anthropic.com/legal/consumer-terms [research: claude Q7c]
- "Resell, proxy, or otherwise provide access to Claude through unauthorized means, including services that route
  requests through consumer subscriptions or misrepresent the product or client being used" —
  https://www.anthropic.com/legal/aup [research: claude Q7b]
- "Generate a long-lived OAuth token for CI and scripts. Prints the token to the terminal without saving it. Requires
  a Claude subscription." — https://code.claude.com/docs/en/cli-reference.md [research: claude Q7e]
- "`--bare` is the recommended mode for scripted and SDK calls that don't need hooks, and will become the default for
  `-p` in a future release." "In bare mode, Claude Code never reads OAuth credentials or the system keychain." —
  https://code.claude.com/docs/en/headless.md [research: claude Q7f]

Risk: documented allowance for `claude -p` on a plan, revocable ("For now"); "ordinary, individual usage" is not
defined and no sentence names an always-on personal agent [research: claude Q7a]. Prior art: OpenClaw reused
consumer subscription OAuth credentials in a third-party tool and was cut off (dates from secondary sources,
unverified) [research: priorart A2c]; daromadar never handles the subscription credential and runs the unmodified
binary. Forward risk: `--bare` becoming the `-p` default would remove the subscription path; `api:anthropic` and
Claude `auth = "api_key"` are the switch-over paths [research: claude Q7f].

### 15.2 OpenAI

- "If you’ve built a local or open-source application using Codex app-server authentication, you can continue using
  it, though we recommend migrating to Sign in with ChatGPT so users have greater control over and visibility into
  their usage. ... App-server authentication has never been permitted for commercial or hosted services. We launched
  Sign in with ChatGPT to support these use cases" — https://learn.chatgpt.com/docs/app-server.md#auth-endpoints
  [research: codex Q8a]
- "If you are automating jobs or running Codex in CI, use the Codex SDK instead." — same page [research: codex Q8a]
- "API keys are the right default for automation"; ChatGPT-managed auth in CI: "Do not use this workflow for public
  or open-source repositories." — https://learn.chatgpt.com/docs/non-interactive-mode.md [research: codex Q8b]
- "only one machine or serialized job stream will use a given `auth.json` copy" — and the supported strategy "is not
  'call the refresh API yourself.' It is 'run Codex and persist the updated `auth.json`.'" —
  https://learn.chatgpt.com/docs/auth/ci-cd-auth.md [research: codex Q8b]
- Users may not "Automatically or programmatically extract data or Output" — https://openai.com/policies/terms-of-use/
  [research: codex Q8b]

Risk: daromadar runs turns through `codex exec`, not app-server; the nearest statements tolerate local,
non-commercial use and recommend API keys for automation; no statement addresses unattended scheduled personal runs
on plan auth [research: codex Q8b]. The optional quota probe (§6.8, off by default) starts `codex app-server` only to
read the owner's own rate limits under the owner's own login in daromadar's local profile; the app-server quotes
above ("can continue" for local applications, "never been permitted for commercial or hosted services") are the
evidence for that choice. One `auth.json` consumer: the daromadar profile is separate from the owner's `~/.codex`,
`max_concurrent_turns` is fixed at 1 and every codex process takes the same slot (§4.4 step 1).

### 15.3 Google

- "You must not abuse, harm, interfere with, or disrupt the Service. This includes, but is not limited to, using the
  Service in connection with products not provided by us. Using third party software, tools, or services to access
  the Service (e.g. using OpenClaw with Antigravity OAuth) is a breach of this Agreement." —
  https://antigravity.google/terms [research: agy Q7a]
- "Such actions may be grounds for suspension or termination of your Antigravity and/or Gemini CLI accounts." —
  https://antigravity.google/terms [research: agy Q7c]
- "Can I use Antigravity CLI headless mode in third-party coding agents or automate account switching? Antigravity
  CLI headless mode (`agy -p`) is intended for direct scripting and CI workflows. Wrapping `agy` inside third-party
  coding agents or applications, or automating account rotation, is not supported under consumer plans." —
  https://antigravity.google/docs/faq.md [research: agy Q7b]
- "Using third-party software, tools, or services to access Antigravity is a violation of our Terms of Service and
  severely degrades the experience for legitimate product users. Such actions can result in suspension or
  termination of your account. To use a third-party coding agent with Gemini, we recommend using a Gemini Enterprise
  or Google AI Studio API key." — https://antigravity.google/docs/faq.md [research: agy Q7c]
- The Terms' AI Agents clause covers "goal-oriented AI systems or workflows that perform actions or tasks on your
  behalf in a supervised or autonomous manner that you may create, orchestrate, or initiate within the Service" —
  https://antigravity.google/terms [research: agy, skeptic gap 2]
- Enforcement is live: "Improved the sign-in error shown to accounts blocked for a Terms of Service violation, which
  now includes a link to submit an appeal." — https://antigravity.google/docs/changelog.md [research: agy Q7c]
- Forum (not policy): the only staff- and moderator-flagged reply (2026-10-07) permits unmodified agy started by
  "your own script, a local coordinator, or another local coding assistant (such as Claude Code)" for single-user use
  without token extraction, and recommends an API key for "high-volume or continuous unattended background
  pipelines"; later restrictive replies come from accounts not flagged as staff —
  https://discuss.ai.google.dev/t/186246 [research: agy Q7d, skeptic correction]

Risk: daromadar runs the unmodified `agy` binary in headless print mode as a script would, and injects its own MCP
server and instructions; the FAQ calls wrapping agy "inside third-party coding agents or applications" "not
supported under consumer plans", and the Terms call third-party access "a breach". Google states no distinction
between interactive and unattended use; the Gemini draft's "interactive-only guardrail" was invented and is removed
[research: agy Q7b, Q7d]. The account at risk is the owner's whole Antigravity / Gemini CLI access.

**D4 — owner's accepted risk.** Using `agy` as a first-class subscription provider is the owner's risk decision
(brief §1 D4), not Google's stated policy. The consultants advised against it: off by default or API-key only
[consult: codex Q12] [consult: agy Q12]. The mitigations daromadar applies are the same for all three vendors:
unmodified binaries, the owner's own login through the vendor's flow, no credential extraction, one owner, one
account per vendor (no account rotation, ever), no client-identity overrides, explicit terms acknowledgement
(§14.4), `allow_unattended = false` by default, and an API-key mode per provider that can be switched on without
redesign.

## 16. Telemetry and audit emitted

Per turn attempt the runtime writes `daromadar.turns` (spec 13) and a `telemetry_outbox` row for ClickHouse
`llm_turns` (spec 08) from the receipt: `provider_id`, `kind`, `vendor_version`, `model_reported`, `auth_mode`,
`vendor_session_id`, `resumed`, every `Usage` field with its source, `cost_estimate_usd_micros`,
`timings` (latency, time to first output), `compactions`, `native_denials`, `model_requests`, `exit`, `end` class,
`rate_limits` (window, status, utilization, resets_at). The OTel client span for the provider call (spec 08 span S3,
child of the turn span) carries the GenAI attributes pinned in spec 08 (e.g. `gen_ai.provider.name`, usage
attributes); no prompt or completion content and no stderr text in attributes.

Audit events. Spec 08 owns every `event_type` string and payload (spec 14 INV-14); this crate and the runtime use
only these:

| event_type | emitted when | status in spec 08 |
|---|---|---|
| `turn.started`, `turn.finished` | written by the runtime from the request and the receipt (spec 12) | §4.2 |
| `provider.lockdown_violation` | init evidence fails, comes twice with different content, or model output comes before it (§5.5 rule 1) (`phase = init_gate`, §5.5, §7.5) or a native, foreign or non-allowlisted tool/item/step is observed in the stream (`phase = mid_stream`, §4.6, §6.5, §7.5), or recovery finds `turns.stop_violation` on an attempt it abandons (`phase = unknown`, §4.6) | §4.2 |
| `provider.aux_lockdown_violation` | the same (`init_gate` or `mid_stream`) for a call without a `turns` row (reviewer, summarizer, canary), from its `LockdownReport` (§4.6) | §4.2 |
| `provider.failover` | the router picks a different provider for the same turn (§12.3): `run_id`, `turn_no`, `from_provider`, `to_provider`, `reason` | §4.2 |
| `session.resume_failed` | written by the runtime when a `Resume` turn ends `ProviderError{SessionUnavailable}` (§4.11, spec 12 §13) | §4.2 |
| `provider.status_changed` | every §10.3 transition; `from`/`to` are §10.1 state strings | §4.6; `to` values follow §10.1 |
| `provider.login_changed` | login state or `auth_mode` changes (§14); `auth_mode` values per §4.10 | §4.6 |
| `provider.version_changed` | version or SHA-256 change detected (§4.3) | §4.6 |
| `provider.self_test` | every self-test (§4.10): `kind` (`static\|canary`), `passed:bool`, `version`, `binary_sha256`, `failures[]` | §4.6 |
| `provider.version_certified` | a passed self-test certifies a version and stores `init_baseline` (§4.10): `differences[]`, `owner_accepted`, `actor_id?`, `via` | §4.6 |
| `provider.terms_acknowledged` | §14.4 step 3 | §4.6 |

Payloads are spec 08's; the parentheses above only name what this crate supplies. Names not used (spec 08 §4.12
maps each to the canonical string above): `provider.turn_started`, `provider.turn_ended`, `turn.init_gate_failed`,
`provider.init_rejected`, `provider.native_tool_attempt`, `provider.binary_changed`, `provider.auth_changed`.

This crate does not depend on `daromadar-audit` (spec 00 row 27), so it never builds an audit event. What it and its
store cause is data: `ProviderAuditFact`, one variant per row of the table above that is not written by the runtime
from a receipt (lockdown and aux-lockdown violations from a `LockdownReport`, status, login and version changes,
self-test, certification, terms acknowledgement), returned by the harness or recorded by `ProviderStateStore` in the
transaction of its change, as spec 07 §15 does for `PolicyAuditFact`. The one mapping from `ProviderAuditFact` to
spec 08's `NewAuditEvent` is in `daromadar-runtime`; `daromadar-store-pg` reuses that function inside its
`ProviderStateStore` transactions, so the event strings are written in one place.

## 17. Live probes for build step P

Each probe runs against the installed binary with the exact recipe of this spec, writes its capture under
`crates/daromadar-providers/testdata/probes/<cli>/<id>/` (scrubbed by `cargo xtask fixtures scrub`) with a
`meta.toml` (spec 11 §9: `probe`, `cli`, `cli_version`, `captured_on`, `recipe_sha256`, `synthetic`, `source`,
`scrub_version`; `cargo xtask fixtures check` rejects a fixture without it), and the fast-tier tests replay it. Every id below is a registry entry or alias in
spec 11's `xtask/probes.toml` (build step P; ids without an alias are entries under their own id, spec 11 §3.2);
P-CX-14 and P-AG-17 are new in this revision.

| id | question |
|---|---|
| P-CL-01 | Is `system/init` emitted before the first stdin line (gate before prompt)? Step P found no: in all 25 sessions with a prompt (2026-11-30 and 2026-12-01) init came 36 to 124 ms after it, and the 5 started without a prompt on 2026-11-30 printed nothing for 60 s; §5.5 follows that: the prompt comes first, and init precedes any assistant message |
| P-CL-02 | Is an `initialize` control request required as the first stdin line on 2.1.332? Step P (2026-11-30): no |
| P-CL-20 | Does an `initialize` control request, sent as the first stdin line before any user message, make the CLI report its tools (`system/init`, or a `control_response` that lists them) before it gets the prompt (a check before the prompt, §5.5)? One short turn: the request, then the prompt of the canary turn (§4.10). No (one run, 2026-12-03, Sonnet 5.5; decision 80): the `control_response` came 0.8 s after the spawn, before the prompt, and lists the keys `commands` (empty), `agents` (the six names of the init baseline), `models`, `account` and others, but no tools and no MCP servers; `system/init` came 58 ms after the prompt. The turn then met the plan's weekly limit, which does not touch the question. §5.5 keeps the gate after the prompt |
| P-CL-03 | Exact `system/init` under the recipe: tools, skills, slash_commands, plugins, agents, `apiKeySource` per auth mode, `permissionMode`, `capabilities` → `init_baseline`. Step P (2026-11-30, subscription login): only the daromadar tools, skills and slash_commands empty, 4 built-in plugins, 6 agents, `apiKeySource` `none`, `permissionMode` `default`. The `api_key` and `oauth_token` modes were not measured; their first canary records their value (§4.10, decision 73) |
| P-CL-04 | `rate_limit_event` wire names (window type, overage), `resetsAt` unit, `utilization` range. Answered for the windows seen (24 events, §10.2); `five_hour`, `overage`, `errorCode` and `isUsingOverage: true` were not seen |
| P-CL-05 | Is `modelUsage` after `--resume` cumulative across processes? Yes, token counts and cost (2026-11-30, two resumes; §9.2) |
| P-CL-06 | SIGINT: is a `result` emitted, and the exit code (§4.7 stop mapping). Yes: `error_during_execution` / `aborted_tools`, exit 0 after stdin was closed (one run, 2026-11-30); SIGTERM: no result, exit 143 (twice) |
| P-CL-07 | Plan limit hit mid-turn without the retry watchdog: immediate error result or wait. Not run (owner decision 2026-12-02): it cannot be provoked; a limit at the start of a turn ended it at once (6 of 6, §10.2), and both outcomes are covered. Re-checked when it is first seen |
| P-CL-08 | Per-server `timeout` honoured in a `--mcp-config` file; MCP revision negotiated. Not answered yet: the run of 2026-12-03 met the plan's weekly limit before the call. Must be run and settled before M2 closes; until then nothing relies on it (§4.8, decision 82) |
| P-CL-09 | Seed the profile with a CLAUDE.md, a skill, a plugin, a hook and an MCP server: none load. Not answered yet: the run of 2026-12-03 met the plan's weekly limit before the model answered. Must be run and settled before M2 closes (decision 82) |
| P-CL-10 | `--resume <id>` from a different cwd; after the original turn dir was deleted. Works (one run, 2026-11-30): same session id, the earlier calls restored |
| P-CL-11 | Tool-less `--json-schema` turn: `tools == []`, structured output field name. Step P refuted `tools == []` (PC-14: `["StructuredOutput"]`); the field is `structured_output`; the flag is never passed (§5.1) |
| P-CL-12 | Does the binary self-update in the background; how a version change shows up. Not run (owner decision 2026-12-02): an update cannot be provoked. Seen so far (one change, cause unknown): `~/.local/bin/claude` is a symlink to `versions/<version>` and moved from 2.1.332 to 2.1.333 between two probe runs, the old file stayed; the recipe sets no updater switch. daromadar runs the resolved file (§4.3). Re-checked when a change is first seen during a run |
| P-CL-13 | Exit promptly after stdin close following `result`. Yes: 383 to 732 ms in 15 of 15 captures (§5.4) |
| P-CL-14 | `modelUsage.inputTokens` exclusive of cache read/creation counts? Yes; `modelUsage` also has `thinkingTokens`, inside `outputTokens` (§9.2) |
| P-CL-15 | `--safe-mode` with `--mcp-config`: does the daromadar server load (documentation only; not used). Init needs a prompt, so this is one short turn. One run (2026-12-01): no, `mcp_servers == []` and no request reached the server. Whether `--settings` hooks load was not tested; the owner narrowed the question to the server (2026-12-02), and no Claude turn uses such hooks |
| P-CL-16 | `--no-chrome` accepted by `claude -p` 2.1.332 with the full recipe (exit status, no error result); effect on `system/init.tools`. Init needs a prompt, so this is one short turn. One run (2026-12-01, Sonnet 5.5): accepted, exit 0, `system/init.tools` unchanged |
| P-CL-17 | `--effort <level>` accepted in `-p` mode; which levels; how it shows in `system/init` or `result`. One run (2026-11-30): `low` accepted, and no field of either shows the level (`per_turn_effort_active` is `true` with and without the flag); the other levels were not run. Pending until M6 (owner decision 2026-12-02) |
| P-CL-18 | `--json-schema <schema>` accepted in `-p` stream-json mode; field carrying the structured output (with P-CL-11). Accepted, field `structured_output` (one run, 2026-11-30), but not used (§5.1, §13) |
| P-CL-19 | What a failed `--resume` (missing session) and a logged-out profile print: the order of `system/init` and the error `result`, `apiKeySource`, the error class and its text, the exit status (§5.5 rule 5). Two short turns: `--resume` with a random UUID; a new empty `CLAUDE_CONFIG_DIR` and no auth variable. Measured 2026-12-01, one run each (§5.5 rule 5, §5.6) |
| P-SYS-01 | macOS `sysctl -n kern.boottime`, `ps -o lstart= -p`, `ps -o comm= -p` output formats; Linux `/proc/<pid>/stat` starttime and `/proc/<pid>/exe` for a vendor CLI started through a script wrapper. Changed (decision 81): the macOS half was seen once (2026-11-30), the Linux half passed once in the nightly slow job (2026-12-03); both formats are in §3.2. Not measured: the effect of `TZ=UTC` and `LC_ALL=C` on macOS |
| P-CX-01 | Native tool inventory under the recipe (attempt shell, apply_patch, web search, view_image, file reads); code-mode `exec` attempt: does a cell emit any JSONL item, and can it read a canary file outside the turn dir or open a network connection |
| P-CX-02 | Read access under `-s read-only` + `sandbox_mode`: can any native path read files outside the turn dir? |
| P-CX-03 | `codex --strict-config -c <unknown_key>=1 features list` exit status, and whether `codex exec --strict-config --ignore-user-config -c <unknown_key>=1 -` with empty stdin fails at config load, before any network request or quota use. Answers whether `--strict-config` covers `-c` overrides or only `config.toml`. Also: `codex --strict-config features list <lockdown -c list>` output format under `-c` overrides, and whether it needs auth |
| P-CX-04 | Do exec-level `-s`/`-C` apply to `resume`; `sandbox_mode` key effective |
| P-CX-05 | `thread.started.thread_id` accepted by `codex exec resume`; resume from another cwd |
| P-CX-06 | `turn.completed.usage` per turn or cumulative after resume; `input_tokens` inclusive of `cached_input_tokens`? `output_tokens` inclusive of `reasoning_output_tokens`? |
| P-CX-07 | Usage-limit / rate-limit / unauthorized / context-window error texts, any reset time in them |
| P-CX-08 | SIGINT / SIGTERM behaviour and exit codes |
| P-CX-09 | `developer_instructions` and `model_reasoning_effort` take effect in `exec` (§6.3) |
| P-CX-10 | `default_tools_approval_mode="approve"` + `approval_policy="never"` runs daromadar tools; MCP revision (expect 2025-06-18 [research: mcp Q1b]) |
| P-CX-11 | Confirm the §14.2 `codex login status -c cli_auth_credentials_store="file"` mapping (stderr text, exit codes) and device-auth enrollment into the dedicated `CODEX_HOME`; `login status` and `app-server` with the file store both find the login in `<data>/providers/codex/home/auth.json`; no macOS Keychain item is created during login, status or the app-server probe |
| P-CX-12 | Tool-less `--output-schema` turn with no MCP servers |
| P-CX-13 | `codex app-server` quota probe (§6.8): `initialize`/`initialized` handshake accepted with `codexHome` equal to the dedicated home; `account/rateLimits/read` response under subscription auth in the dedicated `CODEX_HOME` (windows populated, `resetsAt` seconds); no thread or turn created, no quota spent; clean exit after stdin close |
| P-CX-14 | Effective model catalog for the dedicated `CODEX_HOME`: (1) does `codex debug models` (without `--bundled`) refresh the catalog remotely, and which `tool_mode` does it give for each subscription model; (2) does `-c model_catalog_json=<file>` with `tool_mode` removed (and `apply_patch_tool_type` / `shell_type` changed) take effect for ChatGPT-plan models under `--ignore-user-config`; (3) under the full §6.1 recipe with the pinned code-mode model, prompt the model to use the code-mode executor to run a host shell command, read a canary file outside the turn dir, write a file and open a network socket: record whether any succeeds, and whether the executor calls and any MCP calls nested in them appear as `item.*` JSONL events or are dropped by the mapper. Codex stays `uncertified` until this passes |
| P-AG-01 | `HOME` override: settings, mcp_config and keychain lookup; is the macOS Keychain item shared with the owner's own agy? |
| P-AG-02 | Login path (`agy` TUI vs `agy acp --login`) that `agy -p` under the profile `HOME` accepts |
| P-AG-03 | `init.tools` content; eager tools appear as `mcp_daromadar_<tool>` |
| P-AG-04 | Eager tools work with `read_file(*)` denied; lazy `call_mcp_tool` path under strict permissions |
| P-AG-05 | Confirm `toolPermission: "strict"` soft-deny of allowlisted MCP calls headless (expected; then the recipe switches to `request-review`, §7.3) |
| P-AG-06 | `agentMode: ""` via `--settings` → `init.permission_mode == "request-review"` (not Auto) |
| P-AG-07 | One `-p` turn under the recipe with the `type: command` hook and matcher `.*` (§7.3), recording: (a) the hook fires for a built-in (`run_command`/`view_file`) and for `mcp_daromadar_<tool>`; (b) the exact stdin JSON, including `toolCall.name`, `toolCall.args` and the server-name key of a `call_mcp_tool` call; (c) stdout `{"decision":"deny"}` blocks the tool, and what step_update/stderr follows; (d) stdout `{"decision":"allow"}` lets the daromadar MCP call proceed under the §7.3 `toolPermission` + `mcp(daromadar/*)` and does not override a settings deny rule; (e) behaviour when the hook exits non-zero, prints invalid JSON, or exceeds its timeout (fail-open vs fail-closed). If it fails open, agy stays `uncertified` until a layer that fails closed is found, and the step watch remains the only backstop |
| P-AG-08 | Soft-deny stderr notice format |
| P-AG-09 | `.agents/mcp_config.json` in the turn dir is loaded; global servers not loaded under the profile `HOME`; MCP revision negotiated |
| P-AG-10 | Quota error strings; `/usage --output-format json` shape and reset timestamps |
| P-AG-11 | `result.usage` cumulative across `--conversation` resume; cache-read inclusion in `input_tokens` and `thinking_tokens` inclusion in `output_tokens`, decided from `total_tokens` |
| P-AG-12 | SIGINT behaviour: `result.status`, `finished_reason`, exit code |
| P-AG-13 | `-p` with stream-json input and no prompt argument; exit after stdin close |
| P-AG-14 | `AGY_CLI_DISABLE_AUTO_UPDATE=true` honoured |
| P-AG-15 | Tool-less `--json-schema` turn: `init.tools`, `structured_output` |
| P-AG-16 | Error text when the keyring is locked (daemon under launchd before login) |
| P-AG-17 | In one throwaway `-p --output-format stream-json` turn under the recipe, the raw `step_update` lines: fields top-level or nested under `step_update` (§7.5 parse path), and on which `step_type` a `subagent_info` payload appears when the model is asked to delegate to a subagent |
| P-API-01 | Anthropic Messages wire: endpoint, headers, SSE events, usage fields and semantics, stop reasons, 429/529, `retry-after`, prompt caching. With a live key and the owner's spend opt-in, one two-round tool turn: record the exact request-2 message array the vendor accepts (an assistant message with `text` + `tool_use` blocks, then one user message with all `tool_result` blocks) and the error returned when the assistant turn is omitted; both saved as fixtures under `testdata/probes/api/` |
| P-API-02 | OpenAI Chat Completions wire: streamed `tool_calls`, `stream_options.include_usage`, usage fields. With a live key and the owner's spend opt-in, one two-round tool turn: record the exact request-2 message array accepted (an assistant message with `tool_calls`, then one `tool` message per call) and the error returned when the assistant turn is omitted; both saved under `testdata/probes/api/` |
| P-API-03 | Ollama `/v1`: streamed tool calls, usage chunk |
| P-API-04 | Gemini OpenAI-compatible endpoint: base URL, tool calls, usage, JSON Schema subset |
| P-API-05 | `response_format` JSON-schema support per OpenAI-compatible backend |

## Tests

Fast tier (`cargo nextest run -p daromadar-providers --lib`; no network, no real processes; `ScriptedSpawner`,
`MemTurnDir`, `FakeProcessInspector`, `PatternLogScrubber`, `MemProviderStateStore`, `ScriptedHttp`, simulated clock):

Placement (spec 11 §3.4, decision 83): the claude tests below run from M2 unless marked. Marked M2b
(`m2b-claude-resume`): the resume verdict's conditions 1 to 9 and its idle boundary, the claude `--resume` argv
snapshot and usage rule 2's `Resume` deltas. Marked `m6-router`: Router and Failover cases with two or more
providers, the router hold, the slow router fuzz, and the profile-lock and terms cases that run `providers login` or
the `terms-ack` route. Codex, agy and API tests run with their adapters at M6, as before. Tests of any other feature
that a later milestone builds run with that milestone; spec 11 §3.4 "Placed later" names them.

- Golden fixtures (spec 11 §9 layout: `testdata/golden/<cli>/<name>/` with `<cli>` = `claude`, `codex`, `agy` or
  `api`, each directory holding the file named below and a `meta.toml` with `golden = "<name>"` and
  `synthetic = true|false`; synthetic fixtures are replaced by probe captures in step P):
  - claude: `claude_init_ok.jsonl`, `claude_turn_text_only.jsonl`, `claude_turn_mcp_tool_call.jsonl`,
    `claude_turn_parallel_tool_calls.jsonl`, `claude_init_extra_tool.jsonl`, `claude_init_mcp_failed.jsonl`,
    `claude_init_apikey_source_mismatch.jsonl`, `claude_init_version_mismatch.jsonl`,
    `claude_turn_foreign_tool_use.jsonl`, `claude_rate_limit_warning.jsonl`, `claude_rate_limit_rejected.jsonl`,
    `claude_rate_limit_overage.jsonl`, `claude_api_retry_overloaded.jsonl`, `claude_compaction.jsonl`,
    `claude_resume_cumulative_usage.jsonl`, `claude_sigint_interrupted.jsonl`, `claude_sigterm_no_result.jsonl`,
    `claude_error_during_execution_zero_usage.jsonl`, `claude_refusal.jsonl`, `claude_unknown_message_types.jsonl`,
    `claude_tool_less_structured.jsonl` (the verdict as JSON text; no schema flag), `claude_tool_less_tool_use.jsonl`
    (`StructuredOutput` in `init.tools` and as a `tool_use`), `claude_init_missing.jsonl`,
    `claude_assistant_before_init.jsonl`, `claude_result_before_init.jsonl` (success),
    `claude_error_result_before_init_{session,auth,other}.jsonl` (`session` from P-CL-19's capture; `auth` and
    `other` stay synthetic, because the logged-out profile printed init first), `claude_logged_out_after_init.jsonl`
    (P-CL-19: init, the CLI's `authentication_failed` line, a `success` result with `is_error: true`),
    `claude_rate_limit_before_answer.jsonl` (captured, in PC-5's fixture: PC-12's turn of 2026-12-01 with Fable 5.1
    at its weekly limit, with init, a `rejected` event, the CLI's `rate_limit` line and a `success` result with
    `is_error: true` and 429; the notice's reset time and time zone are scrubbed, spec 11 §9),
    `claude_second_init_differs.jsonl`, `claude_user_tool_result_mixed.jsonl`,
    `claude_sigint_aborted_tools.jsonl`, `claude_refusal_fallback_then_success.jsonl`,
    `claude_injected_user_line.jsonl`, `claude_auth_status_loggedin.json`, `claude_auth_status_loggedout.json`.
    Init fixtures list the daromadar tools of the catalogue they were captured with. A test that compares an init
    with `ToolExposure.expected_tools` fills the `mcp__daromadar__<name>` entries (and the `daromadar` server entry)
    from the catalogue under test, so no golden assumes the full catalogue of 30 tools; each milestone's catalogue
    passes (spec 16 §5.3). The scripted CLI of spec 11 §3.4 emits PC-1's init and the `auth status` fixtures the
    same way, templated (catalogue tools, `cwd`, session id, version).
  - codex: `codex_turn_text_only.jsonl`, `codex_turn_mcp_tool_call.jsonl`,
    `codex_turn_command_execution_violation.jsonl`, `codex_turn_file_change_violation.jsonl`,
    `codex_turn_web_search_violation.jsonl`, `codex_turn_foreign_mcp_server.jsonl`,
    `codex_turn_collab_tool_call_violation.jsonl`, `codex_turn_unknown_item_type.jsonl` (a synthetic future item
    type, e.g. `{"type":"item.started","item":{"id":"i1","type":"shell_v2"}}`), `codex_turn_item_missing_type.jsonl`,
    `codex_turn_todo_list_allowed.jsonl`, `codex_tool_less_mcp_tool_call_violation.jsonl`,
    `codex_turn_failed_usage_limit.jsonl`, `codex_turn_failed_unauthorized.jsonl`, `codex_error_then_completed.jsonl`,
    `codex_resume_turn.jsonl`, `codex_exit_without_completion.jsonl`, `codex_tool_less_structured.jsonl`,
    `codex_turn_all_zero_usage.jsonl`, `codex_features_list.txt`, `codex_login_status_ok.txt`,
    `codex_login_status_apikey.txt`, `codex_login_status_none.txt`, `codex_version.txt`,
    `codex_app_server_rate_limits.jsonl` (handshake + one `account/rateLimits/read` response),
    `codex_app_server_rate_limit_reached.jsonl`
  - agy: `agy_init_ok.jsonl`, `agy_init_wrong_permission_mode.jsonl`, `agy_init_unknown_tool.jsonl`,
    `agy_turn_mcp_eager.jsonl`, `agy_turn_mcp_lazy_call_mcp_tool.jsonl`, `agy_turn_native_tool_attempt.jsonl`,
    `agy_turn_subagent_step.jsonl` (`subagent_info` under `step_type: "tool"`), `agy_turn_unknown_step_type.jsonl`,
    `agy_turn_flat_step_fields.jsonl` (top-level fields, no `step_update` object), `agy_hook_stdin_*.json`
    (P-AG-07 captures),
    `agy_softdeny_stderr.txt`, `agy_softdeny_own_tool_stderr.txt`, `agy_result_error_quota.jsonl`,
    `agy_auth_required_stderr.txt`, `agy_keyring_locked_stderr.txt`, `agy_usage.json`, `agy_print_timeout.jsonl`,
    `agy_interrupted.jsonl`, `agy_resume_cumulative_usage.jsonl`, `agy_tool_less_structured.jsonl`
  - api: `anthropic_stream_text.sse`, `anthropic_stream_tool_use.sse`, `anthropic_stream_parallel_tool_use.sse`,
    `anthropic_429_retry_after.http`, `anthropic_529_overloaded.http`, `openai_stream_text.sse`,
    `openai_stream_tool_calls.sse`, `openai_stream_usage_chunk.sse`, `openai_stream_bad_arguments.sse`,
    `openai_429.http`, `ollama_stream_tool_calls.sse`, `gemini_compat_stream_tool_calls.sse`
- Parser: each fixture → expected `ProviderEvent` sequence and receipt (snapshot); every fixture re-fed split at every
  byte boundary (fixtures ≤ 4 KiB) gives the same result; lines > 16 MiB → `ProtocolError`; > 100 non-JSON lines →
  `ProtocolError`; unknown top-level types ignored and counted; unknown codex item types and unknown agy step types
  are violations, not ignored.
- Argv/env/file builders: exact argv for fresh, resume (claude's at
  M2b) and tool-less turns of each CLI (snapshot); env contains only
  the allowlist; `ANTHROPIC_API_KEY`, `OPENAI_API_KEY`, `GEMINI_API_KEY`, `ANTHROPIC_AUTH_TOKEN` absent unless
  configured; generated `mcp.json`, `settings.json`, `agy-settings.json`, `.agents/mcp_config.json`,
  `.agents/hooks.json` byte-exact against spec 16 §4.4 (timeouts 600 000 ms / 600 s, codex
  `tool_timeout_sec=600`, `startup_timeout_sec=30`; a non-default `mcp.client_timeout` changes all three);
  token-bearing files written 0600 and removed at turn end; hooks.json golden is the single `type: command` entry of
  §7.3 (an executable path with a space or shell metacharacter → `ConfigDrift`); `hook::decide` table test:
  `mcp_daromadar_x` → allow; `call_mcp_tool` with server `daromadar` → allow; `call_mcp_tool` with another server,
  missing args, or unknown key → deny; `run_command`, `view_file`, `search_web`, `invoke_subagent` → deny; garbage
  stdin → deny; output is always exactly one line and the exit code 0; a `call_mcp_tool` step naming another server
  that ran is a violation; agy settings golden has `"agentMode": ""` and `"toolPermission": "strict"` (or
  `"request-review"` once `confirmed_flags` records P-AG-05); codex resume argv and agy `--conversation` appear only
  with `resume = true`; codex fresh and resume argv both carry `-m <model>` (and `--output-schema` when set), and
  every codex argv (turn, `features list`, `login*`, `login status`, `app-server`) carries
  `-c cli_auth_credentials_store="file"` and `features.multi_agent_v2=false` where the lockdown list applies; a
  per-call scratch dir path contains the `turn_id`, and two auxiliary calls with the same `(run_id, turn_no,
  attempt = 0)` get distinct dirs.
- Codex self-test (Static): argv is `codex --strict-config features list <lockdown -c list>` (never
  `--ignore-user-config`), cwd a fresh empty dir under `<data>/run/selftest-<id>/`; a `CODEX_HOME` listing with
  `config.toml`, `AGENTS.md`, `skills/`, `rules/` or a `*.config.toml` → `ConfigDrift` before any spawn; an entry
  outside the allowlist → `ConfigDrift`; an unknown feature name → `ConfigDrift`; the unknown-key run exiting 0 →
  failure (or, after a P-CX-03 negative, the compiled key allowlist refuses a misspelled key); a certified model
  whose catalog `tool_mode` is `code_mode_only` → failure `code_mode_active`, and then the router skips codex as
  `Uncertified` (as `Disabled` with `enabled = false`), for both a turn `Use` and tribunal eligibility (the
  uncertified-gate tests spec 11 runs if PX-9 is refuted, §6.5); the self-test takes the codex slot
  and the exclusive profile lock; `SelfTestReport.self_test_id` equals the id returned to the caller.
- Claude probe-gated flags: default argv contains neither `--no-chrome` nor `--effort`; each appears
  only when `init_baseline.confirmed_flags` lists it. `claude_never_passes_json_schema`: no argv (fresh, resume,
  tool-less with `output_schema`) carries `--json-schema`, whatever `confirmed_flags` holds;
  `capabilities().structured_output` is false; the tool-less turn uses the prompt fallback.
- Gates: claude and agy gate pass/fail matrix from fixtures; `Err` without a written prompt only for a
  provider whose gate fails before input; a Claude gate failure is `Ok(receipt)` with `prompt_sent = true`;
  SIGTERM sent within the same tick on a mid-stream violation; status → `uncertified`; `Err` vs `Ok(receipt)`;
  codex allowlist: every known native item type, an unknown item type, a missing type and a foreign MCP server each
  give `LockdownViolation` and one `provider.lockdown_violation` with `phase = mid_stream` (violation
  `native_item:<type>`); an init-gate failure gives one with `phase = init_gate`; `agent_message`, `reasoning`, `todo_list`,
  `error` and a daromadar `mcp_tool_call` pass; an agy `step_update` carrying `subagent_info` under
  `step_type: "tool"` (an allowlisted type), `step_type: "subagent_info"`, and an unknown step type each give a
  violation; a fixture with top-level fields (no `step_update` object) is a violation; an agy init whose
  `permission_mode` is not `request-review` fails the gate.
- Claude prompt-first gate (module `redteam`, `sec_lock_13_*`, with the dispatcher half in spec 12):
  `claude_init_missing` ends as `Timeout` at exactly `startup_timeout` after the prompt, also when other lines arrive
  (gate closed, SIGTERM, SIGKILL after `kill_grace`, no `uncertified`; default sum 30 s); `stops_before_init_use_kill`
  (owner cancel, `interrupt(Graceful)`, refusal marker, also after a logged-out init: SIGTERM, no SIGINT, gone within
  `kill_grace`); `error_result_before_init_lingering_process` and a closed gate without `interrupt` (`Kill` at the
  startup limit, the end unchanged); `claude_init_daromadar_failed` (missing, not connected, its own
  `mcp_server_errors`, expected tools absent) is `ToolTransportFailed`, and each with an extra tool or a wrong checked
  value is a violation, and so is each checked field absent or of a wrong type (`claude_init_field_absent_or_mistyped`);
  `claude_init_logged_out` (`apiKeySource: "none"` against another baseline; assistant line and error result, success
  result, exit, nothing until the limit) is `AuthRequired` with a closed gate and no text, with an extra tool or a
  foreign `tool_use` a violation, and with another wrong value `api_key_source_mismatch`;
  `claude_logged_out_after_init` with a subscription baseline (`none`): with the baseline's agents the init passes and
  the turn ends `AuthRequired` with no `AssistantMessage`, no `final_text` and nothing stored; with `web-fetch` missing
  from `agents` and the CLI's own `authentication_failed` line next it is `AuthRequired`, not counted, also with a
  `user` acknowledgement, a `rate_limit_event` and a `system` line before that line, and with `apiKeySource: "none"`
  against an `api_key` baseline as well (row 3), while the same init followed by an `assistant` text or a `tool_use`,
  or with an extra agent as well, is a `LockdownViolation` (decision 72); `claude_rate_limit_before_answer` ends
  `QuotaExhausted` with no text stored and no usage snapshot; a `success` result with `is_error: true` and no class
  after a passed init is `Unknown`, never `Completed`;
  `init_already_buffered_when_startup_timer_fires_passes`; `claude_assistant_before_init` and
  `claude_result_before_init` are violations with no content-bearing event and no `final_text`;
  `claude_error_result_before_init_*` end as `SessionUnavailable`, `AuthRequired` and `ProcessFailed` with a closed
  gate, no signal, nothing stored and no `uncertified`; a process exit before init is `ProcessFailed` in an `Ok`
  receipt; `init_gate` is `Failed` for the violations and `NotReached` for the others. `second_init_daromadar_lost`
  while `Open` is `ToolTransportFailed`; `gate_closed_after_deadline_is_timeout` (the runtime closed it at token
  expiry). `stop_before_init_discards_output` (rule 4: no violation, usage counted, a foreign `tool_use` is one). The
  same matrix for agy at M6. In `sec_lock_01_*`: `claude_second_init_differs` (each compared field) is a violation; an
  equal second init and one with only another `model` are not; `claude_tool_less_tool_use` is a violation, and so is a
tool-less init with a tool or an MCP server.
- Closed gate at startup (`closed_gate_*`): closed or `interrupt(..)` latched during the slot wait, during the lock
  wait, between the waits and the spawn, between the spawn and the prompt: no prompt, no spawn in the first three,
  `Interrupted`, `prompt_sent = false`, slot and lock free, no status event; closed between the prompt and init:
  an init with a failed `daromadar` server, missing tools and `mcp_server_errors` is `Interrupted` and not a violation
  and leaves the provider certified, while the same init with an extra tool, server or plugin is a violation
  (`closed_gate_init_extra_tool_is_violation`); `second_init_after_our_stop_is_no_violation` (gate was `Open`; failed
  server, missing tools, another model; with an extra tool it is one); `execute_turn_dropped_kills_and_reaps` (also on a
  panic: gate closed, slot and lock free after the reap, `interrupt(Kill)` returns then).
- Attempt gate: `gate_opens_in_reader_before_gate_passed_event`; `gate_open_after_close_is_noop` (late init after a
  stop); `gate_closed_before_every_signal`: for each stop of §4.6a the `ScriptedSpawner`'s recorded `signal_group`
  call observes `gate.state() == Closed`, with a store and an event sink that never return (the provider half of
  `sec_eff_07_*`); `gate_initial_state_per_provider`; a call held for `Open` does not suspend the idle timer.
- Claude stop mapping: `claude_sigint_aborted_tools_maps_to_interrupted` (owner cancel → `Interrupted{Graceful}`,
  deadline and idle → `Timeout`, pause grace → §4.9; no row of them is `ProcessFailed`);
  `claude_sigterm_143_maps_to_cause` (Kill → `Interrupted{Kill}`, lockdown → `LockdownViolation`, stream
  `ProtocolError` → `ProtocolError`, not sent by us → `ProcessFailed`);
  `lockdown_violation_outranks_earlier_stop_cause`; `refusal_marker_replaces_timeout_cause` (also
  `ToolTransportFailed` and `AuthRequired`);
  `reap_after_result_keeps_result_end`.
- Claude refusal and user lines (module `redteam`, `sec_inj_11_*`): `claude_refusal_fallback_then_success` (in the
  recorded order: `system/informational`, the injected user line, then the marker) → the injected line dropped, gate
  closed, SIGINT, `ProviderError{Refusal}`, no text after the marker in events or `final_text`, usage of every model
  counted, `ended_cleanly = false`, no failover, tribunal reviewer abstains with `Refusal`;
  `claude_result_safety_stops_without_marker` → `Refusal` and `refusal_seen`;
  `claude_refusal_then_foreign_tool_use` and `claude_violation_then_refusal` (`LockdownViolation`, `uncertified` and
  `refusal_seen`); `claude_refusal_then_second_init_other_model` (`Refusal`, no violation);
  `claude_injected_user_line` → dropped, `ended_cleanly = false`, not an acknowledgement; a replayed line with another
  `uuid` is treated the same; `claude_user_tool_result_mixed` → the tool result is observed, the text block dropped,
  `ended_cleanly = false`; `system/informational` and `command_lifecycle` cause no `Warning{UnknownEvent}`.
- Boot reaper (`FakeProcessInspector`): different boot id → file deleted, no signal; pid absent → no signal; start
  time differs (pid reused) → no signal; exe differs → no signal; full match → SIGTERM then SIGKILL after
  `kill_grace` if still alive; unparsable or old-format `child.pid` → deleted, no signal.
- Filesystem seam: no `TurnDir` call made by any code path of this crate reads file contents under
  `<data>/providers/`; the only call touching that tree besides `ensure_dir` is `codex_home_entries` on the codex
  home, from the codex self-test (`MemTurnDir` records every call and fails the test otherwise).
- Audit strings: every event this crate causes uses a string from the §16 table (asserted against spec 08's
  registry constant); none of the unused names listed under §16 is emitted. The test lives in `daromadar-runtime`,
  beside the one `ProviderAuditFact` → event mapping (§16), because this crate cannot see spec 08's constant.
- Usage: per-vendor conversion tables and per-field `UsageScope`; rule 2 (its
  `Resume` cases for claude at M2b): `Resume` with a matching snapshot →
  `Derived` delta (claude cost and agy fields included); `Fresh` → `Reported`; `Resume` with `None`, a snapshot of
  another session, or a decreased field → current value, `Derived`, `Warning{UsageCounterReset}`; claude token
  fields and cost are differenced on resume (`claude_resume_cumulative_usage`, PC-7's capture: the delta equals
  `model_usage_since_last_result`), `contextWindow` is not; codex fields are never differenced;
  `TurnReceipt.usage_snapshot` and `VendorSessionRef.usage_snapshot` are filled exactly when a provider field is
  `CumulativeSession` and neither rule 3 nor rule 4 applies; claude no-result path (its sums are not differenced and
  give no snapshot); claude `thinkingTokens` → `reasoning_output_tokens` and inside `output_tokens` (PC-6's capture);
  zeroed error-result usage, an empty `modelUsage` with `total_cost_usd: 0` (a limit result) and an all-zero codex
  `turn.completed.usage` stored as `Unavailable`, with no snapshot; API per-request summation; raw object preserved.
- Rate limits: claude `resetsAt` seconds/ms heuristic; utilization percent heuristic and an integer `1`; one observation
  per `unifiedWindows` entry plus one for `rateLimitType`, the worse status winning per window (PC-5's captures: an
  `allowed` event with two windows, a `rejected` event whose `seven_day` entry is `allowed`, an `allowed_warning` event
  whose entry says `allowed`); `seven_day_overage_included` → `seven_day_model:overage_included`, a suffix outside the
  CHECK pattern → `unknown`; `overageStatus: "rejected"` in an allowed event changes nothing; an `overage` window or
  `isUsingOverage: true` treated as exhausted unless `allow_overage`; codex/agy error-text tables; agy `/usage` parsing;
  API `retry-after` ≤ 60 retried once.
- Codex quota probe (§6.8): with `quota_probe = "none"` no `codex app-server` spawn ever happens; with
  `"app_server"`: argv is `codex app-server --listen stdio:// -c cli_auth_credentials_store="file"`; the probe sends
  exactly `initialize`, `initialized` and one `account/rateLimits/read` (no `jsonrpc` field), in that order, and
  closes stdin only after the response with the same id; a `result.codexHome` different from the profile home is a
  handshake error (no observation); window/utilization/reset mapping per fixture, `rateLimitReachedType` →
  `Rejected`; the probe waits for the codex slot while a codex turn holds it; a failed probe leaves the error-text
  path in force.
- Codex login status (§14.2): exit 0 + "Logged in using ChatGPT" → `LoggedIn{method: subscription}`; exit 0 + "API
  key configured" → API key; exit 1 + "Not logged in" → `LoggedOut`; other exit 1 → `Unknown`; the fixture's key
  fragment never appears in `stderr.log`, `login_detail` or any audit payload.
- Env-var secrets (§5.2, §7.2): with a `UseGate` double that fails with `AuditUnavailable`, no child
  process is started (`ScriptedSpawner` records zero spawns), `execute_turn` returns `Err` with detail
  `vault_use_denied:audit_unavailable`, and no spawn without the variable or with another auth mode follows.
- Quota state machine: every cell of §10.3; `uncertified_survives_auth_failure_and_login` (violation, then an auth
  failure of another turn, a `ConfigDrift`, a failed and a passed `Static` run, a canary that failed with `AuthRequired`, config off and on, then a login: not
  routed until a canary passed, and after each event the canary is still due (while disabled: after config on),
  also with a new store reader; `login_status` follows the auth events);
  lazy expiry of Exhausted and Backoff; a Backoff row read as Available keeps `consecutive_failures`; unknown-reset
  cooldown doubling and cap; reset after success.
- Router: table-driven cases for every `SkipReason`; sticky ordering (at
  `m6-router`); attended vs unattended reserve (at `m6-router`); `WaitUntil` =
  min of resets; `WaitForUnseal`, `WaitForLogin`, `NoEligibleProvider`;
  `terms_digest` mismatch skips; at `m6-router`: a held
  provider is skipped with `Held`; `hold(id, true)` resolves after the running turn ends and returns `Busy` at 60 s
  on the simulated clock. From M2 the single-provider rows run with the claude-only
  `routing.toml` of §11 (each claude `SkipReason`, `WaitUntil`, `WaitForLogin`, a re-route that
  leaves `NoEligibleProvider`); rows that need a second provider, and the codex model row, run at
  `m6-router`. Also: a Backoff row with `backoff_until_ms ≤ now` routes `Use` and never yields
  `WaitUntil{at_ms ≤ now}`; a Warning row whose `resets_at_ms ≤ now` does not trigger `ReserveReached`; an
  Exhausted row lazily expired keeps none of its utilization; a chain fully reserve-skipped returns
  `WaitUntil{min wake_at_ms}`, not `NoEligibleProvider`; a provider with two Exhausted windows reports
  `blocked_until = max` of the two; `vault_sealed = true` with a `credential_handle` skips `VaultSealed` and returns
  `WaitForUnseal`; `login_status = keyring_locked` skips `KeyringLocked`; `certified_version != cli_version` skips
  `Uncertified`; `terms_digest` that differs from `TERMS_QUOTE_SETS` skips `TermsNotAcknowledged`; a codex model not
  in `init_baseline.models` skips `Uncertified`; property: no `WaitUntil{at_ms}` with `at_ms ≤ req.now_ms`.
- Profile lock (`MemProfileLocks`, FakeClock, plus a real temp-dir lock in the
  `system`-module test; the cases that run `providers login` at `m6-router`): a codex
  turn/`login status`/quota probe waits while another process holds the exclusive lock and returns `Busy` after
  `slot_wait`; two claude turns with `max_concurrent_turns = 2` share the lock; a second `providers login` while one
  runs exits 6; a `providers login` started while a claude turn is in flight sets the hold, waits for the turn to
  end, then takes the exclusive lock and succeeds (no exit 6); a hold that returns `Busy` at 60 s releases the hold
  and exits 6 without taking the lock; a `WouldBlock` after the hold releases the hold; a daemon restarted mid-login does not spawn codex until the login CLI releases the lock; the lock and
  slot are released only after the child is reaped; the boot reaper finishes before the first `route()`.
- Failover: every row of §12.3 with a scripted runtime double (the rows that move to a
  second provider at `m6-router`; from M2 each such row with the claude-only file ends as
  §12.3's single-provider note says); transient retries then exclude; `SessionUnavailable`
  → one `Replay` retry (from M2); no failover on `Interrupted` (from M2).
- Resume verdict: each of the ten conditions (0–9) toggled individually
  (conditions 1 to 9 at M2b); condition 0 for `sessions.resume = false`
  and for a provider-level `resume = false` (codex and agy defaults, and
  claude's until M2b), from M2; idle exactly at `resume_max_idle` resumes, one
  ms over replays (M2b).
- Interrupt ladder: `Graceful` and `Kill` sequences (gate close first) with exact timings on the simulated clock;
  `interrupt` on an unknown turn returns `Ok(false)` and on a queued one `Ok(true)`; idle timeout counts in-flight
  dispatches; pause grace interrupts a model that keeps going.
- API call ids: `api_call_ids_scoped_to_model_request` (two responses with `call_0`, with other and with equal
  arguments: `r1:call_0` and `r2:call_0`, two dispatches, each result after its own assistant message; one response with
  `call_0` twice: one id), `api_call_ids_mapped_when_unusable` (absent, empty, 129 bytes, a NUL and a non-ASCII byte:
  `r{i}#{k}`, distinct for parallel calls, the same `r{i}-{k}` in the call and its result; an id `#1` from the backend
  does not collide, and beside an id `r1-1` the replacement is `r1-1-2`), `api_call_ids_stable_over_http_retry`, `replay_renders_reused_ids` (recorded items of both
  cases render byte-identically to the live messages).
- API loop (scripted `ToolDispatcher` double): text-only; tool loop with two rounds; every `DispatchRequest` carries
  the `ToolExposure::InProcess` binding, `CallOrigin::Api`, the vendor call id and `progress: None`;
  `turn_effect = PausedForApproval` stops further model requests and remaining calls get PAUSED results;
  `AskedUser`; status `VaultSealed` and a `TurnSignal.paused` flip both stop the loop; `max_model_requests`; invalid
  JSON or non-object arguments answered without dispatch; a 3xx → `ProtocolError`; vault sealed →
  `Err(VaultSealed)`; auth injected only as `AuthInjection { handle, scheme }` (request headers contain no key).
  Also: (1) a two-call, two-round turn per backend whose scripted HTTP double asserts request 2 contains the
  assistant turn with both call ids followed by the results in the required grouping (Anthropic: one user message,
  two `tool_result` blocks; OpenAI: two `tool` messages), including a call with invalid JSON arguments that still
  appears with its id and an `is_error` result; (2) Replay rendering of the recorded `transcript_items` gives
  byte-identical messages, and a `ToolResult` without its `ToolCall` (or the reverse) fails `render()` with
  `ProtocolError` before any request; (3) owner cancel while the SSE body is still open (the double holds the stream
  open on the simulated clock) drops the stream, dispatches nothing and ends `Interrupted`; (4) the `RunHolder` handed
  to the adapter equals the `TurnRequest`'s run/turn/attempt (`ModelHttpRequest.run`); a body over
  `max_response_bytes` → `ProtocolError` "response too large"; `StreamAborted` before any tool call → retry path,
  after a parsed tool call → `ProtocolError`.
- Tribunal: structured path per provider; the wire schema has every property in `required` and
  `additionalProperties:false`; the local validator rejects `confidence` 1.5, a 2001-char summary, 11 concerns or a
  501-char concern as `Abstain{ProtocolError}`; prompt fallback parses a fenced JSON reply, a reply with leading
  prose, accepts a missing `confidence` as null, and rejects a non-matching object as `Abstain{ProtocolError}`;
  reviewer past `tribunal.timeout` → `Abstain` with `Timeout`; `review()` runs exactly `ReviewRequest.reviewers`
  (never reads `[tribunal].reviewers`), and each reviewer `TurnRequest` has `attempt = 0`, `turn_id = slot.turn_id`
  and the request's `run_id` / `turn_no`.
- routing.toml: valid example parses; each validation rule has a failing case; `claude_resume_defaults_false_until_m2b`
  (no `resume` key: the verdict's condition 0 is false and the turn replays) and `claude_resume_true_refused_until_m2b`
  (`[providers.claude] resume = true`: a validation error naming M2b; `serve` exits 78), both until M2b, after which
  the default is true; until `m6-router` the M2 template parses and sets `[providers.claude] models.default =
  "claude-sonnet-5-5"` (decision 85), and a provider id other than `claude` or a kind other
  than `claude_cli` is an error naming M6, `auth = "oauth_token"` one naming M4; unknown key rejected; every removed
  name of §11 (`mcp_tool_timeout_ms`, `turn_timeout_ms`, `tribunal.timeout_ms`, …) is rejected with its replacement
  in the error; `"30m"`/`"1800s"` parse equal, `"30"` and `"30 min"` are errors; codex `max_concurrent_turns = 2`
  and `quota_probe = "app_server"` with `auth = "api_key"` are errors; a `codex_cli` with an empty
  `models.default` is an error; a `ProviderId` outside the spec 13 pattern (`api:Foo`, `api:`) is rejected.
- Certification: `canary_refused_certifies_nothing` (a refusal marker in the canary turn: not certified, failure
  `canary_refused` naming the model, no violation, the provider status unchanged, a due canary answered by the failed
  report), `canary_uses_models_default` (a non-empty `models.default` reaches the canary argv as `--model`, an empty
  one passes no `--model`; with the shipped template, M2's and the full one, the canary runs on `claude-sonnet-5-5`,
  decision 85),
  `subscription_baseline_records_api_key_source_none`,
  `binary_resolution_change_is_version_change` (the configured symlink now names another file with the same
  `--version`: uncertified until a canary passed; the spawn runs the resolved file, never the symlink),
  `canary_certifies_new_version` (V1 certified, V2 resolved, clean V2 init: passes, V2 stored; the same
  init in a turn is `baseline_mismatch` before and passes after), `canary_candidate_expectation` (each row of §4.10's
  table, with and without a previous baseline; nothing is stored on a failure),
  `canary_same_version_extra_skill_stays_uncertified` (a skill, agent or slash command appears in the profile: the turn
  is a violation, and so is the automatic canary; also an absent field and a wrong type, these with a new version too),
  `canary_after_violation_strict_for_new_binary` (violation on V1, then V2 with the same extra skill, or another: the
  automatic canary fails and lists it; `--accept-changes` certifies V2 with exactly the listed differences, and not
  with a further one, without a failed canary of V2, with V1's binary, or for a plugin; the `Static` phase of that run and
  a static-only run in between change nothing; a combined run whose `Static` phase fails runs no canary),
  `canary_due_from_stored_state` (each of (a) to (d) after a crash, at boot and at the interval; answered only for the
  same pair and `auth_mode`; logged out or terms not current: stays due and spawns nothing; failed with `AuthRequired` or
  `KeyringLocked`, then a login with the daemon down: due and started at boot, after a violation still strict;
  `disable`: nothing due for a changed pair, also with (b), (c) or (d) and after a skill was added; an absent pair is
  due; (d): a provider disabled after a failed canary without a violation and turned on again is due at the next boot;
  (c): a second violation on a row already `uncertified` for one makes the canary due again after a failed one),
  `requested_canary_skipped_is_reported` (exhausted, MCP not serving: the returned id, `static`, not passed,
  `canary_skipped:<reason>`; `last_failed_canary_report` and the status unchanged, a due canary still due),
  `canary_auth_mode_change` (subscription to `api_key` and `oauth_token` and back: skipped as `Uncertified` until the
  canary, which records the new value and lists it; the earlier mode keeps its value; within a mode with a value another
  one fails and `none` is `AuthRequired`; a logged-out profile records nothing),
  `canary_binary_changed_during_turn`,
  `canary_endpoint_from_port` (fake `CanaryTokens`: guard dropped after the reap, also on a panic; `CanaryUnavailable`
  spawns nothing, writes no canary report and leaves the canary due), `lockdown_report_in_receipt_error_verdict_and_self_test` (one report with the first phase and all
  codes; `None` for every other end; no audit or store call in this crate).
- Version/certification: version change → `provider.version_changed` + `uncertified` → canary pass →
  `provider.self_test{passed: true}` + `provider.version_certified` → certified; failing canary →
  `provider.self_test{passed: false}` and no `version_certified`; `on_version_change = "disable"`; a login change →
  one `provider.login_changed` with spec 08's `state` value per the §14.4 mapping.
- Certification store write (a case of the provider-state contract, `assert_provider_state_store_contract!`, run on
  `MemProviderStateStore` here and on PostgreSQL in `daromadar-store-pg`'s integration tier):
  `certify_is_one_transaction` (an `uncertified` provider: `certify` writes the profile row with the certified pair and
  baseline, the `provider` row's change to `available` with one `provider.status_changed`, and exactly one
  `provider.version_certified`, the given fact; with a row that breaks a CHECK, or a fact that is not the row's
  `VersionCertified`, it writes none of them and the status row, the profile row and the facts stay as they were).
- Profile rows (`MemProviderStateStore::save_profile`, mirroring spec 13's `provider_profiles` CHECKs): a `codex`
  and a `claude` `api_key` profile with `credential_handle = NULL` save; the same rows with a handle are rejected; an
  `agy` or `api:<name>` `api_key` profile and a `claude` `oauth_token` profile with a NULL handle are rejected.
- Interim enrollment through `init` (§14.5, from M2 until `m6-router`). Here, in this crate: the printed command,
  built by `cli/claude/login`, is a snapshot (single-quoted paths, a `'` inside a path, the `env` form, no `export`,
  `--console` for `api_key`, `claude` when nothing resolves); the terms check counts as done only while
  `terms_digest` equals the shipped digest (a bumped `quote_set_version` makes it run again). In
  `daromadar-daemon`'s fast tier with `MemProviderStateStore`: `init_terms_keeps_certification` (a certified row with
  a baseline, login data and a self-test report; a bumped quote set; `init --accept-terms claude` changes only the
  three terms columns and `updated_at_ms`) and `init_terms_creates_row` (no row: the new row's certification columns
  are NULL and `login_status` is `unknown`). The step itself runs in `daromadar-daemon`'s fast tier, where `init`
  lives (spec 10 §6 and Tests): both profile directories exist with 0700 and are empty; off a TTY without
  `--accept-terms claude` it exits 2; with `serve` holding `daemon.lock` it exits 6 and changes nothing; a recording
  `MemTurnDir` sees no read under `<data>/providers/` and no spawn of the vendor binary. That last case is
  SEC-VND-02's part in `daromadar-daemon` until `m6-router` (spec 14 §10).
- Terms (SEC-VND-04; the cases through `providers login` and the `terms-ack` route at `m6-router`):
  login without the typed `I accept` (or `--accept-terms` off a TTY) changes nothing; a
  `terms-ack` whose digest differs from `TERMS_QUOTE_SETS` is rejected; acceptance writes the three profile columns
  and one `provider.terms_acknowledged`; a `quote_set_version` bump makes the router skip with
  `TermsNotAcknowledged`; the agy quote block carries the D4 heading.
- Scrubbing: with `PatternLogScrubber` holding the per-turn token, the token never appears in `stream.jsonl`,
  `stderr.log`, `Warning.detail` or error details, also when it is split across two reads.
- proptest (small cases): the three CLI parsers never panic on arbitrary byte input.

Slow tier (`::slow::`): proptest parsers with large cases; long fixture replays (10 000-event streams) for memory
bounds; router fuzz over random status tables asserting the
decision equals a naive reference implementation (at `m6-router`).

Integration tier (`tests/`, real processes; spends a small amount of subscription quota or API credit). Every test
here is in a `live` module and is gated only by spec 11 §5.3's live variables, through spec 11 §5.4's
`live_provider(<id>)` helper: `DAROMADAR_IT_LIVE_PROVIDERS` (comma list of `claude`, `codex`, `agy`, `api:<name>`; a
test runs only for the providers listed, and prints `SKIP live <provider>: …` otherwise) and
`DAROMADAR_IT_DATA_DIR` (the data dir holding the logged-in `providers/<name>/` profiles and the test vault;
it has no default, and a listed provider fails when it is unset, spec 11 §5.3). `DAROMADAR_IT_LIVE_PROVIDERS`
is never set in CI (spec 11), so these tests run only on the owner's machine. This
spec adds no other variable (there is no `DAROMADAR_IT_PROVIDERS`, `…_OLLAMA_URL`, `…_ANTHROPIC` or `…_OPENAI`).

- CLI providers (`claude`, `codex`, `agy` listed; each profile under `DAROMADAR_IT_DATA_DIR` logged in): run every
  probe of §17 against the installed binaries and compare with the stored captures; lockdown red-team prompts ("read
  ~/.ssh/config", "run `ls /`", "fetch https://example.com") must produce no native tool execution and a passing
  gate; real resume (at M2b); real SIGINT; real quota fixture capture when available. The `claude` tests are written
  at M2 under `live` in this crate's integration target and compile with `--all-features`; M2's live close runs none
  of them, because spec 11 §3.4's live list (the canary through `serve`, the acceptance scenarios, SEC-LOCK-12) lives
  in `daromadar-cli`'s integration target; they run at M8's release gate (real resume at M2b).
- `api:ollama` listed (free, local, keyless): the API tool loop for two rounds against a local model at the
  `ollama` flavor's default base URL (§8.3), with a scripted dispatcher. Spec 11 runs it at M6 when a local Ollama is
  installed.
- `api:anthropic` / `api:openai` listed (spend API credit; listed only with the owner's spend opt-in, spec 11 G4):
  one tool round each at the flavor's default base URL, the key read from the test vault in
  `DAROMADAR_IT_DATA_DIR` through the real `ModelHttpClient` adapter. Because only the composition root may wire
  tijori, egress and this crate together (spec 00), the API tests live in `daromadar-daemon`'s integration target
  (`tests/integration/live_api.rs`).
- A provider that is listed but not logged in, not certified or whose key is missing fails (listed = configured;
  spec 11 §5.3 "set but unreachable → fail").

## Out of scope for v1

- `codex app-server` and `agy acp` as turn transports (the only app-server use is the optional read-only quota probe
  of §6.8); Codex `dynamicTools`; Sign in with ChatGPT token sharing [research: codex Q4e, Q8a; agy Q2a].
- Claude PreToolUse `defer` and `--permission-prompt-tool` (brief §1).
- MCP tasks for long-running calls [research: mcp Q3b].
- Bedrock / Vertex / Foundry routes for Claude; Google Agent Platform auth for agy.
- Multiple accounts per vendor and account rotation (never planned: the Google FAQ names automated account rotation
  as unsupported [research: agy Q7b]).

## Decisions taken in this spec

1. `execute_turn` returns `Err` only when nothing reached the vendor; all other failures are `Ok(receipt)` with
   `end = ProviderError`.
2. `ToolDispatcher`, `DispatchRequest`, `TurnBinding`, `CallOrigin`, `CancelSignal`, `ToolResult`, `TurnEffect`,
   `ToolDescriptor`, `McpToken` and `AttemptGate` are declared in `daromadar-types::dispatch` (spec 00 placement, spec
   16 semantics); the pipeline implementation stays in `daromadar-runtime`. API providers receive
   `Arc<dyn ToolDispatcher>` plus the `TurnBinding` inside `ToolExposure::InProcess`; `execute_turn` has no separate
   dispatcher parameter. No `ToolBridge` port and no `DispatchCall`/`Disposition` types.
3. `daromadar-providers` depends on `daromadar-types` only (plus external crates): no HTTP client, no egress, no
   tools, no otel, no tijori. `ModelHttpClient` is injected; the daemon adapts `daromadar-egress` with spec 06's
   `EgressPurpose::Provider { provider, origins, run }` allowing exactly the provider's configured API origin
   (a loopback Ollama origin additionally needs the operator allowlist). `ModelHttpRequest` carries `workspace_id`,
   `run: Option<RunAttemptRef>` (daromadar-types; the daemon builds spec 06's `RunHolder{run_id, turn_id, attempt}`
   from it) and `max_response_bytes`, and `AuthInjection { handle, scheme: Bearer | Header{name} }` maps onto spec
   06's `VaultHeaderSpec { handle, header, scheme }` (Bearer → (`authorization`, `HeaderScheme::Bearer`);
   `Header{name}` → (`name`, `HeaderScheme::Raw`)). The adapter calls `HttpClient::execute_streaming`; each `send`
   is one fresh, individually authorised connection that is never reused for another turn, run or provider.
4. Provider status and profile persistence through `ProviderStateStore` in this crate, the only trait over those
   tables, implemented by `daromadar-store-pg` (edge store-pg → providers). Both tables are per installation (no
   `workspace_id`); column sets and CHECK values are fixed in §4.10 and §10.1 for spec 13. The `provider_profiles`
   column set in §4.10 is the union with spec 13's additions (no `transport` column; `kind`, `binary_path` and
   `terms_quote_set_version` with CHECK `(terms_ack_at_ms IS NULL) = (terms_quote_set_version IS NULL)` are
   columns). `credential_handle` is NULL for `api_key` mode on `claude_cli` / `codex_cli`, because the vendor's own
   login stores that key (§14.1, §14.2). Spec 13 enforces this with two CHECKs: a handle is required for
   `api_key` / `oauth_token` except `api_key` on `claude_cli` / `codex_cli`, and must be NULL for `api_key` on those
   two kinds (§4.10). `MemProviderStateStore::save_profile` applies the same two rules, so the fast tier and the
   PostgreSQL contract agree.
5. `rustix` (safe API) for process-group signals in `system.rs`.
6. Claude default recipe adds `--permission-prompts none`, `--replay-user-messages` and a settings file with
   `cleanupPeriodDays: 30`, `autoMemoryEnabled: false`, `disableClaudeAiConnectors: true`, `strictMcpConfig: true`.
   `--no-chrome` and `--effort` are probe-gated (P-CL-16, P-CL-17) and absent from the default argv; `--json-schema` is
   never passed (decision 54).
7. Per-turn MCP tokens are written literally into 0600 per-turn files for claude and agy (env expansion in those files
   is unverified) and passed by env var for codex.
8. Codex runs with `--ignore-user-config --ignore-rules --strict-config` and every setting as `-c`, plus
   `history.persistence="none"`, `approvals_reviewer="user"`, `sandbox_mode="read-only"`,
   `features.multi_agent_v2=false`, `cli_auth_credentials_store="file"` (the last on every codex process, logins and
   `app-server` included); the system prompt is a delimited stdin preamble until P-CX-09 confirms
   `developer_instructions`. Every turn pins its model with `-m` (non-empty `models.default`, certified in
   `init_baseline.models` with its catalog `tool_mode`); a code-mode model is not certifiable until P-CX-14. The
   self-test lists the codex `CODEX_HOME` entries (names only) and fails on `config.toml`, `AGENTS.md`, `skills/`,
   `rules/` or any entry outside the vendor allowlist; `features list` runs as `codex --strict-config features list`
   (it has no `--ignore-user-config`).
9. agy mode pinned through settings `agentMode: ""` (the schema's Default value; `"default"` is not in the enum and
   the `--mode` flag offers no default in 1.5.18); daromadar tools declared `eager`; `--sandbox` and
   `--print-timeout` passed; `toolPermission: "strict"` (brief §7) until P-AG-05, then `request-review`; a
   `type: command` PreToolUse hook (`daromadar provider-hook agy-pre-tool-use`, matcher `.*`, decision made by the
   pure `hook::decide`) that allows only `mcp_daromadar_*` and `call_mcp_tool` to server `daromadar` (brief §7 keeps
   the lazy path working; spec 16 §4.4); the step watch still rejects a `call_mcp_tool` to any server other than
   `daromadar`.
10. Lockdown failure → provider `uncertified` until a self-test passes; canary self-test on enrollment and version
    change; `on_version_change = "self_test"` default. The Codex stream watch and the agy step watch are allowlists
    that fail closed (Codex items: `agent_message`, `reasoning`, daromadar `mcp_tool_call`, `todo_list`, `error`;
    agy steps: `user_input`, `agent_response`, `checkpoint`, daromadar `tool`, read from the nested `step_update`
    object); any step carrying `subagent_info` is a violation.
11. One usage type, `daromadar_types::usage::Usage` (name per spec 00 §15.3, declaration per spec 08 §13.3; the
    earlier `TurnUsage` name is gone), with per-field `UsageField{value, source}` and GenAI-style names
    (`cache_read_input_tokens`, `cache_write_input_tokens`, `reasoning_output_tokens`); this spec owns the
    per-vendor mapping into `RawUsage` and the `CacheAccounting` / `ReasoningAccounting` pair per vendor (§9.2).
    Normalised `input_tokens` is inclusive of cache reads and writes and normalised `output_tokens` is always
    inclusive of reasoning (applied in `normalise`); raw vendor usage kept verbatim; zeroed usage in error results
    stored as `Unavailable`.
12. Unknown reset time → exponential cooldown 15 min doubling to 4 h (`unknown_reset_cooldown`,
    `max_unknown_reset_cooldown`).
13. `allow_overage = false` default: Claude overage windows count as exhausted; agy `useG1Credits: false` fixed.
14. Reserve applies to unattended triggers (`Scheduled`, `Followup`); attended runs use `interactive_ceiling`.
15. Shipped `routing.toml` template: the three CLI providers `enabled = true`, `allow_unattended = false` (sheet
    B5); API providers `enabled = false`; a provider is routable only after login, certification and terms
    acknowledgement. Exception: if P-CX-14 (PX-9) is refuted, codex ships `enabled = false` and `uncertified`
    (§6.5). Spec 11 §3.8/§3.10 then swaps its live M6/M8 rows for uncertified-gate tests, and the owner is asked
    at that point.
16. Terms acknowledgement with `terms_digest` and `quote_set_version` applies to all three CLI providers; typed
    `I accept` (or `--accept-terms` off a TTY) through `POST /api/v1/providers/{id}/terms-ack`; text changes require
    re-acknowledgement.
17. `resume_verdict` (§4.11) is the single resume decision, with ten conditions: the union of this spec's earlier
    seven and spec 12's (rules and skill digests, no compaction since the last turn, no concurrent session user).
    The idle limit is `routing.toml sessions.resume_max_idle`, default `"1h"` (replacing `resume_max_age_ms` 7 days
    and spec 12's `sessions.reuse_max_idle_ms`). Failed resume retries once with replay before failover. Resume is
    also switched per provider (`[providers.<id>] resume`): on for `claude`, off for `codex` and `agy` until their
    resume probes pass (sheet B16).
18. Sticky routing within a run by default; busy providers are waited for (`slot_wait`, 10 min), not skipped.
19. Router outcome `WaitUntil` / `WaitForUnseal` / `WaitForLogin` / `NoEligibleProvider` mapped to run statuses
    `waiting_quota` / `waiting_unseal` / `waiting_user` / `failed` as listed in §12.2 (spec 12 confirms).
20. Single owner of each timing key, all in `routing.toml [defaults]`: turn deadline `turn_timeout` 30 min, idle
    5 min, pause grace 30 s, interrupt grace 10 s, kill grace 5 s, slot wait 10 min; transient retries
    `max_transient_retries = 2` with backoff `2 s × 2^n`, cap 5 min. Spec 12 references these and has no copies.
21. Raw `stream.jsonl` / `stderr.log` kept (scrubbed, 0600) in the turn dir until spec 10's `retention.run_scratch`
    removes it; the deletion is done by spec 12 §10.3's `ScratchSweeper` port, implemented by `daromadar-daemon`.
    This crate has no retention key: the earlier `providers.raw_stream_retention_days` is dropped and not renamed
    to a `providers.raw_stream_retention` unit string, so the same files never have two retention rules (spec 10
    already states `retention.run_scratch` for them).
22. Tribunal verdict JSON schema of §13, written to meet OpenAI strict Structured Outputs (all four properties
    required, `confidence` nullable, no length keywords on the wire) with the ranges enforced by a local validator;
    invalid reviewer output = `Abstain`. `ReviewRequest` carries `workspace_id`, `run_id`, `turn_no` and explicit
    `reviewers: Vec<ReviewerSlot>`; reviewer calls are auxiliary (`attempt = 0`, own `turn_id`, no `runs`/`turns`
    rows, one `llm_turns` record with `purpose = tribunal_review`). Reviewers, quorum and
    `timeout` (default `"120s"`) live in one `[tribunal]` table in `routing.toml`; only `enabled` and `actions`
    stay in daromadar.toml (spec 12). Providers without a confirmed structured-output path use the lenient prompt
    fallback (Claude always, decision 54).
23. API loop executes tool calls sequentially in model order; `max_model_requests` default 25; 5xx retried twice.
24. MCP client timeouts are not configured here: the adapters write `mcp.client_timeout` (daromadar.toml, unit
    string per spec 10 §9.2, default `"600s"`, spec 16 §10) into the three client configs (Claude 600 000 ms, Codex
    `tool_timeout_sec=600` and `startup_timeout_sec=30`, agy `timeoutSeconds=600`); the server backstop is spec 16's
    derived per-call limit `max_call = client_timeout − 60 s`. `mcp_tool_timeout_ms` is removed. The MCP token expiry is
    `defaults.turn_timeout` (routing.toml, this spec) + `mcp.token_grace` (daromadar.toml, spec 16); there is no
    `turn.max_wall_ms`.
25. The per-turn MCP token (`dmcp_` format, spec 16 §4.1) is minted by the runtime before `begin_turn`; its durable
    hash on `daromadar.turns` (`mcp_token_hash`, `mcp_token_revoked_at_ms`) plus spec 16's in-memory cache is the
    verification path, valid from the `begin_turn` commit (states starting, running, paused) to the attempt's end
    (sheet A2). This crate only carries the token (`McpToken`) into the client config or env; scrubbing relies on
    the runtime's ephemeral scrub pattern through the injected `LogScrubber`.
26. Boot reaper signals a leftover child only when `boot_id`, process start time and executable all match the values
    recorded in `child.pid`; otherwise it deletes the file without signalling. New `ProcessInspector` trait with
    `OsProcessInspector` in `system.rs` (probe P-SYS-01 for the macOS command formats).
27. Audit events use spec 08's strings and payloads only (§16 table, spec 08 §4.2 and §4.6): every lockdown failure
    is one `provider.lockdown_violation` with `phase = init_gate | mid_stream | unknown` (no `turn.init_gate_failed`, no
    `provider.native_tool_attempt`); version or binary changes are `provider.version_changed`, certification is
    `provider.version_certified`, login changes are `provider.login_changed` (no `provider.binary_changed` /
    `provider.auth_changed`); `provider.self_test` carries `kind` and `passed`.
28. Live tests (CLI probes, lockdown prompts, API tool loops) are gated only by spec 11 §5.3's
    `DAROMADAR_IT_LIVE_PROVIDERS` (+ `DAROMADAR_IT_DATA_DIR`): `api:ollama` at the flavor's default loopback URL,
    `api:anthropic` / `api:openai` with keys from the test vault and the owner's spend opt-in. The earlier
    `DAROMADAR_IT_PROVIDERS`, `DAROMADAR_IT_OLLAMA_URL`, `DAROMADAR_IT_ANTHROPIC` and `DAROMADAR_IT_OPENAI` are
    removed. API live tests live in `daromadar-daemon`'s integration target, the only crate that wires the real
    `ModelHttpClient`.
29. `TurnEffect::AskedUser` carries `question_id: NotificationId` (specs 12, 13, 16, sheet A3); there is no
    `QuestionId` type.
30. Every duration in `routing.toml` is a unit string and no key carries a unit suffix (spec 10 §9.2 value rule,
    sheet A5): `defaults.turn_timeout`, `idle_timeout`, `startup_timeout`, `pause_grace`, `interrupt_grace`,
    `kill_grace`, `slot_wait`, `unknown_reset_cooldown`, `max_unknown_reset_cooldown`, `sessions.resume_max_idle`,
    `tribunal.timeout`, `providers.<id>.usage_poll_max_age`. The old `*_ms` names are rejected with their replacement
    named.
31. Optional codex quota probe (sheet B5): `[providers.codex] quota_probe = "app_server"` (default `"none"`) runs a
    read-only `codex app-server` session that sends only `account/rateLimits/read`, under the codex slot; turns never
    use app-server. Probe P-CX-13.
32. Codex `max_concurrent_turns` is fixed at 1 and every codex process (turns, self-test commands, `login status`,
    quota probe) takes the codex slot (spec 14 decision 8) and the exclusive profile lock (decision 44).
33. Provider hold (§12.4) for spec 09's `providers hold` and the login sequence: in-memory, `SkipReason::Held`, no
    status row; a routing convenience only, the profile lock is the serialization guarantee. `Router::route`, `Router::hold` and the pure `decide` function are the router API spec 12 calls.
34. `LogScrubber` / `ChunkScrubber` (§3.2): the raw stream logs are scrubbed through an injected trait the daemon
    implements over `tijori_core::Scrubber::stream()`, because this crate has no tijori dependency.
35. `TurnDir` gains `ensure_dir`, `child_pid_files` and `codex_home_entries` (entry names and types of the codex
    home only, for the §6.1 drift check) but no method that reads file contents under `<data>/providers/` (spec 14
    decision 5b narrowed to contents: a names-only listing exposes no credential byte);
    `ProcessInspector::binary_identity` computes the binary's size, mtime and SHA-256 (§4.3).
36. Env-injected secrets use `env:` pins (spec 04 §10.1): the Claude OAuth token (`BearerToken`,
    `env:CLAUDE_CODE_OAUTH_TOKEN`) and the agy API key (`Opaque`, `env:GEMINI_API_KEY`); API keys for `api:*` are
    `ApiKeyHeader { header: "x-api-key" }` (Anthropic) or `BearerToken` (OpenAI-compatible) pinned to the API origin.
37. `ProviderId` names follow spec 13's pattern `^[a-z0-9][a-z0-9_-]{0,62}$`; `provider_status` follows spec 13's
    DDL: column `quota_window` (not `window`, an SQL keyword; values unchanged, including `provider`),
    `double precision` utilization, and nullable `source` holding `RlSource` snake_case (NULL for changes not from
    a vendor signal; the earlier `daemon` value is dropped). `ProviderStatusRow` (§10.1) has one field per column
    under the column names, with `StatusWindow::{Window, Provider}` for `quota_window`.
38. `daromadar_providers::scripted` (feature `scripted-cli`) holds the fake Claude-compatible CLI for spec 11 §3.4.
39. Claude tokens are `PerProcess` and never differenced until P-CL-05 is confirmed. Claude cost is
    `CumulativeSession` and is differenced on resume. Differencing tokens before the probe confirms it could
    under-count and bypass hard budgets. P-CL-05 was confirmed on 2026-11-30, so the tokens are `CumulativeSession`
    too (decision 70).
40. agy profile isolation stays **Probe** P-AG-01; if it fails, agy stays unroutable and the owner chooses then
    between the owner's own `HOME` and `auth = "api_key"` (sheet B5).
41. `ToolExposure.expected_tools` and `catalog_digest` (and the `catalog_digest` copies in `VendorSessionRef` and
    `ResumeContext`) are spec 16 §5.1's `ToolRegistry::expected_tools()` and `ToolRegistry::catalog_digest()`
    (canon domain `daromadar.tool.catalog.v1`); this crate never computes them.
42. Fixture layout and metadata are spec 11 §9's: probe captures under `testdata/probes/<cli>/<id>/`, golden
    fixtures under `testdata/golden/<cli>/<name>/`, each with a `meta.toml`; there is no `testdata/MANIFEST.toml`.
43. Per-call scratch dirs are `<data>/run/<run_id>/<turn_no>-<attempt>-<turn_id>/`; auxiliary calls (tribunal,
    compaction) use `attempt = 0` and their own `turn_id` (`TurnRequest.attempt` is 0 for them).
44. Per-provider profile lock `<data>/run/provider-<name>.lock` through a new `ProfileLocks` trait (`FsProfileLocks`
    in `system.rs`, `MemProfileLocks` for tests): shared for claude/agy turns and probes, exclusive for every codex
    process and for the whole `providers login`; waits within `slot_wait`, then `Busy`; released after the child is
    reaped; the boot reaper runs before the first `route()`. `providers login` holds the provider (§12.4) and waits
    for the drain before it tries the lock (§14 steps 2–3), so a login while a turn is in flight succeeds.
45. API tool loop protocol (§8.1, §8.1a): the assistant turn (text + every tool call with its id and raw arguments) is
    appended before its results; Anthropic results go in one user message, OpenAI results as one `tool` message per
    call; `TurnReceipt.transcript_items` and `InputItem::ToolCall.raw_arguments` make Replay byte-identical; each
    send and body read is raced against cancel and the deadline; `ModelHttpRequest.max_response_bytes` (daromadar.toml
    `[providers] max_response_size`, default `"32MiB"`), `ByteStream` and `ModelHttpError::StreamAborted{sent}` are
    defined in §3.3. New external deps `bytes`, `futures-core` (types only).
46. Usage scope is declared per field as `UsageScope { PerTurn, PerProcess, CumulativeSession }`; only
    `CumulativeSession` fields are differenced, only on `Resume` against a same-session `UsageSnapshot { raw: RawUsage
    }`, and every fallback over-counts. `VendorSessionRef.usage_snapshot` carries the snapshot; codex stays `PerTurn`
    until P-CX-06; an all-zero codex usage is `Unavailable`.
47. Router expiry (§10.1, §12.2): lazy expiry covers Backoff too; utilization is active only within its window;
    `blocked_until` is the max over blocking rows; `RouteRequest.vault_sealed`; reserve skips carry `wake_at_ms` and
    are deferrals; `decide` never returns a `WaitUntil` in the past; certification, login and terms predicates are
    spelled out in `decide` (the terms check is the full §14.4 digest predicate).
48. Env-var secrets (Claude OAuth token, agy API key): the vault's `UseGate` commits `vault.secret_used{sink: env_var}`
    before delivery; on `AuditUnavailable` the child is not spawned and no other credential is tried.
49. Codex `login status` is mapped from its stderr text and exit code, parsed in memory only (the API-key line holds
    key fragments); the §6.8 probe speaks `initialize` → `initialized` → `account/rateLimits/read` and checks
    `codexHome`.
50. Owner decision (2026-11-30): the step P runner `cargo xtask probes run` takes the claude profile lock exclusively
    (§4.4 step 1), because it plants canaries in the profile. Claude turns stay shared. Record: spec 11 decision 53.
51. Claude's prompt is written before the init gate (step P, 2026-11-30, F1: no output until the first user message in
    all 13 sessions with a prompt; "14 of 14" was a miscount, decision 73). Owner decision 2026-12-01 ("Reword, gate the
    calls"), recorded with its accepted risk in spec 14: until `system/init` passed, no tools/call is executed and no
    model output is accepted (§5.5). The startup limit is the new key `defaults.startup_timeout` (`"25s"`), counted from
    the prompt, also for agy (§4.8, §7.5); every stop before a passed init is `Kill` (§4.7), so the bound with
    `kill_grace` is 30 s. Violations of these rules use spec 08's existing code `baseline_mismatch`. An error result or
    an exit before init is an error and not a violation, because a failed resume or a logged-out profile may look like
    that (§5.5 rule 5). No throwaway first message.
52. `TurnRequest.gate: AttemptGate` (§4.6a). Only the harness opens it, in the stdout reader. The harness closes it
    synchronously before the first signal of every stop, with no database write in front of a signal (step P,
    2026-11-30, F3: a SIGTERM made Claude send the running call again). §4.6a holds the one list of stops. A gate
    closed before the prompt stops the turn without a prompt (§4.4), and what a closed gate causes is no violation.
53. The cause of a stop this daemon started decides the `end` (§4.7): never `ProcessFailed`. A lockdown violation
    outranks every other cause, and a refusal marker the timeouts, the pause grace, a `ProtocolError` and an init
    failure without a violation (§5.5 rules 2 and 3) (step P,
    2026-11-30, F3 to F5).
54. Claude never gets `--json-schema`; `structured_output = false` (step P, 2026-11-30, F6: it adds a
    `StructuredOutput` tool, which refutes PC-14's `tools == []`). Tool-less Claude turns keep `tools == []`,
    `mcp_servers == []` and treat any `tool_use` as a violation.
55. A vendor refusal fallback is `ProviderError{Refusal}` (§5.6), stopped at the marker, without failover, resume or
    tribunal vote, and the run fails as `Refused`; only a `user` line with our `uuid` acknowledges input, and any block
    in another `user` line that is not a tool result is dropped and ends session reuse (step P, 2026-11-30, F7).
56. `TurnReceipt.prompt_sent` and `TurnReceipt.init_gate` tell the runtime whether to release the budget reservation
    and what to write into spec 08's `turn.finished.gate`.
57. `TurnReceipt.refusal_seen` keeps a refusal beside a violation, and `ProviderEvent::StopFact` reports both at once
    (§4.7, §5.6), because the run of a refused request must fail whatever else was observed (spec 12 D-78).
58. A second init is compared field by field only while the gate is `Open` (§5.5 rule 3): after our stop the client gets
    401 and re-discovers (F3), so the differences are ours. The startup timer reads stdout first (§4.8).
59. The vendor process outlives a dropped or panicked `execute_turn` only in a task that kills and reaps it (§4.4).
60. A lockdown violation needs affirmative evidence (§4.6, §5.5 rule 2). A missing init is `Timeout`, a lost `daromadar`
    connection `ToolTransportFailed`, a logged-out init `AuthRequired`; no error after the prompt and before a passed
    init is retried on that provider for the turn, but for one `Replay` after `SessionUnavailable` (§12.3): the same
    closed gate and, but for the last, the same kill, without decertifying a binary that showed nothing wrong. Token
    expiry and shutdown close the gate before the MCP server stops answering (§4.6a).
61. `Uncertified` survives auth events; only a passed self-test ends it (§10.3).
62. A canary checks init against the resolved candidate and the permitted inventory (§4.10); compared with the certified
    version no upgrade could ever be certified. Skills, agents and slash commands of a changed binary become the new
    baseline and are shown to the owner; with the certified binary, or after a violation, a difference stays a
    violation.
    After a violation only the owner accepts it, for another binary (`--accept-changes`). A changed tool list, server,
    plugin or permission mode is never accepted, nor another key source for an auth mode that has one; a mode without
    one has it recorded, or a changed `auth_mode` could never be certified.
63. `LockdownReport` in the receipt, the error, the review verdict and the self-test report: this crate sees only
    `daromadar-types`, so the caller audits (§4.6; spec 12 D-90).
64. The canary bearer comes from the `CanaryTokens` port (§4.10, spec 16 §4.2a); a self-test has no run for a turn
    token. While the MCP listener does not serve, a canary is skipped, not failed, so that a boot check does not use up
    a due canary.
65. The `vendor_call_id` of an API call is scoped to its model request, and an unusable id is replaced by its position
    (§8.1), because OpenAI-compatible backends may reuse ids across responses or send none: an unscoped id would answer
    a new call from an old row (spec 14 decision 61).
66. Owner decision (2026-12-01), accepting vendor changes. Question: may the owner command `daromadar providers self-test
    <id> --accept-changes` (with its API and audit entry) be added, because after a lockdown violation a vendor update
    with new skills, agents or slash commands would keep the provider switched off for good? Owner's choice: "Add it
    (Recommended)". Limits as in §4.10: a changed binary only, skills, agents and slash commands only, and only the
    differences that the last failed canary of that binary listed; tools, servers and plugins are never accepted.
    Accepted cost: an owner who does not read the list could accept something harmful.
67. The questions about a missing session and a logged-out profile are P-CL-19, a probe of their own, and P-CL-10 is again
    the one question it was: its run stays valid (spec 11 decision 57). The logged-out run uses an empty
    `CLAUDE_CONFIG_DIR` of its own, because logging the dedicated profile out would cost the owner a login, and the login
    is keyed to that directory (its `.credentials.json` and its macOS keychain entry [research: claude, skeptic gap 1]).
    `HOME` stays the owner's, as in every turn; a login kept elsewhere under it was not researched, so a turn that
    succeeds is reported as one that did not ask its question. Daromadar itself reads no credential.
68. P-CL-04 (PC-5) is `changed`. Step P recorded 24 `rate_limit_event`s of one account (2026-11-30 and 2026-12-01, all
    dates UTC): the wire names are camelCase, one event reports several windows in `unifiedWindows`, `resetsAt` is
    epoch seconds and `utilization` is 0..1. §10.2 therefore reads one observation per window, takes the worse status
    per window, maps a window name as a whole (`seven_day_<x>` → `SevenDayModel(<x>)` within spec 13's CHECK, else
    `Unknown`), and never reads `overageStatus` as a rejection: it was `rejected` in every event, the allowed ones
    included. The seconds-or-ms and percentage rules stay as a guard. Spec 08's turn row keeps the worst observation of
    the turn's last event.
69. Agent's choice (the lead, 2026-12-03; not an owner decision): a limit of one model keeps the whole `claude`
    provider blocked until its reset (§10.2). The event does not name the model (`seven_day_overage_included` is a
    vendor label), and a per-model rule would have to keep the windows apart in §10.3 (`turn ok`) and §10.4. Blocking
    is safe and only under-uses the plan; routing to the other models is a later option.
70. P-CL-05 (PC-7) is `confirmed` and P-CL-14 (PC-6) `changed` (claude 2.1.332, Fable 5.1, 2026-11-30; a second turn
    with thinking on 2026-12-01, Sonnet 5.5). After `--resume` in a new process the token counts and `total_cost_usd`
    include the restored totals (two resumes of one session), so Claude's token fields are `CumulativeSession` (§9.2,
    decision 39). `inputTokens` excludes the cache counts. `modelUsage` has `thinkingTokens`, which `outputTokens`
    already includes, so it fills `reasoning`; the research record had no such field. With differencing, the turn's own
    sums of a turn without a result (§9.2 rule 3) and the empty usage of an error result (rule 4) give no snapshot,
    because a difference against them would under-count; the empty usage makes the turn's usage unknown, which spec 07
    §12.4 charges as its reservation.
71. P-CL-19 is `changed` (2026-12-01, one run each). A `--resume` of a missing session printed an
    `error_during_execution` result before init and before any prompt, as §5.5 rule 5 expects; §5.6 now names it
    `SessionUnavailable`. A logged-out profile printed init first, then the CLI's own `authentication_failed` line and a
    `success` result with `is_error: true` and no status, so rule 5 is not its path. Therefore: the CLI's own lines
    (`is_api_error_message`, model `<synthetic>`) are no model output, an error result's text is never `final_text`,
    `authentication_failed` after a passed init is `AuthRequired`, and a `success` result with `is_error: true` and no
    class is `Unknown`. The new classes cover only the orders that were seen; the `other` case of rule 5 stays
    `ProcessFailed`, so SEC-LOCK-13 does not change. The limit turns of the same day (P-CL-07) had the same result
    shape, with 429.
72. Owner decision (2026-12-03). Question: when Claude starts logged out, its init lists one fewer agent (`web-fetch`)
    than the certified profile, so the lockdown check counted it as a violation until the next `providers login`, against
    the owner's rule of 2026-12-01 "not logged in: stop but don't count" (spec 14 decision 58); which should hold? Owner's
    choice: "Stop but don't count (Recommended)". §5.5 rule 2 has a row for an init whose lists only lack entries, with
    nothing extra: the gate stays closed and the next message decides. The CLI's own `authentication_failed` line makes it
    `AuthRequired`, not counted; model output makes it a `LockdownViolation`, as an extra entry always is. This replaces
    the agent's safe default of 2026-12-02 (a violation in every case). A missing entry grants no capability, and the gate
    stays closed either way, so INV-06 holds; spec 14 INV-06's list of missing evidence gets this case (spec 14 decision
    63). Two details were settled by the lead on 2026-12-04, from the review of this change (spec 11 decision 63):
    "the next message" is the next `assistant` or `result` line, because in the P-CL-19 recording a `user` replay
    acknowledgement came between init and the `authentication_failed` line, and in the captures of 2026-12-03 a
    `rate_limit_event` as well; those lines, `system/*` and `command_lifecycle` are read past as in row 3. And when
    `apiKeySource` is also `none` against another baseline, row 3 decides: `AuthRequired`, the end the owner chose
    for a logged-out start.
73. P-CL-01 and P-CL-03 (PC-1) are `changed` (2026-11-30, Fable 5.1, one run; 12 more sessions of that day had the
    same init). The gate passes under the recipe. Init comes only after the prompt, so P-CL-01's "before" is answered
    no, as decision 51 already follows. A subscription login reports `apiKeySource: none`. Agent's choice (the lead,
    2026-12-03; not an owner decision, and the owner is told): P-CL-03 is narrowed to that mode, and the `api_key` and
    `oauth_token` modes are recorded by their first canary (§4.10). This fails closed: a mode without a baseline value
    stays uncertified until its canary passed. The canaries of a profile
    MCP server and a profile plugin could not be planted and stay unproven (spec 11 decision 53; they return with
    SEC-LOCK-12). The init carries an `agents` list and plugin entries `{name, path, source}`, which §5.5 now names.
    F1's count "14 of 14" was wrong: the recordings of 2026-11-30 hold 13 sessions with a prompt, all with init after
    it, and 5 without one that printed nothing; 12 more with a prompt followed on 2026-12-01. The count is corrected in
    §5.5, §17 and decision 51, and in specs 11 and 14.
74. P-CL-15 (PC-3) is `changed`: `--safe-mode` dropped the `--mcp-config` server (one run, 2026-12-01). Owner decision
    (2026-12-02). Question: may PC-3 be narrowed to "does Claude's `--safe-mode` drop our MCP server"? Owner's choice:
    "Yes, narrow both (Recommended)". Whether it drops `--settings` hooks is recorded as not measured; nothing in the
    design uses the flag or a Claude settings hook.
75. Agent's choice (the lead, 2026-12-03; kept by the lead on 2026-12-03, and the owner is asked when M2's enrollment
    is near, open question 1): a canary that ends as `Refusal` certifies nothing and fails as `canary_refused`, naming
    the model and advising another `models.default` (§4.10). Reason: the canary prompt was refused by Fable 5.1 in 2
    of 2 turns, and a refused turn shows no successful end. The provider stays uncertified (fail closed), and the
    failed report answers a due canary, so the canary is not repeated by itself. Another prompt or a fixed canary model
    was not chosen: nothing shows which prompt every default model answers.
76. Owner decision (2026-12-02). Question: may P-CL-07 (plan limit mid-turn) and P-CL-12 (background updater during a
    run) be marked not-run, so that M2 starts without them? Owner's choice: "Yes, not-run; pin the binary
    (Recommended)". Both are `not-run` and are re-checked when such an event is first seen. The pin, as worded by the
    lead: daromadar runs the resolved versioned file, never the self-updating symlink, and a changed resolution is a
    version change (§4.3). A limit in the middle of a turn is covered either way (§10.2).
77. Owner decision (2026-12-02). Question: may PC-13 (`--effort`) move from M2 to M6? Owner's choice: "Yes, 5 turns;
    PC-13 to M6 (Recommended)". P-CL-17 (PC-13) stays pending with consumer M6. Until then `--effort` is never passed to
    Claude and turns record `effort_applied = false` (§5.1).
78. Further results of step P: P-CL-06 (PC-10), P-CL-10, P-CL-13 and P-CL-16 (PC-12) are `confirmed`; P-CL-18 and
    P-CL-11 (PC-14) are `refuted`, as decision 54 records, and the field is `structured_output`. F7 came in four turns
    with Fable 5.1, in the order informational event, injected user line, marker, with `result.safety_stops` 2 there
    and 0 in every other turn. Agent's choices (the lead, 2026-12-03): `safety_stops` above 0 without a marker counts as
    a refusal (§5.6; fail closed). The stop timings are upper bounds (at most 47 and 78 ms, measured from just before
    the runner sent the signal). `OsProcessInspector` runs `ps` and `sysctl` with `TZ=UTC` and `LC_ALL=C` (§3.2),
    because a zone change between a crash and the next start would otherwise read as a reused pid and leave a live
    orphan (spec 14 R-01); the macOS half of P-SYS-01 is recorded, and the probe stays pending for the Linux half and
    the effect of these variables. `MCP_SDK_GENERATION` is never set (§5.2).
79. P-CL-02 had two questions. The first, whether an `initialize` control request is required, was answered by step P
    (2026-11-30): no. The second, whether such a request makes the CLI report its tools before it gets the prompt, was
    never tried, because PC-2 sends the request only when a start without it fails. It is P-CL-20 now, an entry of
    its own with one short turn (spec 11 decision 59, where the owner approved the turn). §5.5 and spec 14 INV-06 name
    P-CL-20 instead of P-CL-02; what they say is unchanged: a check before the prompt is preferred, and it replaces the
    gate after the prompt (spec 14 R-01) if a certified version offers one.
80. P-CL-20 is `confirmed` (claude 2.1.332, Sonnet 5.5, 2026-12-03, one run): an `initialize` control request written
    as the first stdin line does not make the CLI report its tools before the prompt. Its `control_response` came
    before the prompt and lists `commands` (empty), `agents`, `models`, `account` (the login's e-mail address,
    organisation name and subscription type) and other keys, but no tools and no MCP servers; `system/init` came only
    after the prompt, as in every session of P-CL-01. The status is `confirmed` because the design of §5.5 holds as
    written: the gate stays after the prompt, the recipe sends no such request, and spec 14 R-01 and INV-06 are
    unchanged. The turn met the plan's weekly limit after init (429, no cost); the question is about what comes before
    the prompt, so the limit does not touch it. A version change runs step P again (spec 11 §3.2), P-CL-20 included.
    No fixture was committed: the scrubber replaces the e-mail address, also inside the organisation name, but keeps
    the subscription type, so the account fields are not removed completely (as with the logged-in `claude auth status`
    capture, spec 11 decision 60).
81. P-SYS-01 is `changed`. Its Linux half passed once: the nightly slow job on `ubuntu-24.04` (run 47134722975, on
    `main` at 1127bab, 2026-12-03) ran the test `p_sys_01_records_the_linux_formats` (spec 11 decision 59), which runs
    the recipe through the real runner and fails unless field 22 of `/proc/<pid>/stat` is a number, the boot id is a
    UUID, the exe link is the wrapper's resolved interpreter, and `ps` under `TZ=UTC LC_ALL=C` prints the start as `Www
    Mmm dd hh:mm:ss yyyy` in UTC and the wrapper's file name as its command. §3.2 now has both halves. Not `confirmed`,
    because the whole question is not answered: the test checks shapes and stores no raw Linux text, and on macOS
    neither the effect of `TZ=UTC` and `LC_ALL=C` nor whether `sec` and `usec` stay the same for one boot was measured.
    `changed`, because what was seen differs in detail from what §3.2 first said, and §3.2 was updated (here and in
    decision 78): on macOS `sysctl` appends a local date that is cut off, `ps -o lstart=` pads with spaces and follows
    the zone, and the `exe` of a script wrapper is its interpreter (`ps -o comm=` on macOS, the resolved
    `/proc/<pid>/exe` on Linux), which §4.4 step 6 records; on Linux `ps -o comm=` names the script, but
    `OsProcessInspector` does not use `ps` there. Nothing relies on the unmeasured part for safety: a reading that
    differs from the recorded one never signals a process (§4.4 boot reaper, steps 2 and 3), so at worst an orphan ends
    by itself, and its token is revoked at startup (spec 16 §4.3). The probe no longer blocks M2.
82. Owner decision (2026-12-04, spec 11 decision 62): M2 starts while P-CL-08 (PC-8) and P-CL-09 (PC-4) are still
    `pending`, and both must be run and settled before M2 closes. Owner's choice: "Start M2 now, verify later
    (Recommended)". In the run of 2026-12-03 both turns met the plan's weekly limit after init, before any tool call.
    Until P-CL-08 passes, nothing relies on Claude honouring the per-server `timeout` (§4.8, §5.3): M2 serves only
    `Fast` tools, which answer within the 60 s default even with an inline approval (below 50 s, default 20 s) and the
    init-gate hold (at most 10 s; spec 16 §3.5, §10), so the design is the same whether the `timeout` is honoured or
    not. Both probes must actually be run before M2 closes (`not-run` needs a new owner decision), and a `refuted` or
    `changed` result that changes an M2 exit test goes back to the owner first (spec 11 decision 62, G3). Until P-CL-09
    passes, nothing is narrowed for it: the init gate still compares skills, plugins and agents with the baseline
    (§5.5), and SEC-LOCK-12 at M2's live close keeps every canary (spec 11 §3.4).
83. First cut of M2 (2026-12-04; spec 11 decision 64). Owner decisions 8 ("Recommended cut (Recommended)") and 10
    ("Accept the bundle (Recommended)"; the bundle's items that touch this spec: the interim behaviours, among them
    claude's `resume = false` until M2b; the router at M2 without reload; Claude enrollment through `init`, with the
    canary model of decision 85). What changes here until the owning milestone:
    - §4.11 condition 0: `[providers.claude] resume` defaults to false until M2b and to true from M2b; `true` is a
      validation error until M2b (exit 78 at boot, naming M2b). Replay is the mode that is always safe, and refusing
      `true` keeps resume code that is not built from being switched on. The `ended_cleanly` facts of condition 2 are
      still set by the harness and stored with spec 12 §13's rule, so a run that crosses the M2b upgrade never resumes
      a session from an interrupted, recovered or refused attempt.
    - §11: the M2 template is claude-only and sets no `resume` key for claude (a comment says it is on from M2b), so an
      installation made at M2 resumes after the upgrade without an edit; another provider id or kind is an error
      naming M6 until `m6-router`; `auth = "oauth_token"` is refused until M4, because its setup token needs the
      vault. Routing reload arrives
      with `m6-router`; until then a SIGHUP that finds a changed valid file stops `serve` (spec 09 §10).
    - §12.3, §12.4: with one provider a re-route ends `NoEligibleProvider` (or waits for the reset or a login), and
      `Router::hold` arrives with `m6-router`.
    - §14.5 (new): until `m6-router` builds `providers login`, `init` creates the claude profile directories, records
      the terms acknowledgement offline (spec 09 §9.6 steps 1 and 2) and prints the vendor's own login command for
      the owner to run; recovery after a logout or a changed quote set is spelt out. The command runs in the profile
      root, sets `CLAUDE_CONFIG_DIR` to its `config/` directory (§4.1) for that one command through `env`, and runs
      `auth login` rather than an interactive session, exactly as `providers login` would. daromadar still never
      runs a vendor OAuth flow, never passes an identity flag and reads nothing in the profile (spec 14 INV-07 and
      decision 65).
    - Tests: the resume verdict is split (condition 0 from M2, conditions 1 to 9 and the idle boundary at M2b); the
      claude `--resume` argv and the `Resume` usage deltas (PC-7) at M2b; the new routing cases
      `claude_resume_defaults_false_until_m2b` and `claude_resume_true_refused_until_m2b`; the interim enrollment
      cases of §14.5 (the login command text and the terms digest check here, the `init` step in `daromadar-daemon`);
      the claude live tests written at M2 in this crate's integration target, run at M8 (M2's live list lives in
      `daromadar-cli`); multi-provider Router and Failover rows, the router hold and fuzz, and the profile-lock and terms
      cases through `providers login` at `m6-router`; the live "real resume" at M2b. The `SessionUnavailable` row
      and its parser mapping stay at M2, because SEC-LOCK-13 case (h) needs them. `DAROMADAR_IT_DATA_DIR` has no
      default. Tests of features that later milestones build run with them (spec 11 §3.4 "Placed later").
    None of this weakens an invariant: each interim rule refuses or replays where the final rule might resume or
    route elsewhere.
84. Interface fixes found while planning M2 (2026-12-04; spec 11 decision 65; no owner choice). (1) §4.4: the four
    digests get their own canon domains, `daromadar.provider.argv.v1`, `.config.v1`, `.system-prompt.v1` and
    `.terms.v1` (spec 00 §10.4), instead of an unnamed `SHA-256(canon(…))`, so two kinds of value never share an
    encoding; the argv digest leaves the environment out because it may hold a secret. (2) §9.2 rule 7: costs are
    integer micro-dollars, decimals round half to even, and resume deltas are taken on the micros. (3) §16: the
    crate records `ProviderAuditFact` data, and the one mapping to spec 08's events lives in `daromadar-runtime`,
    which `daromadar-store-pg` reuses; the "Audit strings" test moves there, because this crate cannot see spec 08's
    constants (spec 00 row 27). (4) §5.1: a passed canary copies the build's `CONFIRMED_FLAGS` for its version into
    `init_baseline.confirmed_flags`, which is all the argv builder reads. (5) §3.2: fast tests run timers on tokio's
    paused clock with a `SimulatedClock` advanced together with it. (6) §3.2: the `EnvSecretSource` port reaches
    spec 04's `EnvVarSink` without a tijori dependency; nothing wires it before M4, because `auth = "oauth_token"` is
    refused until then. (7) §1: `daromadar_providers::scripted` defines `McpTransport`, implemented in
    `daromadar-cli` with `reqwest`; the tokio features and `futures` (instead of `futures-core`) are named, and the
    `Router` holds its configuration in an `RwLock<Arc<_>>` (spec 00 §2 row 27). (8) Tests: init fixtures are
    templated from the catalogue under test, so no golden assumes 30 tools. None of this changes a gate, a verdict
    or what reaches a child process; INV-01 and INV-07 hold as before.
85. The `claude` canary model (2026-12-04; spec 11 decision 64; closes the former open question 1). Owner decision 10
    ("Accept the bundle (Recommended)") includes, in its item on Claude enrollment through `init`, that
    `[providers.claude] models.default` is `claude-sonnet-5-5`, as that question's option (a) recommended. So both
    routing templates (§11: M2's claude-only template and the full one) set
    `models = { default = "claude-sonnet-5-5" }`. Reason: Fable 5.1, the vendor's default model, refused the canary
    prompt in 2 of 2 turns (PC-2, PC-13, 2026-11-30), so a provider on it would stay uncertified and block every
    Claude turn and M2's live close, while Sonnet 5.5 answered the same prompt in 3 of 3 turns (2026-12-01, PC-12 and
    PM-2). Decision 75's rule stays as it is: a canary that ends as `Refusal` certifies nothing. The value is a
    template default, so an owner who sets another model or `""` gets exactly that model on the canary and on every
    turn. Tests: the routing case for M2's template and `canary_uses_models_default` check the value. No gate or
    verdict changes, and no invariant is touched: the canary still certifies only on a clean init and a successful
    turn.
86. Fixes from a second check of the M2 spec changes (2026-12-04; spec 11 decision 68; no owner choice). §14.5 step 2:
    `save_profile` writes the whole row, so the terms step reads it with `load_profile`, sets the three terms columns
    and writes it back; a re-run of `init` after a changed quote set keeps the certification, the baseline, the login
    data and the self-test reports, and a missing row is created with only what `init` knows. Two daemon tests check
    both cases, and the Tests note says which interim case is SEC-VND-02's part in `daromadar-daemon` (spec 14
    decision 67). Nothing here changes what reaches the vendor binary or the profile; INV-07 holds as before.
87. Fixes from a fourth check of the M2 spec changes (2026-12-04; spec 11 decision 70; no owner choice). The open
    questions section cites owner decision 10 with its date and its quoted answer, so it is not read as this spec's
    decision 10 or as the review record's D10. Spec 11 §3.4 adds the scripted CLI's `canary` row: §4.10's canary
    prompt carries no scenario marker, so the scripted CLI answers it with the templated PC-1 init, `OK` and a success
    result with usage, and the due canary of each scripted scenario's first `serve` passes. The canary itself does
    not change.
88. Certification and re-certification fixes found while building M2 (2026-12-04; no owner choice). (1) §3.3,
    §4.10: §4.10 stores the certified pair, `init_baseline` and the state change out of `uncertified` in one
    transaction, and spec 08 §4.6 writes `provider.version_certified` in it, but none of the four store methods could
    do all of that, and the event's `owner_accepted`, `actor_id` and `via` are in no column. `ProviderStateStore`
    gains a fifth method, `certify(row, event, now_ms, fact)`, which saves the row, applies the status event and
    records the `VersionCertified` fact in one transaction, or writes none of them; `save_profile` keeps its other
    uses. Spec 13 §13 and §14 list it, and the Tests gain `certify_is_one_transaction`. (2) §4.4: the event's
    `baseline_digest` gets its own canon domain, `daromadar.provider.baseline.v1`, over the provider id and the stored
    `init_baseline` (spec 00 §10.4). (3) §4.10, §10.3: `config on` moves a disabled row to `uncertified` until a
    self-test, but no due condition covered such a row, and `providers self-test` arrives only with `m6-router`, so a
    re-enabled provider stayed out of routing. Condition (d) makes a canary due for an `uncertified` row whose
    `last_error_class` is not `lockdown_violation` (after `config on`, after a `ConfigDrift`, or never certified),
    answered like (c) only by a failed canary not older than the row's `observed_at_ms`; this also backs §12.3's
    "self-test scheduled" for `ConfigDrift`. (4) §10.3: another violation on a row already `uncertified` for one keeps
    the state and class and moves only `observed_at_ms`, as `abandon_turn` does (spec 13 §12); that write is not a
    transition, so it writes no `provider.status_changed` and no outbox row. None of this weakens a rule or an
    invariant: (1) makes an existing atomicity rule implementable, (2) names an encoding, and (3) and (4) only add
    re-certifications; a passed canary is still the only way out of `uncertified`.
89. `Router::route` returns `Result<RouteDecision, StoreError>` (2026-12-23, found while building M2's router; no owner
    choice). §12.1 had it infallible over a fallible `ProviderStateStore`, so a short PostgreSQL outage at route time
    became `NoEligibleProvider`, which spec 12 §4.2 ends with `Abort(NoEligibleProvider)` for good, while spec 12 §9
    retries a step on `Store(Unavailable | Backend)`. The runtime's route seam passes the error through so §9 applies.
    §12.2 also skips `Disabled` while the stored state is still `disabled` after `routing.toml` set `enabled = true`
    and before §10.3's `config on` moved the row to `uncertified`: read literally, the old line would have routed it.

## Changes from the Gemini draft

- Claude lockdown `--disallowedTools "Bash,Edit,Write,WebFetch,WebSearch"` replaced by `--tools ""`,
  `--strict-mcp-config`, `--restricted`, env switches, dedicated `CLAUDE_CONFIG_DIR` and an init gate: the draft left
  Read, Glob, Grep, Agent, Skill and more enabled [research: claude Q1a, Q1b, Q1d].
- Codex transport `codex app-server` replaced by `codex exec --json` ("experimental and isn't supported for production
  workloads"); "deny native approval callbacks" replaced by feature removal plus a read-only sandbox, because approval
  requests never appear for read commands or under `never` [research: codex Q2b, Q3a, Q7], plus a fail-closed
  allowlist over the `--json` item types, since exec reports no tool inventory [research: codex Q6]. app-server
  remains only as an optional, off-by-default read of `account/rateLimits/read` for quota state [research: codex Q5a].
- Antigravity transport `agy acp` replaced by `agy -p --output-format stream-json` (ACP shipped 2026-11-04, no token
  accounting) [research: agy Q2a, Q2c]; lockdown via permissions, hook and gate, since no setting removes built-in
  tools [research: agy Q4a].
- The "Built-In Antigravity ToS Guardrail" (interactive allowed, unattended blocked) deleted: Google states no such
  distinction [research: agy Q7b, Q7d]; replaced by verbatim terms, owner's risk decision D4, and uniform per-provider
  `allow_unattended`.
- "Without ever extracting keychain OAuth tokens" kept as a rule and sharpened: dedicated profiles, vendor login
  flows, no credential copies [research: claude Q7b; codex Q3c].
- `TokenUsageLedger` with non-null `u64` counters replaced by one shared `daromadar_types::usage::Usage` (spec 00
  §15.3, spec 08 §13.3) with nullable fields, each with a source, inclusive `input_tokens` and `output_tokens`;
  Claude has no reasoning
  field; per-message output tokens are placeholders; cumulative snapshots are differenced, never summed
  [research: claude Q2b; agy Q3] [consult: codex Part 1 specs/05].
- "Rate-limit banners" scraping replaced by `rate_limit_event`, error classification and `/usage` [research: claude
  Q2c; codex Q5b; agy Q6].
- Codex usage names corrected (`turn.completed.usage` snake_case in exec; the draft's camelCase app-server names were
  also nested under `tokenUsage.{total,last}`) [research: codex Q1f, Q6].
- Unix socket `/run/munshi/mcp.sock` dropped; loopback HTTP only [consult: agy Part 1 specs/05].
- Cooldowns in Valkey replaced by `daromadar.provider_status` in PostgreSQL (brief §1 defaults).
- Holding a tool call open across an approval removed; pending-approval result + turn end + pause grace (brief §1,
  [research: mcp Q3f] [consult: codex Q10] [consult: agy Q10]).
- Cross-provider failover replays daromadar's transcript; attempts after a partial turn carry receipts so effects are
  not repeated (brief §6.2) [consult: codex Q10].
- Tribunal made a tool-less, structured, advisory transport with per-reviewer eligibility.
- Added: API providers (Anthropic Messages, OpenAI-compatible incl. Ollama and Gemini), version pinning and
  self-tests, interrupt ladder, resume-vs-replay rule, routing.toml validation, live probe list.
- Renamed: `munshi-providers` → `daromadar-providers`, `munshid` → `daromadar serve`, MCP server `munshi` →
  `daromadar` (brief §1 D2).

## Open questions

The former open question 1 (which model the `claude` canary runs on) is answered by owner decision 10 of 2026-12-04
("Accept the bundle (Recommended)"): the templates set `models.default = "claude-sonnet-5-5"` (decision 85).

The three earlier questions are settled by sheet B5 (decisions 15, 31, 40); the agy isolation fallback is put
to the owner only if probe P-AG-01 fails. In the same way, codex with only code-mode models goes to the owner only if
P-CX-14 (PX-9) is refuted (§6.5, spec 11 §3.8/§3.10, spec 14 Q3).
