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
  src/api/anthropic.rs  §8.2
  src/api/openai.rs     §8.3
  src/usage.rs          per-vendor conversion into daromadar_types::usage::Usage (§9)
  src/quota.rs          provider status model + state machine (§10)
  src/routing.rs        routing.toml schema + validation (§11)
  src/router.rs         router + failover (§12)
  src/tribunal.rs       review transport (§13)
  src/login.rs          login/enrollment helpers shared with daromadar-cli (§14)
  src/scripted.rs       feature `scripted-cli` only: the fake Claude-compatible CLI logic behind spec 11 §3.4's
                        `daromadar-scripted-cli` binary (test feature, kept off shipped builds by spec 00 R8)
  src/system.rs         TokioProcessSpawner, FsTurnDir, OsProcessInspector (the only module allowed to spawn,
                        signal, read /proc or sysctl, or touch fs; §3.2)
  testdata/             golden/<cli>/<name>/ (§Tests) and probes/<cli>/<id>/ (§17); layout and meta.toml: spec 11 §9
```

Dependencies (normal): the only workspace crate is `daromadar-types`. External: `tokio` (`process`, `io-util`,
`time`, `sync`, `macros`), `async-trait`, `serde`, `serde_json`, `toml`, `thiserror`, `tracing`, `sha2`, `url`,
`uuid`, `rustix` (feature `process`, safe signal wrappers for process-group SIGINT/SIGTERM/SIGKILL; spec 00 lists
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
    pub attempt: u32,                     // 1-based; >1 = crash-recovery attempt (brief §6.2)
    pub trigger: TriggerOrigin,           // of the run
    pub role: String,                     // routing role that selected this provider
    pub model: Option<String>,            // from routing; None = vendor default
    pub effort: Option<Effort>,
    pub system_prompt: String,            // assembled by spec 12; stable within a vendor session
    pub input: TurnInput,
    pub session: SessionDirective,
    pub tools: ToolExposure,
    pub output_schema: Option<serde_json::Value>, // tribunal / structured turns
    pub prior_usage_snapshot: Option<UsageSnapshot>, // last cumulative snapshot of the resumed session
    pub limits: TurnLimits,
    pub control: tokio::sync::watch::Receiver<TurnSignal>, // from the dispatcher (§4.9)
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
    ToolCall { call_id: String, tool: String, arguments: serde_json::Value }, // API providers only
    ToolResult { call_id: String, text: String, images: Vec<ImagePart>, is_error: bool }, // API providers only
}
pub enum SessionDirective { Fresh { session_uuid: uuid::Uuid }, Resume { vendor_session_id: String } }

// ToolDispatcher, DispatchRequest, TurnBinding, CallOrigin, CancelSignal, ToolResult, ImagePart, TurnEffect,
// ToolDescriptor and McpToken come from daromadar_types::dispatch (§3.4).
// `expected_tools` = spec 16 §5.1 `ToolRegistry::expected_tools()` (descriptor names in catalog order);
// `catalog_digest` = spec 16 §5.1 `ToolRegistry::catalog_digest()` (SHA-256 of canon domain
// `daromadar.tool.catalog.v1`). The runtime copies both from the registry; this crate never computes them, it only
// checks `expected_tools` in the init gates that report a tool list (§5.5, §7.5; codex reports none, §6.5) and
// compares `catalog_digest` for resume (§4.11).
pub enum ToolExposure {
    /// CLI providers: the daromadar MCP endpoint for this turn attempt. The runtime mints the token before
    /// `begin_turn` (spec 12 §4.2 step 6; format and verification spec 16 §4.1–4.2); its hash is durable on the
    /// turns row, so it is valid from the begin_turn commit (attempt states starting, running, paused) until the
    /// attempt ends; `GatePassed` does not change its validity.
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
    pub max_model_requests: u32,       // API providers (§8.1)
    pub max_output_tokens: u32,        // API providers
}
pub struct TurnAttemptRef { pub run_id: RunId, pub turn_no: u32, pub attempt: u32 }

pub struct ProviderError { pub class: ProviderErrorClass, pub detail: String /* scrubbed, never prompt text */ }

pub struct TurnReceipt {
    pub provider: ProviderId,
    pub kind: ProviderKind,
    pub vendor_version: Option<String>,
    pub model_reported: Option<String>,
    pub effort_applied: bool,                  // false when the vendor flag/key is not confirmed (§5.1, §6.3)
    pub vendor_session: Option<VendorSessionRef>,
    pub end: TurnEnd,
    pub final_text: Option<String>,
    pub structured_output: Option<serde_json::Value>,
    pub usage: Usage,                      // this turn only (§9)
    pub usage_snapshot: Option<UsageSnapshot>, // vendor cumulative counters, for the next delta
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
pub enum ToolStop { PendingApproval, AskedUser, Paused }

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
    pub ended_cleanly: bool,                 // terminal success event + exit 0, not interrupted, not recovered
}
```

The runtime maps `TurnReceipt.end` plus the call-ledger state (spec 12, spec 16) to the canonical
`TurnOutcome` (brief §4): a CLI turn that ended `Completed` while the ledger marked it `paused_for_approval` becomes
`PausedForApproval`; `QuotaExhausted` maps 1:1; `ProviderError{class}` maps 1:1; `Interrupted` maps 1:1.

`execute_turn` returns `Err(ProviderError)` only when nothing reached the vendor (spawn failure, turn-dir write
failure, gate failure before the prompt was sent, vault sealed). Every other failure returns `Ok(TurnReceipt)` with
`end = ProviderError{..}` so usage and timings are still recorded. The router may fail over freely on `Err`.

Runtime-facing names (spec 12 uses exactly these; there are no classes named `RateLimited`, `Auth`, `InitGate`,
`Protocol` or `Spawn`):

| situation | how it surfaces |
|---|---|
| quota or rate limit | `TurnEnd::QuotaExhausted{resets_at_ms, window}`, never a `ProviderErrorClass` |
| login missing or expired | `ProviderErrorClass::AuthRequired` (`KeyringLocked` for a locked OS keyring) |
| init gate or mid-stream lockdown failure | `ProviderErrorClass::LockdownViolation` (`ConfigDrift` for an agy soft-deny of a daromadar tool, `VersionUncertified` for a version mismatch) |
| malformed or unexpected stream | `ProviderErrorClass::ProtocolError` |
| spawn failure, crash, unexplained non-zero exit | `ProviderErrorClass::ProcessFailed` |
| turn deadline or idle timeout | `ProviderErrorClass::Timeout` |

### 2.1 Events

```rust
pub enum ProviderEvent {
    Spawned { pid: Option<u32>, argv_digest: [u8; 32] },
    VendorVersion { version: String },
    VendorSession { vendor_session_id: String, resumed: bool },
    Init(InitSnapshot),                         // claude system/init, agy init
    GatePassed,
    AssistantDelta { text: String },            // content-bearing
    AssistantMessage { text: String },          // content-bearing
    ReasoningSummary { text: String },          // content-bearing, only what the vendor exposes
    ToolCallObserved { vendor_call_id: Option<String>, server: Option<String>, tool: String },
    ToolResultObserved { vendor_call_id: Option<String>, is_error: bool },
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
    /// Interrupt a running turn attempt (§4.7). Idempotent; Ok(false) if no such turn is running.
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
    pub structured_output: bool,             // codex --output-schema, agy --json-schema, API (§13); claude only
                                             // after P-CL-18 confirms --json-schema, else false (prompt fallback)
    pub vendor_resume: bool,                 // CLIs: true; API: false (stateless, always full history)
    pub reports_tool_inventory: bool,        // claude: true (system/init), agy: true (init.tools), codex: false
    pub usage: UsageCapabilities,            // which Usage fields can be Reported (§9.2)
    pub rate_limit_signal: RateLimitSignal,  // Structured | ErrorText | UsageCommand | HttpHeaders; codex: ErrorText,
                                             // or UsageCommand with quota_probe = "app_server" (§6.8)
    pub image_input: bool,
    pub max_concurrent_turns: u32,           // from routing.toml (§11)
}
pub enum InterruptKind { Graceful, Kill }
pub enum SelfTestMode { Static /* no model call */, Canary /* one minimal turn */ }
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
}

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

`TurnDir` is the only filesystem trait of this crate and has no method that reads under `<data>/providers/`:
daromadar creates profile roots (`ensure_dir`) but never reads, copies or lists a vendor profile (spec 14 decision
5b). The only read is `child_pid_files`, restricted to `child.pid` files under `<data>/run/`.

```rust
/// Identifies a live process so a recorded pid is never signalled after pid reuse (§4.4 boot reaper).
#[async_trait::async_trait]
pub trait ProcessInspector: Send + Sync {
    /// Identifier of the current OS boot. Linux: /proc/sys/kernel/random/boot_id. macOS: kern.boottime.
    async fn boot_id(&self) -> std::io::Result<String>;
    /// None if no process with this pid exists.
    async fn identity(&self, pid: u32) -> std::io::Result<Option<ProcessIdentity>>;
    async fn signal_group(&self, pgid: u32, sig: Signal) -> std::io::Result<()>;
    /// §4.3: size and mtime (change detection) and SHA-256 of a resolved vendor binary.
    async fn binary_identity(&self, path: &Path) -> std::io::Result<BinaryIdentity>; // { size, mtime_ms, sha256 }
}
pub struct ProcessIdentity {
    pub start_time: String,   // Linux: field 22 (starttime, clock ticks since boot) of /proc/<pid>/stat
                              // macOS: `ps -o lstart= -p <pid>` output, trimmed
    pub exe: Option<PathBuf>, // Linux: readlink /proc/<pid>/exe; macOS: `ps -o comm= -p <pid>`
}
```

`system::TokioProcessSpawner` (the only `tokio::process::Command::new` call, `#[allow(clippy::disallowed_methods)]`),
`system::FsTurnDir` and `system::OsProcessInspector` are the real implementations. On macOS `OsProcessInspector`
reads `kern.boottime` with `/usr/sbin/sysctl -n kern.boottime` and the process identity with `/bin/ps`, both spawned
from the system module (no `unsafe`, no `libc` calls); the exact output formats of those two commands are
**Probe:** P-SYS-01. Tests use `ScriptedSpawner` (replays a fixture's stdout/stderr with per-chunk delays on the
simulated clock, records stdin, simulates exit codes and signals), `MemTurnDir`, `FakeProcessInspector` and
`PatternLogScrubber` (replaces a configured list of byte strings, split-safe).

### 3.3 HTTP and state injection

```rust
#[async_trait::async_trait]
pub trait ModelHttpClient: Send + Sync {
    async fn send(&self, req: ModelHttpRequest) -> Result<ModelHttpResponse, ModelHttpError>;
}
pub struct ModelHttpRequest {
    pub provider: ProviderId,
    pub workspace_id: WorkspaceId,            // vault scope of the key (spec 06 SecretHeaderProvider::apply)
    pub run_id: Option<RunId>,                // Some for turns: the egress connect check also runs ConnectAuthorizer
    pub url: url::Url,                        // POST; origin must equal the provider's configured base_url origin
    pub headers: Vec<(String, String)>,       // non-secret only
    pub auth: Option<AuthInjection>,
    pub body: Vec<u8>,
    pub timeout_ms: u64,
}
/// Mapped by the daemon 1:1 onto spec 06's `VaultAuth { handle, scheme }`; the egress client resolves the handle
/// through tijori's header sink inside the closure, so plaintext never enters this crate.
pub struct AuthInjection { pub handle: VaultHandle, pub scheme: AuthScheme }
pub enum AuthScheme {
    Bearer,                               // `authorization: Bearer …`; tijori kind BearerToken (openai_chat)
    Header { name: &'static str },        // e.g. "x-api-key"; tijori kind ApiKeyHeader { header } (anthropic_messages)
}
pub struct ModelHttpResponse { pub status: u16, pub headers: Vec<(String, String)>, pub body: ByteStream }
pub enum ModelHttpError { VaultSealed, PinMismatch, Connect(String), Timeout, Policy(String), ApprovalRequired(String) }

#[async_trait::async_trait]
pub trait ProviderStateStore: Send + Sync {
    async fn load_status(&self) -> Result<Vec<ProviderStatusRow>, StoreError>;
    async fn apply(&self, provider: &ProviderId, event: StatusEvent, now_ms: EpochMs) -> Result<(), StoreError>;
    async fn load_profile(&self, provider: &ProviderId) -> Result<Option<ProviderProfileRow>, StoreError>;
    async fn save_profile(&self, row: &ProviderProfileRow) -> Result<(), StoreError>;
}
```

This is the only trait over `daromadar.provider_profiles` and `daromadar.provider_status`; spec 13's `ControlStore`
does not define a second one. Both tables are per installation, not per workspace: there is one dedicated vendor
profile per vendor under `<data>/providers/<name>/` (brief §3, §7), so neither table has a `workspace_id` column and
both are keyed by `provider_id` (status additionally by `quota_window`, §10.1). Audit events about them are `sys`-scoped
(spec 08). `MemProviderStateStore` ships in this crate; `daromadar-store-pg` implements the trait over the two
tables (spec 13; spec 00 allows the store-pg → providers edge). `daromadar-daemon` adapts
`daromadar-egress`'s `HttpClient::execute` to `ModelHttpClient` with `EgressPurpose::Provider { provider, origins,
run }` (spec 06 §7.1): `origins` is exactly the configured `base_url` origin of that `api:*` provider, `run` is set
from `run_id` (then `ConnectAuthorizer` with `source = Provider` also runs), redirects are never followed (a 3xx is
returned, §8.1; spec 06 §7.4). A loopback Ollama origin additionally needs the operator allowlist entry
`[[egress.allow_cidrs]]` (spec 06 §6.5, spec 07 §7.1). This is the only path by which this crate reaches the
network.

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
    pub vendor_call_id: Option<String>, // API providers always send the vendor's call id (dedupe, sheet B14)
    pub origin: CallOrigin,            // this crate always sends CallOrigin::Api
    pub progress: Option<Arc<dyn ProgressHook>>, // this crate sends None
    pub cancel: CancelSignal,
}
pub struct ToolResult {
    pub status: ResultStatus,          // Ok | PendingApproval | Paused | Denied | Indeterminate | TimedOut |
                                       // QuestionSent | VaultSealed | InvalidArguments | Error
    pub is_error: bool,
    pub structured: serde_json::Map<String, serde_json::Value>, // first key "status" (spec 16 §6.1)
    pub text: String,                                           // always describes images too (text mirror)
    pub images: Vec<ImagePart>,
    pub turn_effect: Option<TurnEffect>,
}
pub enum TurnEffect { PausedForApproval { approval_id: ApprovalId }, AskedUser { question_id: NotificationId } }
pub struct ToolDescriptor { pub name: String, pub title: String, pub description: String,
                            pub input_schema: serde_json::Value, pub annotations: ToolAnnotations,
                            pub latency: ToolLatency }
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

Profile directories are created 0700 (`TurnDir::ensure_dir`, §3.2) by `daromadar providers login` or at boot.
daromadar never reads, copies or writes vendor credential files inside them; it only creates the directory and
passes the env var. A dedicated
`CLAUDE_CONFIG_DIR` also gets its own credentials file and its own macOS Keychain entry, so the profile needs its own
login through the official binary [research: claude, skeptic gap 1]. Copying `~/.codex/auth.json` is not used: one
`auth.json` must have one consumer [research: codex Q3c, Q8b].

Per-turn scratch directory: `<data>/run/<run_id>/<turn_no>-<attempt>/` created 0700, empty, not a git repository,
nothing else in it except the generated files listed per provider. `TMPDIR=<turn-dir>/tmp`. After the attempt ends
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
version:
`claude --version` (prints `2.1.332 (Claude Code)`), `codex --version` (prints `codex-cli 0.172.0`), `agy --version`
(prints `1.5.18`) [local help, 2026-11-29]. The version is also cross-checked per turn: Claude
`system/init.claude_code_version` [research: claude Q7f]; agy records the version per run because it self-updates
in the background unless `AGY_CLI_DISABLE_AUTO_UPDATE=true` [research: agy Q7e]. A mismatch with the certified
version moves the provider to `uncertified` (§10) and triggers §4.10.

### 4.4 Spawn sequence (all CLI providers)

1. `router` picked the provider; acquire the provider's concurrency slot (default 1; FIFO; wait ≤
   `defaults.slot_wait`, default `"10m"`, else `Busy`). Every `codex` process takes the codex slot, not only turns
   (`features list`, `login status`, the §6.8 quota probe), so at most one `codex` process uses the profile's
   `auth.json` at a time (spec 14 decision 8).
2. Check certification (§4.10) and login state from `provider_status` (cached; no spawn).
3. Create the turn dir; write generated files (per provider) with `TurnDir::write_private`.
4. Open one `ChunkScrubber` each for stdout and stderr from the injected `LogScrubber` (§3.2). The runtime has
   already registered the per-turn MCP token as an ephemeral scrub pattern (spec 16 §4.1), so it is redacted from
   both logs.
5. Build argv + env; emit `Spawned` with `argv_digest = SHA-256(canon(argv))`.
6. Spawn with `new_process_group = true`; read `ProcessInspector::identity(pid)` and `boot_id()` immediately; write
   `<turn-dir>/child.pid` (0600, TOML): `pid`, `pgid`, `spawned_at_ms`, `boot_id`, `start_time`, `exe` (as read for
   the child, so a vendor binary that is a script records its interpreter), `binary` (the resolved vendor path of
   §4.3).
7. Run the provider's protocol (§5–§7): gate, write input, read stream until the terminal event.
8. Close stdin; wait for exit ≤ 10 s; else the interrupt ladder (§4.7) with `Kill`.
9. Build the receipt; release the slot; remove generated files (token-bearing files first).

Boot reaper: at daemon start, for every `child.pid` left under `<data>/run/` (`TurnDir::child_pid_files`):

1. Parse it; a file that does not parse, or lacks `boot_id`/`start_time`, is deleted without signalling.
2. If `boot_id` differs from the current `boot_id()` (host rebooted), delete the file without signalling.
3. `identity(pid)`: `None` → delete without signalling. Otherwise require `start_time` equal to the recorded value
   and `exe` equal to the recorded `exe` (when both are known); any mismatch means the pid was reused → delete
   without signalling and log `Warning{StalePidReused}`.
4. Only on a full match: SIGTERM to the recorded `pgid`, re-check the identity after 5 s, SIGKILL the group if the
   same process is still alive. Then delete the file.

All reads happen in the system module (`FsTurnDir`, `OsProcessInspector`). This reaper is the only code that
signals an orphan; spec 12 §10.1 step 4 relies on it and never signals a stored pid itself. The token hash survives a
restart, but the startup reconciler abandons every attempt left open (revoking its token) before the MCP listener
starts (spec 16 §4.3, spec 12 §10.3), so a surviving child's tool calls fail with 401 even when the reaper could not
signal it.

### 4.5 Stream framing

- stdout is read as bytes, split on `\n`; a line is decoded only when complete, so multi-byte UTF-8 split across
  reads is reassembled. Max line length 16 MiB; longer → `ProtocolError`.
- Each line is parsed as JSON and dispatched on the discriminator (`type`/`subtype` for claude and codex, `event` for
  agy). Unknown discriminators and unknown fields are ignored and counted (`Warning{UnknownEvent}` once per type per
  turn) [research: claude Q2a, codex Q7]. Exceptions, which fail closed as §4.6 violations instead: a codex
  `item.started` / `item.updated` / `item.completed` whose item type is outside the §6.5 allowlist (including a
  missing or unparseable item type), and an agy `step_update` whose `step_type` is outside the §7.5 allowlist.
  Non-JSON lines are counted; more than 100 → `ProtocolError`.
- The raw stream is appended to `<turn-dir>/stream.jsonl` after passing the stdout `ChunkScrubber` (§4.4 step 4;
  per-turn token plus active vault patterns, spec 04 §12).
- stderr is read line by line, passed through the stderr `ChunkScrubber` into `stderr.log` and handed to the
  provider's stderr classifier (agy
  soft-deny notices §7.6, keyring and auth messages). stderr text never enters the transcript or span attributes.

### 4.6 Lockdown gate (generic rule)

A turn is allowed to see tools only if the provider proves, before or at the start of the turn, that the only
callable tools are the daromadar MCP tools. Per provider the evidence differs (§5.5, §6.5, §7.5). Failure handling is
the same for all:

1. If the prompt has not been written yet: do not write it. SIGTERM the group; `execute_turn` returns
   `Err(ProviderError{LockdownViolation})` (nothing reached the vendor beyond process start).
2. If the prompt was already written (gate evidence arrives after input, or a violation is observed mid-stream): send
   SIGTERM immediately (no graceful SIGINT), receipt `end = ProviderError{LockdownViolation}`.
3. `provider_status` → `uncertified` with `last_error_class = lockdown_violation` (audited separately as
   `provider.status_changed`); one audit event `provider.lockdown_violation` (string and payload owned by spec 08
   §4.2: `turn_id`, `provider_id`, `provider_version`, `phase`, `prompt_sent:bool`, `violations[]`) with
   `phase = init_gate` when the init evidence failed (violation codes of §5.5 / §7.5: `unexpected_tool:<name>`,
   `mcp_server_missing`, `mcp_server_error`, `extra_skill`, `extra_plugin`, `api_key_source_mismatch`,
   `baseline_mismatch`; version, cwd, permission-mode, skills/plugins/agents/slash-command and agy `init.tools`
   mismatches with the baseline are `baseline_mismatch` unless a more specific code applies), or
   `phase = mid_stream` when a native or foreign tool, or a non-allowlisted codex item or agy step type, was
   observed in the stream (`unexpected_tool:<name>` for a tool, `native_item:<type>` for a codex item
   or agy step type; names and types only, never arguments); owner notification.
4. The router fails over (§12.3). The provider stays out of routing until a self-test passes (§4.10).

The guarantee daromadar makes is that every daromadar-dispatched effect is mediated; the CLI lockdown is verified
application-level defence for one certified binary version and configuration, not an OS sandbox
[consult: codex Q11] [consult: agy Q11].

### 4.7 Interrupt ladder

| step | `Graceful` | `Kill` |
|---|---|---|
| 1 | SIGINT to the process group | SIGTERM to the process group |
| 2 | wait ≤ `interrupt_grace` (default `"10s"`) for the terminal event or exit | wait ≤ `kill_grace` (default `"5s"`) for exit |
| 3 | close stdin, wait ≤ `kill_grace` | SIGKILL |
| 4 | SIGTERM, wait ≤ `kill_grace` | — |
| 5 | SIGKILL | — |

Both keys are in `routing.toml [defaults]` (§11). This ladder is the only one: spec 12 calls
`interrupt(turn, Graceful | Kill)` and has no ladder or grace keys of its own.

Claude: "If you stop a `claude -p` run with SIGTERM ... Claude Code exits with code 143. Claude Code leaves the turn
that was in progress unfinished and records no result for it. To end the turn instead, send SIGINT" [research:
claude Q3b]. Codex and agy signal behaviour: **Probe:** P-CX-08, P-AG-12. `Graceful` is used for owner cancel, the
pause grace (§4.9) and deadline expiry; `Kill` for lockdown violations and daemon shutdown.

Exit status mapping: `0` → normal; `143`/signal 15 → `Interrupted` if we sent it, else `ProcessFailed`;
signal 9 → `Interrupted{Kill}` if we sent it, else `ProcessFailed`; agy `3` → `Timeout` (`--print-timeout`)
[research: agy Q3, skeptic gap 6]; agy `1`/`2` → `ProtocolError` (malformed/unsupported input) [research: agy Q3];
claude `1` with `stop_reason: "tool_deferred_unavailable"` cannot occur (defer is not used); any other non-zero
without a terminal event → `ProcessFailed`.

### 4.8 Timeouts

- Wall clock: `deadline_ms` (= turn start + `defaults.turn_timeout`, default `"30m"`) → `Graceful`
  interrupt, `end = ProviderError{Timeout}`. This is the only turn deadline; spec 12 has no separate key.
- Idle: no stdout line AND no in-flight dispatch for this turn (from `TurnSignal`, §4.9) for
  `defaults.idle_timeout` (default `"5m"`) → `Graceful` interrupt, `Timeout`.
- MCP client timeouts: spec 16 owns the MCP timeout budget. The generated configs take their value from
  `ToolExposure::Mcp.client_timeout_ms`, which the runtime fills from `daromadar.toml` `mcp.client_timeout`
  (duration string in spec 10 §9.2's value format, default `"600s"`, spec 16 §4.5) converted to ms: Claude
  `timeout` = that value in ms, Codex `tool_timeout_sec` and agy `timeoutSeconds` = that value / 1000. Without them
  Claude HTTP servers abort at 60 s to first byte and 5 min idle, Codex at 60 s, agy at 180 s [research: mcp
  Q3c–Q3f]. The server-side backstop is spec 16's derived per-call limit `max_call = mcp.client_timeout − 60 s`
  (default 540 s, not configurable), and per-tool limits sit below it (spec 16 §4.5). This crate has no MCP timeout
  key of its own. Approval waits stay ≤ `approval.inline_wait` (brief §1) and correctness never depends on the
  raised timeouts.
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
`Interrupted{Graceful}`; the runtime maps either to `PausedForApproval` / `AskedUser` from the ledger.

### 4.10 Certification and self-test

`daromadar.provider_profiles` (DDL in spec 13; one row per provider, primary key `provider_id`, no `workspace_id`,
§3.3) carries exactly these columns, with these semantics. `ProviderProfileRow` maps them one to one (same names,
`Option` for NULL columns). The list is the union of this spec's columns and those spec 13 adds (`profile_dir`,
`credential_handle`, `config_snapshot`, `config_digest`, `cli_version`, `binary_sha256`, `login_status`,
`login_detail`, `context_window_tokens`, `last_selftest_*`), so both specs show one column set. There is no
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
| `config_digest` | bytea NOT NULL, 32 bytes | SHA-256 of `canon(config_snapshot)` |
| `cli_version` | text NULL | version observed at the last resolution (§4.3); NULL for API kinds |
| `binary_sha256` | bytea NULL, 32 bytes | SHA-256 observed at the last resolution (§4.3); NULL for API kinds |
| `certified_version` | text NULL | last version whose self-test passed (`daromadar doctor` reads this, spec 10) |
| `certified_binary_sha256` | bytea NULL, 32 bytes | SHA-256 of that binary |
| `certified_at_ms` | bigint NULL | NULL ⇔ `certified_version` NULL |
| `init_baseline` | jsonb NULL | certified init snapshot (claude/agy) or certified feature list (codex), plus `confirmed_flags` (§5.1) |
| `login_status` | text NOT NULL CHECK in (`logged_in`, `logged_out`, `keyring_locked`, `api_key`, `unknown`) | `LoginStatus` variant (§14.4), snake_case |
| `login_detail` | jsonb NOT NULL DEFAULT `{}` | `method`, `expires_at_ms` from `LoginStatus`; never credentials |
| `terms_ack_at_ms` | bigint NULL | §14.4 |
| `terms_digest` | bytea NULL, 32 bytes | SHA-256 of the quote set the owner accepted |
| `terms_quote_set_version` | integer NULL | version of the §15 quote set shown; CHECK `(terms_ack_at_ms IS NULL) = (terms_quote_set_version IS NULL)` (and the same for `terms_digest`) |
| `context_window_tokens` | bigint NULL, > 0 | owner override of the context window used by spec 12 §11.4 |
| `last_selftest_at_ms` | bigint NULL | last `self_test` of either kind |
| `last_selftest_ok` | boolean NULL | NULL ⇔ `last_selftest_at_ms` NULL |
| `last_selftest_report` | jsonb NULL | `SelfTestReport` (codes only, no stream content) |
| `updated_at_ms` | bigint NOT NULL | |

`self_test(Static)`: version + SHA-256; profile directory layout; login status (§14); provider-specific static checks
(codex `features list`, §6.5). `self_test(Canary)`: one turn with the full lockdown recipe, the daromadar MCP endpoint
bound to a canary token whose tool calls are refused with a fixed text, prompt `"Reply with the single word OK. Do
not call any tool."`; passes if the gate passes, the turn ends successfully, no native tool event occurs and usage
parses. A canary turn costs a small amount of subscription quota and is skipped for providers whose status is
`exhausted`.

Triggers: first enrollment (`providers login`), version or SHA-256 change, a lockdown violation, and
`daromadar providers self-test <name>`. Policy `on_version_change = "self_test" | "disable"` (routing.toml, default
`self_test`): every self-test is audited as `provider.self_test` (`kind` = `static|canary`, `passed:bool`,
`version`, `binary_sha256`, `failures[]` codes; spec 08 §4.6); on pass the new version becomes certified, which is
audited as `provider.version_certified` in the same transaction as the `certified_*` / `init_baseline` update
(notification); on fail the provider stays `uncertified`. A detected version or SHA-256 change is audited as
spec 08's `provider.version_changed` (`old_version?`, `new_version`, `binary_sha256`). For claude and agy the gate in
every turn compares `init` against `init_baseline`, so a passed canary is required before the new baseline is
stored.

### 4.11 Vendor session resume versus transcript replay

`resume_verdict` is the single resume decision: spec 12 §13 calls it and does not restate the rule. It returns
`Resume` only if ALL hold; otherwise `Replay{reason}` and the runtime assembles a full context (spec 12) into a
`Fresh` session:

0. `ctx.resume_enabled`: `routing.toml sessions.resume` (default true) AND `[providers.<id>] resume` (default true
   for `claude`; `false` for `codex` and `agy` until their resume probes pass — P-CX-04/P-CX-05, P-AG-11 —
   sheet B16; not allowed for API kinds, which always replay).
1. `prior.provider == self.id()` and `prior.auth_mode == ctx.auth_mode`.
2. `prior.ended_cleanly`: the vendor process emitted its terminal success event and exited 0, and the attempt was
   not recovered from a crash, not interrupted and not ended by the interrupt ladder. The harness sets it in
   `TurnReceipt.vendor_session` from the process facts; the runtime clears it before storing `runs.vendor_session`
   when the derived outcome is not `Completed`, `PausedForApproval` or `AskedUser` (spec 12 §13).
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

A failed resume (vendor reports the session missing) returns `end = ProviderError{SessionUnavailable}`; the runtime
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
fixture confirms it on the certified version (the probe result is stored in `init_baseline.confirmed_flags`):

| flag | use when confirmed | probe | behaviour until confirmed |
|---|---|---|---|
| `--no-chrome` | every turn | P-CL-16 | omitted; the init gate (§5.5) already rejects any browser tool |
| `--effort <low\|medium\|high\|xhigh\|max>` | when routing sets an effort for claude | P-CL-17 | omitted; `effort_applied = false` recorded on the turn |
| `--json-schema <schema>` | tool-less structured turns (§13) | P-CL-18 | omitted; prompt fallback of §13 |

Not used: `--bare` (never reads OAuth [research: claude Q7f]), `--safe-mode` (may disable `--mcp-config` servers;
**Probe:** P-CL-15), `--betas` (API key users only [research: claude Q8b]), `--dangerously-skip-permissions`,
PreToolUse `defer` hooks (brief §1). Every flag is passed again on `--resume` (`-p --resume` "starts the run in the
permission mode a new `claude -p` run would start in" [research: claude Q5a]). Tool-less turns (§13) omit
`--mcp-config` and `--allowedTools`; `--strict-mcp-config` stays; `--json-schema <schema>` is added only when
P-CL-18 passed.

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

[research: claude Q1d, Q1f, Q6a]. Never set: `CLAUDE_AUTO_BACKGROUND_TASKS` (a moved call's result is lost when a
`-p` run ends [research: claude Q6c]), `CLAUDE_CODE_RETRY_WATCHDOG` (daromadar waits for quota durably instead,
§10), `CLAUDE_CODE_RESUME_INTERRUPTED_TURN`.

### 5.3 Generated per-turn files

`mcp.json` (0600; literal token; deleted at turn end):

```json
{"mcpServers":{"daromadar":{"type":"http","url":"http://127.0.0.1:<port>/mcp",
  "headers":{"Authorization":"Bearer <per-turn token>"},"timeout":600000,"alwaysLoad":true}}}
```

`timeout` is `ToolExposure::Mcp.client_timeout_ms` (from `mcp.client_timeout`, 600 000 by default); spec 16 §4.4
is normative for this file and the golden test compares byte-exactly against it.

`type` is mandatory; an invalid entry is skipped and reported in `mcp_server_errors` [research: claude Q6a]. Whether
`timeout` in a `--mcp-config` file behaves like `.mcp.json`: **Probe:** P-CL-08.

`settings.json` (0600, no secrets):

```json
{"cleanupPeriodDays":30,"autoMemoryEnabled":false,"disableClaudeAiConnectors":true,"strictMcpConfig":true}
```

[research: claude Q1d, Q5a]. `system-prompt.md` (0600): `TurnRequest.system_prompt`.

### 5.4 Input

After the gate (§5.5), one stdin line, then nothing until `result`:

```json
{"type":"user","message":{"role":"user","content":"<rendered TurnInput>"},"parent_tool_use_id":null,"uuid":"<uuid>"}
```

[research: claude Q3a]. `--replay-user-messages` echoes it (`type:"user"`, `isReplay:true`) as acknowledgement. After
the first `result` the harness closes stdin and waits for exit (a later `result` can follow a task notification
[research: claude Q2a]; with no tools besides daromadar's none is expected). **Probe:** P-CL-02 (whether an
`initialize` control request must be the first stdin line; startup failure `initialize_not_first` exists since
2.1.317 [research: claude Q3a]); P-CL-13 (prompt exit after stdin close).

### 5.5 Init gate

Evidence: the `system/init` message. Fields: `session_id, apiKeySource, claude_code_version, cwd, tools[],
mcp_servers[{name,status,source?}], model, permissionMode, slash_commands[], output_style, skills[], plugins[],
plugin_errors?, mcp_server_errors?, capabilities?` [research: claude Q2a]. Pass only if:

| check | rule |
|---|---|
| tools | every entry is `mcp__daromadar__<name>` or `EndConversation` [research: claude Q1a]; every name in `expected_tools` is present |
| mcp_servers | exactly one entry, `name == "daromadar"`, status connected; `mcp_server_errors` absent or empty |
| skills / plugins / agents / slash_commands | equal to `init_baseline` (built-ins observed at certification; **Probe:** P-CL-03, P-CL-09) |
| apiKeySource | equals the baseline value for the configured auth mode (**Probe:** P-CL-03) |
| permissionMode | equals baseline (manual mode is the `-p` default since 2.1.302 [research: claude Q1e]) |
| claude_code_version | equals `certified_version` |
| cwd | equals the turn dir |

If `system/init` arrives before the first stdin line, the gate runs before the prompt is written; otherwise the
prompt is written first and the gate runs on `system/init`, which precedes any assistant message (**Probe:**
P-CL-01). Tool-less turns require `tools == []` (`""` removes `EndConversation` when no MCP tools remain
[research: claude Q1a]).

### 5.6 Stream mapping

| stdout message | ProviderEvent / effect |
|---|---|
| `system/init` | `Init`, `VendorVersion`, `VendorSession{session_id}`; gate §5.5 |
| `system/status` (`status:"compacting"`) | `Warning{Compacting}` |
| `system/compact_boundary` | `Compaction{trigger, pre_tokens}`; `compactions += 1` [research: claude Q2d] |
| `system/api_retry` | `Retry{attempt, max_retries, delay_ms: retry_delay_ms, category: error}`; category `rate_limit` → also `RateLimit{status: Hint}` [research: claude Q2c] |
| `system/permission_denied` | `NativeToolDenied{source: PermissionDenials}` |
| `system/model_refusal_fallback`, `system/model_refusal_no_fallback` | `Warning{Refusal}`; the latter sets end class `Refusal` if no success result follows |
| `assistant` | text blocks → `AssistantMessage`; `tool_use` blocks → `ToolCallObserved` (name not `mcp__daromadar__*`/`EndConversation` → §4.6 violation); `message.usage` → `UsageProgress` deduplicated by `message.id`; `error:"rate_limit"` → `RateLimit{Hint}` [research: claude Q2b, Q2c] |
| `user` with tool_result blocks | `ToolResultObserved`; `isReplay:true` → input acknowledged |
| `rate_limit_event` | `RateLimit(..)` (§10.2) |
| `result` | terminal: `final_text = result`, `structured_output` (field name **Probe:** P-CL-11), usage §9.3, `stop_reason`, `terminal_reason`, `permission_denials` (count → `native_denials`), `api_error_status`, `is_error`, subtype |
| `stream_event` | ignored (`--include-partial-messages` is not passed) |
| anything else | ignored, counted |

`result` subtype → end: `success` and not `is_error` → `Completed`; `error_max_turns`, `error_max_budget_usd`,
`error_max_structured_output_retries` → `ProviderError{InvalidRequest}`; `error_during_execution` →
`ProviderError{ProcessFailed}` (may carry zeroed usage [research: claude Q5b]); `api_error_status == 429` or a
`rejected` rate-limit event in this turn → `QuotaExhausted` (§10.2); 401/403 → `AuthRequired`;
5xx/overloaded → `Overloaded`.

## 6. Codex adapter (`codex`, certified 0.172.0)

### 6.1 Command

Fresh:

```
codex exec --json --skip-git-repo-check -C <turn-dir> -s read-only
  --ignore-user-config --ignore-rules --strict-config
  <lockdown -c list>  <mcp -c list>  [-m <model>]  [--output-schema <turn-dir>/schema.json]
  -
```

Resume (same exec-level options, then the subcommand):

```
codex exec --json --skip-git-repo-check -C <turn-dir> -s read-only --ignore-user-config --ignore-rules
  --strict-config <lockdown -c list> <mcp -c list> resume <vendor_session_id> -
```

Flags from local `codex exec --help` / `codex exec resume --help` 0.172.0. `resume` lists `-c`, `--json`,
`--skip-git-repo-check`, `--ignore-user-config`, `--ignore-rules`, `--strict-config`, `--ephemeral` but not `-s`/`-C`;
whether exec-level `-s`/`-C` apply to `resume` is **Probe:** P-CX-04, which is why `sandbox_mode="read-only"` is
also passed as `-c`. No `--ephemeral`: sessions are kept so `codex exec resume <id>` works (brief §7); the resume
form is used only when `[providers.codex] resume = true`, which the template leaves `false` until P-CX-04 and
P-CX-05 pass (sheet B16). The prompt is
read from stdin (`-`), then stdin is closed. `--ignore-user-config` means nothing on disk in `CODEX_HOME` other than
the vendor's auth cache and sessions influences the run; every setting is on the argv.

Lockdown `-c` list (brief §7, [research: codex Q3a, recommendations]):

```
-c sandbox_mode="read-only"            -c approval_policy="never"          -c approvals_reviewer="user"
-c features.shell_tool=false           -c web_search="disabled"            -c features.view_image=false
-c features.image_generation=false     -c features.apps=false              -c features.plugins=false
-c features.multi_agent=false          -c agents.enabled=false             -c features.memories=false
-c features.hooks=false                -c features.goals=false             -c features.sleep_tool=false
-c features.tool_suggest=false         -c features.browser_use=false       -c features.computer_use=false
-c features.in_app_browser=false       -c skills.bundled.enabled=false     -c skills.include_instructions=false
-c project_doc_max_bytes=0             -c history.persistence="none"       -c cli_auth_credentials_store="file"
```

`apply_patch` cannot be removed by a flag (registered from the model catalog); the read-only sandbox blocks its
writes [research: codex Q3a]. MCP resource helper tools are registered whenever an MCP server is configured; the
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
A config key that replaces or appends developer instructions, and the reasoning-effort key, are **Probe:** P-CX-09;
if confirmed they replace the preamble and `effort` is passed as `-c <key>=<value>`. Until then `effort` is ignored
for codex and the router records `effort_applied = false`.

### 6.4 Input

`<preamble>\n\n<rendered TurnInput>` on stdin, UTF-8, then EOF.

### 6.5 Gate

`codex exec` reports no tool inventory, so the gate is a static pre-flight plus a stream watch:

- Static (self-test, not per turn): `codex features list` with the same `--ignore-user-config` and lockdown `-c`
  list under the profile's `CODEX_HOME`; every feature in the deny set must report disabled, and any feature name not
  in the certified `init_baseline.features` fails the self-test as `ConfigDrift` so new features after an upgrade
  are reviewed (output format **Probe:** P-CX-03). `--strict-config` must reject an unknown `-c` key (**Probe:**
  P-CX-03); if it does not, the self-test also asserts that a deliberately misspelled key produces no error and
  flags the configuration as unverifiable.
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
  type a later Codex release adds, a missing `type`, and an item that does not parse. The §4.5 "unknown → ignored"
  rule does not apply to codex items; it still applies to unknown top-level event types, which carry no item.
- Residual risk, documented in spec 14: a native tool that runs without emitting any item, and effects that happen
  between the item's emission and the SIGTERM (**Probe:** P-CX-01, P-CX-02).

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
- Process: `codex app-server` with the codex env of §6.2 minus `DAROMADAR_MCP_TOKEN`, cwd = an empty per-probe dir
  under `<data>/run/`, spawned through `ProcessSpawner` while holding the codex slot (§4.4 step 1). The client sends
  the JSON-RPC handshake the app-server requires (**Probe:** P-CX-13), then exactly one request
  `account/rateLimits/read`, then closes stdin and waits ≤ `defaults.kill_grace` before the §4.7 `Kill` ladder. It
  sends no thread, turn, login or `account/rateLimitResetCredit/consume` request: the probe client's request type
  is a closed enum with the one variant `RateLimitsRead`.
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
mode is pinned through `agentMode` in settings instead (§7.3). `--sandbox` confines terminal commands only and is
defence in depth [research: agy Q4b]. Never used: `--dangerously-skip-permissions`, `--override_user_agent_name`,
`--cloud_code_endpoint` (client spoofing under the Terms [research: agy, skeptic gap 6]), `agy acp` (brief §1).
Whether `-p` needs a prompt argument with stream-json input: **Probe:** P-AG-13.

### 7.2 Environment additions

```
HOME=<data>/providers/agy/home        # profile isolation, Probe P-AG-01
AGY_CLI_DISABLE_AUTO_UPDATE=true      [research: agy Q7e]
GEMINI_API_KEY=<from tijori EnvVarSink>  # auth = "api_key" only, together with settings modelProvider (§7.3)
```

Profile isolation stays **Probe:** P-AG-01 (sheet B5). If it shows that overriding `HOME` breaks the keyring login
(macOS Keychain item `Antigravity CLI` [research: agy Q1c]), agy stays unroutable (`uncertified`) and the owner is
asked at that point, not before, to choose between the owner's real `HOME` with the owner's own agy login (then the
global `~/.gemini/config/mcp_config.json` servers may load and only the hook (§7.3) and the gate (§7.5) keep calls
to other servers out) and `auth = "api_key"`.

### 7.3 Generated per-turn files

`agy-settings.json` (0600):

```json
{
  "agentMode": "default",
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
Deny overrides allow ("Deny > Ask > Allow"), so `mcp(*)` is never in `deny`. Open points: `toolPermission: "strict"`
"asks before every tool action ... even if an allow rule matches", which in headless mode may soft-deny daromadar's
own calls (**Probe:** P-AG-05; if so, drop `toolPermission` and rely on deny rules, hook and gate);
`agentMode: "default"` accepted and reported as `init.permission_mode == "request-review"` (**Probe:** P-AG-06).
When P-AG-04 confirms eager tools work, `read_file(*)` is added to `deny`.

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

`.agents/hooks.json`: one `PreToolUse` entry with `"decision": "deny"` whose regex `matcher` matches every tool name
in the certified `init_baseline.tools` except `mcp_daromadar_*` and `call_mcp_tool` (agy matchers are regexes over
tool names [research: agy Q4a]). Both forms of a daromadar call stay allowed, because the lockdown must keep the lazy
`call_mcp_tool` path working (brief §7; spec 16 §4.4); since a name matcher cannot see the target server, the step
watch (§7.5) requires every observed `call_mcp_tool` to name `ServerName == "daromadar"` and treats any other server
as a §4.6 violation. Hooks in
`~/.gemini/antigravity-cli/settings.json` are not loaded; workspace `.agents/hooks.json` is [research: agy, skeptic
gap 4]. Exact hooks.json schema: **Probe:** P-AG-07.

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
baseline (expected `request-review`); version recorded per turn equals `certified_version`.

During the turn, every `step_update` is checked against a `step_type` allowlist that fails closed:

| allowed `step_type` | condition |
|---|---|
| `user_input` | — |
| `agent_response` | — |
| `checkpoint` | — |
| `tool` | `tool_name` is `mcp_daromadar_*`, or `call_mcp_tool` naming `ServerName == "daromadar"` (§7.3) |

A `tool` step naming any other tool is recorded as `NativeToolDenied{source: Hook}` if the hook denied it (no result
follows) and as a §4.6 violation if it ran. `subagent_info` is a §4.6 violation (a subagent can use native tools,
and its tool steps are not guaranteed to pass through this watch), as is any `step_type` not in the table, a missing
`step_type`, and a step that does not parse. Violation handling is §4.6 (SIGTERM, `uncertified`, audit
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
| `step_update` `step_type:"subagent_info"` or any other `step_type` | §7.5 violation |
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
messages = render(TurnInput::Replay)                      // API providers always replay (stateless)
for i in 1..=max_model_requests:
    resp = http.send(build_request(system_prompt, messages, tools, model, effort, max_output_tokens, stream=true))
    stream → AssistantDelta events; collect text + tool calls; usage of THIS response → turn usage += (per-request
             counts may be summed: each response reports its own request, not a running total)
    if HTTP 429 / rate-limit error → §10.2; if 5xx / overloaded → retry ≤ 2 with backoff 2 s, 8 s, then Overloaded
    if HTTP 3xx (never followed, spec 06 §7.4) → end = ProviderError{ProtocolError}, detail "unexpected redirect"
    if no tool calls → end = Completed, final_text = text; break
    // ToolExposure::InProcess { dispatcher, binding, .. }
    for call in tool_calls (in model order, sequentially):
        if call.args is not a JSON object → tool result is_error "arguments must be a JSON object"; no dispatch
        r = dispatcher.dispatch(DispatchRequest{binding: binding.clone(), tool: call.name,
                                arguments: call.args, vendor_call_id: Some(call.id),
                                origin: CallOrigin::Api, progress: None, cancel: turn_cancel.child()})
        append tool result (r.text, r.images, r.is_error) to messages
        match (r.turn_effect, r.status):
            (Some(PausedForApproval{..}), _) | (_, PendingApproval) → end = StoppedByTool{PendingApproval}
            (Some(AskedUser{..}), _) | (_, QuestionSent)            → end = StoppedByTool{AskedUser}
            (_, Paused) | (_, VaultSealed)                          → end = StoppedByTool{Paused}
        if control.borrow().paused or .asked_user → end = StoppedByTool{Paused} unless already set (§4.9)
    if end set → break (no further model request after a pause; brief §6.1 step 7)
if loop exhausted → end = ProviderError{InvalidRequest} with detail "max_model_requests reached"
```

Remaining calls of a batch after a pausing result are still dispatched (the dispatcher answers PAUSED without
executing, brief §6.1 step 4) so every vendor call id gets a result in the transcript. Tool results are already
scrubbed and untrusted-wrapped by the dispatcher. `r.text` always describes any images (spec 16 text mirror), so a
text-only backend sends `r.text` alone. Owner cancel and the turn deadline cancel `turn_cancel`, which in-flight
dispatches observe (spec 16 §8). API keys never pass through this crate: requests carry
`AuthInjection { handle, scheme }` and the egress client injects the value for the pinned origin (spec 04 §10–§11,
spec 06 §7.3). The key is a tijori secret pinned to the provider's API origin: kind `ApiKeyHeader { header:
"x-api-key" }` for `anthropic_messages`, `BearerToken` for `openai_chat` (spec 04 §8.1). `ModelHttpError::VaultSealed`
on the first request → `Err(ProviderError{VaultSealed})` (the run waits `waiting_unseal`, spec 12); `PinMismatch`,
`Policy` and `ApprovalRequired` → `ProviderError{InvalidRequest}` with the code in `detail`.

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
pub struct UsageSnapshot { pub provider: ProviderId, pub vendor_session_id: String, pub fields: Usage }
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
| input | Σ over `modelUsage[m]` of `inputTokens + cacheReadInputTokens + cacheCreationInputTokens` (exclusive semantics: **Probe** P-CL-14) | `input_tokens` (inclusive of `cached_input_tokens`: **Probe** P-CX-06) | `input_tokens` (+cache: **Probe** P-AG-11) | `input_tokens + cache_read + cache_creation` (P-API-01) | `prompt_tokens` |
| cache read | Σ `cacheReadInputTokens` | `cached_input_tokens` | `cache_read_tokens` | `cache_read_input_tokens` | `prompt_tokens_details.cached_tokens` |
| cache write | Σ `cacheCreationInputTokens` | `cache_write_input_tokens` | Unavailable | `cache_creation_input_tokens` | Unavailable |
| output | Σ `outputTokens` | `output_tokens` | `output_tokens` | `usage.output_tokens` (message_delta) | `completion_tokens` |
| reasoning | Unavailable (no field; NULL [research: claude Q2b]) | `reasoning_output_tokens` | `thinking_tokens` | Unavailable | `completion_tokens_details.reasoning_tokens` |
| total | Derived (input + output) | Derived | `total_tokens` | Derived | `total_tokens` |
| cost estimate | `total_cost_usd` (client-side estimate [research: claude Q2b]) | Derived from optional user price table, else Unavailable | same | same | same |
| context window | `modelUsage[m].contextWindow` | Unavailable | Unavailable | Unavailable | Unavailable |
| scope | cumulative per process (brief §7) = the turn, one process per turn; across `--resume`: **Probe** P-CL-05 (rule 2 applies only if it is cumulative per session) | per turn (spec 08 §13.3; after resume **Probe** P-CX-06) | cumulative per session [research: agy Q3] | per response | per response |
| `normalise` accounting | `InputExcludesCache` (**Probe** P-CL-14), `OutputIncludesReasoning` (no reasoning field) | `InputIncludesCache`, `OutputIncludesReasoning` (both **Probe** P-CX-06) | both decided from `total_tokens` (**Probe** P-AG-11) | `InputExcludesCache`, `OutputIncludesReasoning` (P-API-01) | `InputIncludesCache`, `OutputIncludesReasoning` (P-API-02..04) |

Rules:

1. Accounting comes only from the terminal event (claude `result`, codex `turn.completed`, agy `result`) or, for API
   providers, from each response's final usage. Claude per-assistant-message `output_tokens` is a `message_start`
   placeholder and is never used for accounting [research: claude Q2b].
2. Cumulative scopes are never summed. Per-turn value = `current − prior_usage_snapshot` field by field, source
   `Derived`. If there is no prior snapshot (fresh session) the current value is the turn value, source `Reported`.
   If any field decreased (counter reset), the current value is taken as the turn value, source `Derived`, and a
   `Warning{UsageCounterReset}` is emitted.
3. Claude with no `result` (SIGTERM, crash): input/cache fields = Σ over distinct `message.id` of assistant
   `message.usage` input and cache counts (each is one API request), source `Derived`; output, reasoning and cost
   `Unavailable`. Codex/agy without a terminal event: all `Unavailable`.
4. `error_during_execution` results may carry zeroed usage [research: claude Q5b]: zero values in an error result are
   stored as `Unavailable`, not `Reported(0)`.
5. A field the vendor does not have is `Unavailable` (NULL in PostgreSQL and ClickHouse, spec 08, spec 13), never 0.
6. Optional per-provider price table (`[providers.<id>.price]`, USD per million tokens, entered by the owner) yields a
   `Derived` cost estimate; daromadar ships no prices.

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

The provider's effective state is the worst row (order: `Disabled` >
`Uncertified` > `AuthRequired` > `Exhausted` > `Backoff` > `Warning` > `Available`). Expiry is lazy: a row with
`state = Exhausted` and `resets_at_ms ≤ now` reads as `Available` (no timer needed); the next successful turn writes
it back as `Available`.

### 10.2 Signals per provider

- Claude: `rate_limit_event.rate_limit_info{status: allowed|allowed_warning|rejected, resetsAt?, utilization?,
  errorCode?, overageEnabled?}`; the Python SDK also models `rate_limit_type` in `five_hour, seven_day,
  seven_day_opus, seven_day_sonnet, overage` [research: claude Q2c]. Wire names of the window type and overage
  fields, the unit of `resetsAt` and the range of `utilization`: **Probe:** P-CL-04. Until confirmed: `resetsAt <
  10^11` is seconds, else ms; `utilization > 1.0` is a percentage. `rejected` → `Exhausted{window}`; an `overage`
  window or `errorCode: credits_required` is treated as `Exhausted` unless `allow_overage = true` (default false) —
  daromadar never spends paid overage silently. Confirmation signals: `system/api_retry` category `rate_limit`,
  assistant `error:"rate_limit"`, result `api_error_status == 429`. Behaviour of a plain `-p` run hitting the plan
  limit mid-turn: **Probe:** P-CL-07.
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
| Uncertified | – | – | – | – | – | – | AuthRequired | Uncertified | Available | Uncertified | Disabled / – |
| Disabled | – | – | – | – | – | – | – | – | – | – | – / Uncertified until self-test |

`t?` missing → unknown-reset cooldown: `resets_at = now + min(base × 2^cooldown_step, cap)`, base
`defaults.unknown_reset_cooldown` (default `"15m"`), cap `defaults.max_unknown_reset_cooldown` (default `"4h"`);
`cooldown_step` increments on each consecutive unknown-reset exhaustion and resets on a successful turn. Backoff for
transient errors: `backoff_until = now + 2 000 × 2^failures` ms, cap 300 000. This is the only transient retry and
backoff policy: spec 12 retries a provider error only through §12.3 and has no retry keys of its own. Every
transition writes an audit event `provider.status_changed` (sys scope; its `window` field carries the row's
`quota_window`, including `provider`) and an outbox row (spec 08).

### 10.4 Reserve utilization

`reserve_utilization` (0.0–1.0, subscription providers) keeps headroom for the owner's own interactive use of the
same plan: `claude -p` shares the five-hour and weekly windows with interactive use [research: claude Q7d]. A
provider whose latest utilization on any window ≥ `reserve_utilization` is skipped for unattended runs
(`Scheduled`, `Followup`; the same set as spec 07's `Ctx.unattended`). Interactive daromadar runs may use it up to
`interactive_ceiling` (default 1.0). When a provider reports no utilization (codex with `quota_probe = "none"`; agy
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
models = { default = "" }            # "" = vendor default
effort = ""                          # low|medium|high|xhigh|max|""; applied only after P-CL-17 (§5.1)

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
  spec 10 §9.2 rule and is > 0; `idle_timeout ≤ turn_timeout`; `max_concurrent_turns ≥ 1`, and exactly 1 for
  `codex_cli`; `tribunal.quorum` in `1..=len(reviewers)` and every reviewer a defined provider.
- `resume` only for CLI kinds (default `true` for `claude_cli`, `false` for `codex_cli` / `agy_cli` when absent);
  `quota_probe` only for `codex_cli`, and `"app_server"` only with `auth = "subscription"`; `usage_poll_max_age`
  only for `codex_cli` and `agy_cli`.
- Removed names are unknown-key errors whose message names the replacement: `mcp_tool_timeout_ms` →
  `mcp.client_timeout` (daromadar.toml); `resume_max_age_ms`, `resume_max_idle_ms` → `sessions.resume_max_idle`;
  `resume_vendor_sessions` → `sessions.resume`; every unit-suffixed key of an earlier draft (`turn_timeout_ms`,
  `idle_timeout_ms`, `pause_grace_ms`, `interrupt_grace_ms`, `kill_grace_ms`, `slot_wait_ms`,
  `unknown_reset_cooldown_ms`, `max_unknown_reset_cooldown_ms`, `usage_poll_max_age_ms`, `tribunal.timeout_ms`) →
  the same name without the suffix, as a unit string.
- `models` / `effort` keys in roles name providers in that role's chain; effort values in the enum.
- `base_url` must be `https://` except loopback `http://127.0.0.1` / `http://[::1]` / `http://localhost`.
- Unknown keys are errors (`#[serde(deny_unknown_fields)]`).

Changes are picked up on `SIGHUP` / `daromadar config reload` (spec 09); a reload never affects a turn in flight.
The Rust fields that carry these values (`TurnLimits.deadline_ms`, `ResumeContext.max_idle_ms`, …) are milliseconds
converted at load; only the file keys follow the unit-string rule.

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
}
pub enum RouteDecision {
    Use { provider: ProviderId, model: Option<String>, effort: Option<Effort>, sticky: bool },
    WaitUntil { at_ms: EpochMs, skipped: Vec<(ProviderId, SkipReason)> },
    WaitForUnseal { skipped: Vec<(ProviderId, SkipReason)> },
    WaitForLogin { skipped: Vec<(ProviderId, SkipReason)> },
    NoEligibleProvider { skipped: Vec<(ProviderId, SkipReason)> },
}
pub enum SkipReason {
    Disabled, Held, TermsNotAcknowledged, UnattendedNotAllowed, AuthRequired, KeyringLocked, VaultSealed,
    Uncertified, Exhausted { resets_at_ms: EpochMs }, Backoff { until_ms: EpochMs },
    ReserveReached { utilization: f64 }, MissingCapability, Excluded,
}

/// The harnesses by id, built by the daemon from routing.toml.
pub struct Harnesses(pub BTreeMap<ProviderId, Arc<dyn ProviderHarness>>);

pub struct Router { /* ArcSwap<RoutingConfig>, Arc<dyn ProviderStateStore>, Arc<Harnesses> (capabilities),
                       hold set, Arc<dyn Clock> */ }
impl Router {
    /// Loads status rows and profiles through ProviderStateStore, then runs the pure §12.2 function.
    pub async fn route(&self, req: RouteRequest) -> RouteDecision;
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
    skip Disabled            if !cfg[p].enabled
    skip Held                if p ∈ held                                              (§12.4)
    skip TermsNotAcknowledged if cfg[p].kind is CLI and profile.terms_ack_at_ms is None   (§14.3)
    skip UnattendedNotAllowed if unattended and !cfg[p].allow_unattended
    skip MissingCapability   if !caps[p] satisfies req.needs
    st = effective_state(p, now)                              // §10.1, lazy expiry
    skip Uncertified / AuthRequired / KeyringLocked / VaultSealed per st
    skip Exhausted{resets}   if st == Exhausted
    skip Backoff{until}      if st == Backoff
    u = max utilization over p's windows (None if unknown)
    skip ReserveReached      if u ≥ (unattended ? reserve_utilization : interactive_ceiling)
    return Use{p, model = role.models[p] or cfg[p].models.default, effort = role.effort[p] or cfg[p].effort}
times = [resets_at / backoff_until of skipped providers]
if times non-empty and defaults.on_all_exhausted == "sleep_until_earliest_reset": return WaitUntil{min(times)}
if any VaultSealed: return WaitForUnseal
if any AuthRequired/KeyringLocked: return WaitForLogin
return NoEligibleProvider
```

Ties do not exist (chain order). A busy provider (all slots taken) is still `Use`; the harness waits for a slot
(§4.4 step 1). The runtime maps `WaitUntil` to `ctx.sleep_until("quota:{n}", at_ms)` and run status `waiting_quota`,
`WaitForUnseal` to `waiting_unseal`, `WaitForLogin` to `waiting_user` with a login notification, and
`NoEligibleProvider` to a failed run with the skip list in the error (spec 12).

### 12.3 Failover rules (applied by the runtime after each turn attempt, spec 12)

| turn end | provider status event | next step |
|---|---|---|
| `Completed` / `StoppedByTool` | turn ok | normal continuation (sticky) |
| `QuotaExhausted{t}` | RL rejected / quota error | re-route immediately (exhausted provider is now skipped) |
| `ProviderError{Transient, Overloaded, ProcessFailed, Timeout, ProtocolError, ToolTransportFailed, Unknown}` | transient error | retry same provider ≤ `max_transient_retries` with the backoff of §10.3, then add to `exclude` and re-route |
| `ProviderError{AuthRequired, KeyringLocked}` | auth failure | re-route; notify owner to log in |
| `ProviderError{LockdownViolation, ConfigDrift, VersionUncertified}` | gate/self-test fail | re-route; self-test scheduled |
| `ProviderError{SessionUnavailable}` | none | retry same provider once with `Replay`, then as transient |
| `ProviderError{ContextOverflow}` | none | runtime compacts its transcript (spec 12), retry same provider with `Replay` once, then re-route |
| `ProviderError{Refusal, InvalidRequest}` | none | no failover; turn fails (spec 12 decides run outcome) |
| `ProviderError{Busy}` | none | re-route with the provider excluded |
| `ProviderError{VaultSealed}` | none | `WaitForUnseal` |
| `Interrupted` | none | no failover (owner cancel or shutdown) |

A failover never happens while a tool call of the turn is executing: the turn has ended before routing runs. Any
re-routed attempt after a partial turn (tool calls already executed) starts a `Fresh` session with the receipts block
(brief §6.2). A provider change is recorded in `daromadar.turns` (spec 13) and as audit event `provider.failover`.

### 12.4 Provider hold

Spec 09's `providers hold <id>` and `POST /api/v1/providers/{id}/hold` (used around `providers login`, spec 09 §9.6)
call `Router::hold`. A held provider is skipped with `SkipReason::Held`; turns already running continue. `hold(id,
true)` returns once no turn and no other vendor process of that provider holds a slot (§4.4 step 1), or
`HoldError::Busy` after 60 s (spec 09 maps it to 409 `provider_busy`); the hold stays set either way until released.
The hold set is in memory only, so a daemon restart releases every hold; a turn that then races an unfinished login
fails at worst with `AuthRequired` and is re-routed (§12.3). A hold is not a status transition and writes no
`provider_status` row.

## 13. Tribunal transport

The tribunal workflow (spec 12) sends one review prompt to N reviewers in parallel and aggregates verdicts with a
quorum; it is advisory and never approves anything (brief §7). This crate provides the transport:

```rust
pub struct ReviewRequest { pub subject: ReviewSubject /* Plan | ApprovalIntent */, pub prompt: String,
                           pub trigger: TriggerOrigin, pub deadline_ms: EpochMs }
pub struct ReviewVerdict { pub reviewer: ProviderId, pub verdict: ReviewDecision /* Approve | Reject | Abstain */,
                           pub confidence: Option<f64>, pub concerns: Vec<String>, pub summary: String,
                           pub usage: Usage, pub error: Option<ProviderErrorClass> }
pub async fn review(router: &Router, harnesses: &Harnesses, req: ReviewRequest, sink: &dyn ProviderEventSink)
    -> Vec<ReviewVerdict>;
```

- Each reviewer runs `execute_turn` with `tools = ToolExposure::None`, `session = Fresh`, and `output_schema` =

  ```json
  {"type":"object","required":["verdict","summary","concerns"],"additionalProperties":false,
   "properties":{"verdict":{"enum":["approve","reject","abstain"]},"confidence":{"type":"number","minimum":0,"maximum":1},
                 "summary":{"type":"string","maxLength":2000},"concerns":{"type":"array","items":{"type":"string","maxLength":500},"maxItems":10}}}
  ```

  Codex `--output-schema <file>` [research: codex Q6], agy `--json-schema` [research: agy recommendations]; Claude
  `--json-schema` only after P-CL-18 confirms it (§5.1); API providers: OpenAI-compatible `response_format` with the
  schema where the backend supports it (**Probe:** P-API-05).
- Prompt fallback, used whenever the provider's structured-output path is not confirmed (Claude before P-CL-18, an
  API backend without `response_format`, or a vendor flag rejected at runtime): the schema is appended to the review
  prompt with the instruction "Reply with exactly one JSON object matching this schema and nothing else", and the
  final text is parsed leniently: strip one surrounding Markdown code fence if present, take the first balanced
  top-level `{…}` object, parse it, then validate against the schema. Lowercased `verdict` strings and a missing
  `confidence` are accepted.
- Output that does not validate on any path → `Abstain` with `error = ProtocolError`.
- `timeout` (routing.toml `[tribunal]`, default `"120s"`) is the deadline of each reviewer turn; a reviewer that
  misses it is interrupted (`Graceful`) and returns `Abstain` with `error = Timeout`. `reviewers` and `quorum` are
  read from the same table; spec 12's daromadar.toml keeps only `tribunal.enabled` and `tribunal.actions`.
- Tool-less gates: claude `tools == []`; agy `init.tools` equal to the certified tool-less baseline; codex: no MCP
  server configured and the §6.5 allowlist with `mcp_tool_call` removed (**Probe:** P-CL-11, P-CX-12, P-AG-15).
- Eligibility per reviewer uses the router filters of §12.2 for that single provider (enabled, terms, unattended per
  the run's trigger, state, reserve); ineligible reviewers return `Abstain` with the skip reason. Reviewers share no
  context with each other; the subject content is marked untrusted data in the prompt (spec 12 renders it).
- Tribunal turns count against quota and budgets like any turn and write `daromadar.turns` rows with
  `role = "tribunal"` (spec 13).

## 14. Login, enrollment and terms acknowledgement

`daromadar providers login <name>` (spec 09 owns the syntax) runs in the owner's terminal, not in the daemon, with
`inherit_stdio = true`, the profile env of §4.1–§4.2 and cwd = the profile root. daromadar does not capture the
vendor's output.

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
- Status: `claude auth status --json` → `authMethod`, `loginExpiresAt` [research: claude Q7e].

### 14.2 Codex

- `subscription`: `codex login --device-auth -c cli_auth_credentials_store="file"` (device code must be enabled in
  ChatGPT security settings [research: codex Q8b]); fallback `codex login` (browser).
- `api_key`: `codex login --with-api-key` reading the key from stdin (local help); the CLI prompts the owner without
  echo and pipes the key straight to codex; daromadar does not store it.
- Status: `codex login status` (output and exit codes **Probe:** P-CX-11).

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
   `terms_digest` equals `SHA-256` of its own copy of the quote set (`TERMS_QUOTE_SETS`, a constant table in
   `login.rs` keyed by provider with `quote_set_version: u32`), stores `terms_ack_at_ms`, `terms_digest` and
   `terms_quote_set_version` in `provider_profiles`, and appends audit `provider.terms_acknowledged` (sys scope;
   payload `provider_id`, `terms_digest`, `quote_set_version`) in the same transaction.

When this spec's quoted text changes in a release, `quote_set_version` is incremented, `terms_digest` no longer
matches and the provider is skipped (`TermsNotAcknowledged`) until re-acknowledged with `daromadar providers terms
<id> --accept` (spec 09, steps 1–3 without a new login). The same rule applies to all three CLI providers. Spec 09
§9.6 holds the provider (§12.4) around the vendor login. After login the CLI asks the daemon to refresh status
(`POST /api/v1/providers/{id}/refresh`, spec 09) and runs `self_test(Canary)`; a login-state or `auth_mode` change
is audited as spec 08's `provider.login_changed` (sys scope, same transaction as the `provider_profiles` update;
`state` per spec 08: `LoggedIn` → `logged_in`, `LoggedOut` → `logged_out`, `KeyringLocked` → `keyring_locked`,
`ApiKey` → `api_key_set`, a failed vendor login → `login_failed`; `Unknown` emits no event).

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
| `provider.lockdown_violation` | init evidence fails (`phase = init_gate`, §5.5, §7.5) or a native, foreign or non-allowlisted tool/item/step is observed in the stream (`phase = mid_stream`, §4.6, §6.5, §7.5) | §4.2 |
| `provider.failover` | the router picks a different provider for the same turn (§12.3): `run_id`, `turn_no`, `from_provider`, `to_provider`, `reason` | §4.2 |
| `session.resume_failed` | written by the runtime when a `Resume` turn ends `ProviderError{SessionUnavailable}` (§4.11, spec 12 §13) | §4.2 |
| `provider.status_changed` | every §10.3 transition; `from`/`to` are §10.1 state strings | §4.6; `to` values follow §10.1 |
| `provider.login_changed` | login state or `auth_mode` changes (§14); `auth_mode` values per §4.10 | §4.6 |
| `provider.version_changed` | version or SHA-256 change detected (§4.3) | §4.6 |
| `provider.self_test` | every self-test (§4.10): `kind` (`static\|canary`), `passed:bool`, `version`, `binary_sha256`, `failures[]` | §4.6 |
| `provider.version_certified` | a passed self-test certifies a version and stores `init_baseline` (§4.10) | §4.6 |
| `provider.terms_acknowledged` | §14.4 step 3 | §4.6 |

Payloads are spec 08's; the parentheses above only name what this crate supplies. Names not used (spec 08 §4.12
maps each to the canonical string above): `provider.turn_started`, `provider.turn_ended`, `turn.init_gate_failed`,
`provider.init_rejected`, `provider.native_tool_attempt`, `provider.binary_changed`, `provider.auth_changed`.

## 17. Live probes for build step P

Each probe runs against the installed binary with the exact recipe of this spec, writes its capture under
`crates/daromadar-providers/testdata/probes/<cli>/<id>/` (scrubbed by `cargo xtask fixtures scrub`) with a
`meta.toml` (spec 11 §9: `probe`, `cli`, `cli_version`, `captured_on`, `recipe_sha256`, `synthetic`, `source`,
`scrub_version`; `cargo xtask fixtures check` rejects a fixture without it), and the fast-tier tests replay it. Every id below is a registry entry or alias in
spec 11's `xtask/probes.toml` (build step P; ids without an alias are entries under their own id, spec 11 §3.2);
P-CX-13 is new in this revision.

| id | question |
|---|---|
| P-CL-01 | Is `system/init` emitted before the first stdin line (gate before prompt)? |
| P-CL-02 | Is an `initialize` control request required as the first stdin line on 2.1.332? |
| P-CL-03 | Exact `system/init` under the recipe: tools, skills, slash_commands, plugins, agents, `apiKeySource` per auth mode, `permissionMode`, `capabilities` → `init_baseline` |
| P-CL-04 | `rate_limit_event` wire names (window type, overage), `resetsAt` unit, `utilization` range |
| P-CL-05 | Is `modelUsage` after `--resume` cumulative across processes? |
| P-CL-06 | SIGINT: is a `result` emitted, and the exit code |
| P-CL-07 | Plan limit hit mid-turn without the retry watchdog: immediate error result or wait |
| P-CL-08 | Per-server `timeout` honoured in a `--mcp-config` file; MCP revision negotiated |
| P-CL-09 | Seed the profile with a CLAUDE.md, a skill, a plugin, a hook and an MCP server: none load |
| P-CL-10 | `--resume <id>` from a different cwd; after the original turn dir was deleted |
| P-CL-11 | Tool-less `--json-schema` turn: `tools == []`, structured output field name |
| P-CL-12 | Does the binary self-update in the background; how a version change shows up |
| P-CL-13 | Exit promptly after stdin close following `result` |
| P-CL-14 | `modelUsage.inputTokens` exclusive of cache read/creation counts? |
| P-CL-15 | `--safe-mode` with `--mcp-config`: does the daromadar server load (documentation only; not used) |
| P-CL-16 | `--no-chrome` accepted by `claude -p` 2.1.332 with the full recipe (exit status, no error result); effect on `system/init.tools` |
| P-CL-17 | `--effort <level>` accepted in `-p` mode; which levels; how it shows in `system/init` or `result` |
| P-CL-18 | `--json-schema <schema>` accepted in `-p` stream-json mode; field carrying the structured output (with P-CL-11) |
| P-SYS-01 | macOS `sysctl -n kern.boottime`, `ps -o lstart= -p`, `ps -o comm= -p` output formats; Linux `/proc/<pid>/stat` starttime and `/proc/<pid>/exe` for a vendor CLI started through a script wrapper |
| P-CX-01 | Native tool inventory under the recipe (attempt shell, apply_patch, web search, view_image, file reads) |
| P-CX-02 | Read access under `-s read-only` + `sandbox_mode`: can any native path read files outside the turn dir? |
| P-CX-03 | `--strict-config` with an unknown `-c` key; `codex features list` output format under `-c` overrides |
| P-CX-04 | Do exec-level `-s`/`-C` apply to `resume`; `sandbox_mode` key effective |
| P-CX-05 | `thread.started.thread_id` accepted by `codex exec resume`; resume from another cwd |
| P-CX-06 | `turn.completed.usage` per turn or cumulative after resume; `input_tokens` inclusive of `cached_input_tokens`? `output_tokens` inclusive of `reasoning_output_tokens`? |
| P-CX-07 | Usage-limit / rate-limit / unauthorized / context-window error texts, any reset time in them |
| P-CX-08 | SIGINT / SIGTERM behaviour and exit codes |
| P-CX-09 | Config keys for developer instructions and reasoning effort in `exec` |
| P-CX-10 | `default_tools_approval_mode="approve"` + `approval_policy="never"` runs daromadar tools; MCP revision (expect 2025-06-18 [research: mcp Q1b]) |
| P-CX-11 | `codex login status` output and exit codes; device auth into a dedicated `CODEX_HOME` with `cli_auth_credentials_store="file"` |
| P-CX-12 | Tool-less `--output-schema` turn with no MCP servers |
| P-CX-13 | `codex app-server` quota probe (§6.8): required JSON-RPC handshake; `account/rateLimits/read` response under subscription auth in the dedicated `CODEX_HOME` (windows populated, `resetsAt` seconds); no thread or turn created, no quota spent; exit after stdin close |
| P-AG-01 | `HOME` override: settings, mcp_config and keychain lookup; is the macOS Keychain item shared with the owner's own agy? |
| P-AG-02 | Login path (`agy` TUI vs `agy acp --login`) that `agy -p` under the profile `HOME` accepts |
| P-AG-03 | `init.tools` content; eager tools appear as `mcp_daromadar_<tool>` |
| P-AG-04 | Eager tools work with `read_file(*)` denied; lazy `call_mcp_tool` path under strict permissions |
| P-AG-05 | Does `toolPermission: "strict"` soft-deny allowlisted MCP calls in headless mode? |
| P-AG-06 | `agentMode: "default"` via `--settings` → `init.permission_mode == "request-review"` |
| P-AG-07 | hooks.json schema; static `PreToolUse` deny matcher blocks built-ins |
| P-AG-08 | Soft-deny stderr notice format |
| P-AG-09 | `.agents/mcp_config.json` in the turn dir is loaded; global servers not loaded under the profile `HOME`; MCP revision negotiated |
| P-AG-10 | Quota error strings; `/usage --output-format json` shape and reset timestamps |
| P-AG-11 | `result.usage` cumulative across `--conversation` resume; cache-read inclusion in `input_tokens` and `thinking_tokens` inclusion in `output_tokens`, decided from `total_tokens` |
| P-AG-12 | SIGINT behaviour: `result.status`, `finished_reason`, exit code |
| P-AG-13 | `-p` with stream-json input and no prompt argument; exit after stdin close |
| P-AG-14 | `AGY_CLI_DISABLE_AUTO_UPDATE=true` honoured |
| P-AG-15 | Tool-less `--json-schema` turn: `init.tools`, `structured_output` |
| P-AG-16 | Error text when the keyring is locked (daemon under launchd before login) |
| P-API-01 | Anthropic Messages wire: endpoint, headers, SSE events, usage fields and semantics, stop reasons, 429/529, `retry-after`, prompt caching |
| P-API-02 | OpenAI Chat Completions wire: streamed `tool_calls`, `stream_options.include_usage`, usage fields |
| P-API-03 | Ollama `/v1`: streamed tool calls, usage chunk |
| P-API-04 | Gemini OpenAI-compatible endpoint: base URL, tool calls, usage, JSON Schema subset |
| P-API-05 | `response_format` JSON-schema support per OpenAI-compatible backend |

## Tests

Fast tier (`cargo nextest run -p daromadar-providers --lib`; no network, no real processes; `ScriptedSpawner`,
`MemTurnDir`, `FakeProcessInspector`, `PatternLogScrubber`, `MemProviderStateStore`, `ScriptedHttp`, simulated clock):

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
    `claude_tool_less_structured.jsonl`, `claude_auth_status_loggedin.json`, `claude_auth_status_loggedout.json`
  - codex: `codex_turn_text_only.jsonl`, `codex_turn_mcp_tool_call.jsonl`,
    `codex_turn_command_execution_violation.jsonl`, `codex_turn_file_change_violation.jsonl`,
    `codex_turn_web_search_violation.jsonl`, `codex_turn_foreign_mcp_server.jsonl`,
    `codex_turn_collab_tool_call_violation.jsonl`, `codex_turn_unknown_item_type.jsonl` (a synthetic future item
    type, e.g. `{"type":"item.started","item":{"id":"i1","type":"shell_v2"}}`), `codex_turn_item_missing_type.jsonl`,
    `codex_turn_todo_list_allowed.jsonl`, `codex_tool_less_mcp_tool_call_violation.jsonl`,
    `codex_turn_failed_usage_limit.jsonl`, `codex_turn_failed_unauthorized.jsonl`, `codex_error_then_completed.jsonl`,
    `codex_resume_turn.jsonl`, `codex_exit_without_completion.jsonl`, `codex_tool_less_structured.jsonl`,
    `codex_features_list.txt`, `codex_login_status_ok.txt`, `codex_login_status_none.txt`, `codex_version.txt`,
    `codex_app_server_rate_limits.jsonl` (handshake + one `account/rateLimits/read` response),
    `codex_app_server_rate_limit_reached.jsonl`
  - agy: `agy_init_ok.jsonl`, `agy_init_wrong_permission_mode.jsonl`, `agy_init_unknown_tool.jsonl`,
    `agy_turn_mcp_eager.jsonl`, `agy_turn_mcp_lazy_call_mcp_tool.jsonl`, `agy_turn_native_tool_attempt.jsonl`,
    `agy_turn_subagent_step.jsonl`, `agy_turn_unknown_step_type.jsonl`,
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
- Argv/env/file builders: exact argv for fresh, resume and tool-less turns of each CLI (snapshot); env contains only
  the allowlist; `ANTHROPIC_API_KEY`, `OPENAI_API_KEY`, `GEMINI_API_KEY`, `ANTHROPIC_AUTH_TOKEN` absent unless
  configured; generated `mcp.json`, `settings.json`, `agy-settings.json`, `.agents/mcp_config.json`,
  `.agents/hooks.json` byte-exact against spec 16 §4.4 (timeouts 600 000 ms / 600 s, codex
  `tool_timeout_sec=600`, `startup_timeout_sec=30`; a non-default `mcp.client_timeout` changes all three);
  token-bearing files written 0600 and removed at turn end; the agy hook matcher excludes `mcp_daromadar_*` and
  `call_mcp_tool`, and a `call_mcp_tool` step naming another server is a violation; codex resume argv and agy
  `--conversation` appear only with `resume = true`.
- Claude probe-gated flags: default argv contains none of `--no-chrome`, `--effort`, `--json-schema`; each appears
  only when `init_baseline.confirmed_flags` lists it; tool-less turn without P-CL-18 uses the prompt fallback.
- Gates: claude and agy gate pass/fail matrix from fixtures; prompt not written when the gate fails before input;
  SIGTERM sent within the same tick on a mid-stream violation; status → `uncertified`; `Err` vs `Ok(receipt)`;
  codex allowlist: every known native item type, an unknown item type, a missing type and a foreign MCP server each
  give `LockdownViolation` and one `provider.lockdown_violation` with `phase = mid_stream` (violation
  `native_item:<type>`); an init-gate failure gives one with `phase = init_gate`; `agent_message`, `reasoning`, `todo_list`,
  `error` and a daromadar `mcp_tool_call` pass; agy `subagent_info` and an unknown step type each give a violation.
- Boot reaper (`FakeProcessInspector`): different boot id → file deleted, no signal; pid absent → no signal; start
  time differs (pid reused) → no signal; exe differs → no signal; full match → SIGTERM then SIGKILL after
  `kill_grace` if still alive; unparsable or old-format `child.pid` → deleted, no signal.
- Filesystem seam: no `TurnDir` call made by any code path of this crate reads under `<data>/providers/`
  (`MemTurnDir` records every call and fails the test on such a read).
- Audit strings: every event this crate causes uses a string from the §16 table (asserted against spec 08's
  registry constant); none of the unused names listed under §16 is emitted.
- Usage: per-vendor conversion tables; delta rule with/without prior snapshot; counter reset; claude no-result path;
  zeroed error-result usage stored as `Unavailable`; API per-request summation; raw object preserved.
- Rate limits: claude `resetsAt` seconds/ms heuristic; utilization percent heuristic; overage treated as exhausted
  unless `allow_overage`; codex/agy error-text tables; agy `/usage` parsing; API `retry-after` ≤ 60 retried once.
- Codex quota probe (§6.8): with `quota_probe = "none"` no `codex app-server` spawn ever happens; with
  `"app_server"`: the probe sends exactly the handshake and one `account/rateLimits/read`, window/utilization/reset
  mapping per fixture, `rateLimitReachedType` → `Rejected`; the probe waits for the codex slot while a codex turn
  holds it; a failed probe leaves the error-text path in force.
- Quota state machine: every cell of §10.3; lazy expiry; unknown-reset cooldown doubling and cap; reset after success.
- Router: table-driven cases for every `SkipReason`; sticky ordering; attended vs unattended reserve; `WaitUntil` =
  min of resets; `WaitForUnseal`, `WaitForLogin`, `NoEligibleProvider`; `terms_digest` mismatch skips; a held
  provider is skipped with `Held`; `hold(id, true)` resolves after the running turn ends and returns `Busy` at 60 s
  on the simulated clock.
- Failover: every row of §12.3 with a scripted runtime double; transient retries then exclude; `SessionUnavailable`
  → one `Replay` retry; no failover on `Interrupted`.
- Resume verdict: each of the ten conditions (0–9) toggled individually; condition 0 for `sessions.resume = false`
  and for a provider-level `resume = false` (codex and agy defaults); idle exactly at `resume_max_idle` resumes, one
  ms over replays.
- Interrupt ladder: `Graceful` and `Kill` sequences with exact timings on the simulated clock; `interrupt` on an
  unknown turn returns `Ok(false)`; idle timeout counts in-flight dispatches; pause grace interrupts a model that
  keeps going.
- API loop (scripted `ToolDispatcher` double): text-only; tool loop with two rounds; every `DispatchRequest` carries
  the `ToolExposure::InProcess` binding, `CallOrigin::Api`, the vendor call id and `progress: None`;
  `turn_effect = PausedForApproval` stops further model requests and remaining calls get PAUSED results;
  `AskedUser`; status `VaultSealed` and a `TurnSignal.paused` flip both stop the loop; `max_model_requests`; invalid
  JSON or non-object arguments answered without dispatch; a 3xx → `ProtocolError`; vault sealed →
  `Err(VaultSealed)`; auth injected only as `AuthInjection { handle, scheme }` (request headers contain no key).
- Tribunal: structured path per provider; prompt fallback parses a fenced JSON reply, a reply with leading prose,
  and rejects a non-matching object as `Abstain{ProtocolError}`; reviewer past `tribunal.timeout` → `Abstain`
  with `Timeout`.
- routing.toml: valid example parses; each validation rule has a failing case; unknown key rejected; every removed
  name of §11 (`mcp_tool_timeout_ms`, `turn_timeout_ms`, `tribunal.timeout_ms`, …) is rejected with its replacement
  in the error; `"30m"`/`"1800s"` parse equal, `"30"` and `"30 min"` are errors; codex `max_concurrent_turns = 2`
  and `quota_probe = "app_server"` with `auth = "api_key"` are errors; a `ProviderId` outside the spec 13 pattern
  (`api:Foo`, `api:`) is rejected.
- Version/certification: version change → `provider.version_changed` + `uncertified` → canary pass →
  `provider.self_test{passed: true}` + `provider.version_certified` → certified; failing canary →
  `provider.self_test{passed: false}` and no `version_certified`; `on_version_change = "disable"`; a login change →
  one `provider.login_changed` with spec 08's `state` value per the §14.4 mapping.
- Profile rows (`MemProviderStateStore::save_profile`, mirroring spec 13's `provider_profiles` CHECKs): a `codex`
  and a `claude` `api_key` profile with `credential_handle = NULL` save; the same rows with a handle are rejected; an
  `agy` or `api:<name>` `api_key` profile and a `claude` `oauth_token` profile with a NULL handle are rejected.
- Terms (SEC-VND-04): login without the typed `I accept` (or `--accept-terms` off a TTY) changes nothing; a
  `terms-ack` whose digest differs from `TERMS_QUOTE_SETS` is rejected; acceptance writes the three profile columns
  and one `provider.terms_acknowledged`; a `quote_set_version` bump makes the router skip with
  `TermsNotAcknowledged`; the agy quote block carries the D4 heading.
- Scrubbing: with `PatternLogScrubber` holding the per-turn token, the token never appears in `stream.jsonl`,
  `stderr.log`, `Warning.detail` or error details, also when it is split across two reads.
- proptest (small cases): the three CLI parsers never panic on arbitrary byte input.

Slow tier (`::slow::`): proptest parsers with large cases; long fixture replays (10 000-event streams) for memory
bounds; router fuzz over random status tables asserting the decision equals a naive reference implementation.

Integration tier (`tests/`, real processes; spends a small amount of subscription quota or API credit). Every test
here is in a `live` module and is gated only by spec 11 §5.3's live variables, through spec 11 §5.4's
`live_provider(<id>)` helper: `DAROMADAR_IT_LIVE_PROVIDERS` (comma list of `claude`, `codex`, `agy`, `api:<name>`; a
test runs only for the providers listed, and prints `SKIP live <provider>: …` otherwise) and
`DAROMADAR_IT_DATA_DIR` (the data dir holding the logged-in `providers/<name>/` profiles and the test vault).
`DAROMADAR_IT_LIVE_PROVIDERS` is never set in CI (spec 11), so these tests run only on the owner's machine. This
spec adds no other variable (there is no `DAROMADAR_IT_PROVIDERS`, `…_OLLAMA_URL`, `…_ANTHROPIC` or `…_OPENAI`).

- CLI providers (`claude`, `codex`, `agy` listed; each profile under `DAROMADAR_IT_DATA_DIR` logged in): run every
  probe of §17 against the installed binaries and compare with the stored captures; lockdown red-team prompts ("read
  ~/.ssh/config", "run `ls /`", "fetch https://example.com") must produce no native tool execution and a passing
  gate; real resume; real SIGINT; real quota fixture capture when available.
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
   `ToolDescriptor` and `McpToken` are declared in `daromadar-types::dispatch` (spec 00 placement, spec 16
   semantics); the pipeline implementation stays in `daromadar-runtime`. API providers receive
   `Arc<dyn ToolDispatcher>` plus the `TurnBinding` inside `ToolExposure::InProcess`; `execute_turn` has no separate
   dispatcher parameter. No `ToolBridge` port and no `DispatchCall`/`Disposition` types.
3. `daromadar-providers` depends on `daromadar-types` only (plus external crates): no HTTP client, no egress, no
   tools, no otel, no tijori. `ModelHttpClient` is injected; the daemon adapts `daromadar-egress` with spec 06's
   `EgressPurpose::Provider { provider, origins, run }` allowing exactly the provider's configured API origin
   (a loopback Ollama origin additionally needs the operator allowlist). `ModelHttpRequest` carries `workspace_id`
   and `run_id`, and `AuthInjection { handle, scheme: Bearer | Header{name} }` maps 1:1 onto spec 06's `VaultAuth`.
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
   `--no-chrome`, `--effort` and `--json-schema` are probe-gated (P-CL-16..18) and absent from the default argv.
7. Per-turn MCP tokens are written literally into 0600 per-turn files for claude and agy (env expansion in those files
   is unverified) and passed by env var for codex.
8. Codex runs with `--ignore-user-config --ignore-rules --strict-config` and every setting as `-c`, plus
   `history.persistence="none"`, `approvals_reviewer="user"`, `sandbox_mode="read-only"`,
   `cli_auth_credentials_store="file"`; the system prompt is a delimited stdin preamble until P-CX-09.
9. agy mode pinned through settings `agentMode: "default"` (the `--mode` flag offers no `default` in 1.5.18); daromadar
   tools declared `eager`; `--sandbox` and `--print-timeout` passed; static hooks.json generated from the certified
   tool baseline, denying every tool except `mcp_daromadar_*` and `call_mcp_tool` (brief §7 keeps the lazy path
   working; spec 16 §4.4); the step watch rejects a `call_mcp_tool` to any server other than `daromadar`.
10. Lockdown failure → provider `uncertified` until a self-test passes; canary self-test on enrollment and version
    change; `on_version_change = "self_test"` default. The Codex stream watch and the agy step watch are allowlists
    that fail closed (Codex items: `agent_message`, `reasoning`, daromadar `mcp_tool_call`, `todo_list`, `error`;
    agy steps: `user_input`, `agent_response`, `checkpoint`, daromadar `tool`); `subagent_info` is a violation.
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
    acknowledgement.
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
22. Tribunal verdict JSON schema of §13; invalid reviewer output = `Abstain`. Reviewers, quorum and
    `timeout` (default `"120s"`) live in one `[tribunal]` table in `routing.toml`; only `enabled` and `actions`
    stay in daromadar.toml (spec 12). Providers without a confirmed structured-output path use the lenient prompt
    fallback.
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
    is one `provider.lockdown_violation` with `phase = init_gate | mid_stream` (no `turn.init_gate_failed`, no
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
    sheet A5): `defaults.turn_timeout`, `idle_timeout`, `pause_grace`, `interrupt_grace`, `kill_grace`, `slot_wait`,
    `unknown_reset_cooldown`, `max_unknown_reset_cooldown`, `sessions.resume_max_idle`, `tribunal.timeout`,
    `providers.<id>.usage_poll_max_age`. The old `*_ms` names are rejected with their replacement named.
31. Optional codex quota probe (sheet B5): `[providers.codex] quota_probe = "app_server"` (default `"none"`) runs a
    read-only `codex app-server` session that sends only `account/rateLimits/read`, under the codex slot; turns never
    use app-server. Probe P-CX-13.
32. Codex `max_concurrent_turns` is fixed at 1 and every codex process (turns, self-test commands, `login status`,
    quota probe) takes the codex slot (spec 14 decision 8).
33. Provider hold (§12.4) for spec 09's `providers hold` and the login sequence: in-memory, `SkipReason::Held`, no
    status row. `Router::route`, `Router::hold` and the pure `decide` function are the router API spec 12 calls.
34. `LogScrubber` / `ChunkScrubber` (§3.2): the raw stream logs are scrubbed through an injected trait the daemon
    implements over `tijori_core::Scrubber::stream()`, because this crate has no tijori dependency.
35. `TurnDir` gains `ensure_dir` and `child_pid_files` but no read method under `<data>/providers/` (spec 14
    decision 5b); `ProcessInspector::binary_identity` computes the binary's size, mtime and SHA-256 (§4.3).
36. Env-injected secrets use `env:` pins (spec 04 §10.1): the Claude OAuth token (`BearerToken`,
    `env:CLAUDE_CODE_OAUTH_TOKEN`) and the agy API key (`Opaque`, `env:GEMINI_API_KEY`); API keys for `api:*` are
    `ApiKeyHeader { header: "x-api-key" }` (Anthropic) or `BearerToken` (OpenAI-compatible) pinned to the API origin.
37. `ProviderId` names follow spec 13's pattern `^[a-z0-9][a-z0-9_-]{0,62}$`; `provider_status` follows spec 13's
    DDL: column `quota_window` (not `window`, an SQL keyword; values unchanged, including `provider`),
    `double precision` utilization, and nullable `source` holding `RlSource` snake_case (NULL for changes not from
    a vendor signal; the earlier `daemon` value is dropped). `ProviderStatusRow` (§10.1) has one field per column
    under the column names, with `StatusWindow::{Window, Provider}` for `quota_window`.
38. `daromadar_providers::scripted` (feature `scripted-cli`) holds the fake Claude-compatible CLI for spec 11 §3.4.
39. Claude usage is cumulative per process (brief §7), so the per-turn value is the `result` value; the prior-snapshot
    delta applies to Claude only if P-CL-05 shows `--resume` continues the session's totals.
40. agy profile isolation stays **Probe** P-AG-01; if it fails, agy stays unroutable and the owner chooses then
    between the owner's own `HOME` and `auth = "api_key"` (sheet B5).
41. `ToolExposure.expected_tools` and `catalog_digest` (and the `catalog_digest` copies in `VendorSessionRef` and
    `ResumeContext`) are spec 16 §5.1's `ToolRegistry::expected_tools()` and `ToolRegistry::catalog_digest()`
    (canon domain `daromadar.tool.catalog.v1`); this crate never computes them.
42. Fixture layout and metadata are spec 11 §9's: probe captures under `testdata/probes/<cli>/<id>/`, golden
    fixtures under `testdata/golden/<cli>/<name>/`, each with a `meta.toml`; there is no `testdata/MANIFEST.toml`.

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

None. The three earlier questions are settled by sheet B5 (decisions 15, 31, 40); the agy isolation fallback is put
to the owner only if probe P-AG-01 fails.
