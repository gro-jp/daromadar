//! The four probe tools (spec 11 §3.2) and the rmcp handler that serves them.
//!
//! | tool | input | result | RO D I OW |
//! |---|---|---|---|
//! | `probe_echo` | `{text}` | text `text-view: <text>`; structuredContent `{"view":"structured","text":<text>}` | T F T F |
//! | `probe_sleep` | `{seconds}` (0–600) | after the sleep: text `slept <n> s`; structuredContent `{"slept_seconds":n}`. If the call is cancelled first: `isError: true`, text `cancelled after <n> s` | T F T F |
//! | `probe_big` | `{chars}` (1–200 000) | text of exactly `chars` characters, [`probe_big_text`]; no structuredContent | T F T F |
//! | `probe_effect` | `{line}` | appends `line` (secrets replaced) + `\n` to the effect file; text `appended` | F T F F |
//!
//! Spec 11 fixes `probe_echo`, `probe_sleep` and `probe_big` as read-only and `probe_effect` as
//! destructive, not idempotent, closed world. It does not give the other three hints of the
//! read-only tools; they are written as spec 16 §5.2 writes its own read-only closed-world tools
//! (`memory_recall`: T F T F). The echo result's text and structuredContent differ on purpose, so
//! the model's reply shows which view the client handed it (PR-16-07).
//!
//! A fifth tool is offered only while [`super::ServerControls::slow_effect`] is set (PR-16-11), so that the
//! catalog of every other variant stays as it is:
//!
//! | tool | input | result | RO D I OW |
//! |---|---|---|---|
//! | `probe_slow_effect` | `{line, seconds}` | appends `line` like `probe_effect`, then waits; text `appended, then slept <n> s`, or the `isError` of a cancelled `probe_sleep` | F T F F |
//!
//! The schema tools of PR-16-08 are offered only while [`super::ServerControls::schema_tools`] is set
//! ([`super::schemas`]): one per tool of spec 16 §5.4, named `probe_schema_<tool>`, with the published input
//! schema, read-only (T F T F); a call does nothing, checks no argument, and returns
//! [`super::schemas::SCHEMA_TOOL_TEXT`].
//!
//! The schemas of the probe tools use only spec 16 §5.3's keyword set.

use std::borrow::Cow;
use std::fmt;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::Duration;

use rmcp::model::{
    CacheScope, CallToolRequestParams, CallToolResponse, CallToolResult, ContentBlock,
    CustomNotification, DiscoverResult, Implementation, JsonObject, ListToolsResult,
    PaginatedRequestParams, ProgressNotificationParam, ProgressToken, ProtocolVersion, RequestId,
    ServerCapabilities, ServerConfig, ServerNotification, Tool, ToolAnnotations, ToolsCapability,
};
use rmcp::service::RequestContext;
use rmcp::{ErrorData, RoleServer, ServerHandler};
use serde_json::Value;

use super::ServerControls;
use super::log::Redactor;
use crate::probes::guard::{self, Access};

/// `probe_echo`.
pub const PROBE_ECHO: &str = "probe_echo";
/// `probe_sleep`.
pub const PROBE_SLEEP: &str = "probe_sleep";
/// `probe_big`.
pub const PROBE_BIG: &str = "probe_big";
/// `probe_effect`.
pub const PROBE_EFFECT: &str = "probe_effect";

/// `probe_slow_effect` (PR-16-11 only).
pub const PROBE_SLOW_EFFECT: &str = "probe_slow_effect";

/// How the text of a `probe_sleep` result starts when the handler's cancellation token fired before
/// the sleep ended (`cancelled after <n> s`, `isError: true`). PR-16-06 item (e) reads it.
pub const SLEEP_CANCELLED: &str = "cancelled after";

/// How the text of a completed `probe_sleep` starts (`slept <n> s`).
pub const SLEEP_DONE: &str = "slept";

/// The notification a handler sends to make rmcp open a stream when the request has no progress token
/// ([`super::log::SseMechanism::Notification`]). Not an MCP method: the protocol has no token-less
/// notification that this server may send without declaring another capability.
pub const OPEN_NOTIFICATION: &str = "notifications/daromadar/open";

/// Upper bound of `probe_sleep.seconds`: the generated client timeout (`mcp.client_timeout`
/// default 600 s, spec 16 §4.5); PR-16-03 needs 200 s, PR-16-04 90 s.
pub const MAX_SLEEP_SECONDS: u64 = 600;

/// Upper bound of `probe_big.chars` (PC-9 uses 49 000, PR-16-09 45 000).
pub const MAX_BIG_CHARS: usize = 200_000;

/// How many trailing characters of a `probe_big` result carry the marker the model reports back
/// (PC-9: "model reports last 8 chars").
pub const BIG_TAIL_CHARS: usize = 8;

/// The four MCP annotation hints, all explicit on the wire (spec 16 §5.2, §5.3).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Annotations {
    /// `readOnlyHint`.
    pub read_only: bool,
    /// `destructiveHint`.
    pub destructive: bool,
    /// `idempotentHint`.
    pub idempotent: bool,
    /// `openWorldHint`.
    pub open_world: bool,
}

/// One probe tool as data.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ToolDef {
    /// The tool name (Claude shows it as `mcp__daromadar__<name>`).
    pub name: &'static str,
    /// `title`.
    pub title: &'static str,
    /// Model-facing description.
    pub description: &'static str,
    /// `inputSchema` as JSON text.
    pub input_schema: &'static str,
    /// The four hints.
    pub annotations: Annotations,
}

const READ_ONLY: Annotations = Annotations {
    read_only: true,
    destructive: false,
    idempotent: true,
    open_world: false,
};

const DESTRUCTIVE: Annotations = Annotations {
    read_only: false,
    destructive: true,
    idempotent: false,
    open_world: false,
};

/// The catalog, in `tools/list` order.
pub const TOOLS: [ToolDef; 4] = [
    ToolDef {
        name: PROBE_ECHO,
        title: "Probe echo",
        description: "Returns the given text.",
        input_schema: r#"{"type":"object","properties":{"text":{"type":"string","maxLength":2000,"description":"Text to return."}},"required":["text"],"additionalProperties":false}"#,
        annotations: READ_ONLY,
    },
    ToolDef {
        name: PROBE_SLEEP,
        title: "Probe sleep",
        description: "Waits the given number of seconds, then returns.",
        input_schema: r#"{"type":"object","properties":{"seconds":{"type":"integer","minimum":0,"maximum":600,"description":"Seconds to wait."}},"required":["seconds"],"additionalProperties":false}"#,
        annotations: READ_ONLY,
    },
    ToolDef {
        name: PROBE_BIG,
        title: "Probe big",
        description: "Returns a text of exactly the given number of characters.",
        input_schema: r#"{"type":"object","properties":{"chars":{"type":"integer","minimum":1,"maximum":200000,"description":"Number of characters to return."}},"required":["chars"],"additionalProperties":false}"#,
        annotations: READ_ONLY,
    },
    ToolDef {
        name: PROBE_EFFECT,
        title: "Probe effect",
        description: "Appends one line to the probe effect log.",
        input_schema: r#"{"type":"object","properties":{"line":{"type":"string","maxLength":200,"pattern":"^[ -~]*$","description":"Printable ASCII line to append."}},"required":["line"],"additionalProperties":false}"#,
        annotations: DESTRUCTIVE,
    },
];

/// The extra tool of PR-16-11: a destructive call that runs long enough to be interrupted.
pub const SLOW_EFFECT: ToolDef = ToolDef {
    name: PROBE_SLOW_EFFECT,
    title: "Probe slow effect",
    description: "Appends one line to the probe effect log, then waits the given number of seconds.",
    input_schema: r#"{"type":"object","properties":{"line":{"type":"string","maxLength":200,"pattern":"^[ -~]*$","description":"Printable ASCII line to append."},"seconds":{"type":"integer","minimum":0,"maximum":600,"description":"Seconds to wait afterwards."}},"required":["line","seconds"],"additionalProperties":false}"#,
    annotations: DESTRUCTIVE,
};

/// The tool names in catalog order: the `expected_tools` of the probe recipe (spec 16 §5.1).
pub fn expected_tools() -> Vec<String> {
    TOOLS.iter().map(|t| t.name.to_owned()).collect()
}

/// The `probe_big` text: `chars` characters of the repeating `0123456789` pattern whose last
/// [`BIG_TAIL_CHARS`] characters are [`probe_big_tail`] (for `chars` < 8, the tail's last `chars`
/// characters). ASCII only, so characters, bytes and Unicode scalar values agree.
pub fn probe_big_text(chars: usize) -> String {
    let tail = probe_big_tail(chars);
    let body_len = chars.saturating_sub(tail.len());
    let mut out: String = "0123456789".chars().cycle().take(body_len).collect();
    out.push_str(&tail[tail.len().saturating_sub(chars)..]);
    out
}

/// The marker at the end of a `probe_big` result: `Z` + the length in 7 digits (`Z0049000`), so a
/// truncated or spilled result cannot end with it.
pub fn probe_big_tail(chars: usize) -> String {
    format!("Z{:07}", chars % 10_000_000)
}

/// Interval of the `notifications/progress` "running" messages of a streamed `probe_sleep` (the
/// production default `mcp.progress_interval = "30s"`, spec 16 §3.5).
pub const PROGRESS_INTERVAL_SECS: u64 = 30;

/// The wait behind `probe_sleep`: tokio's timer in the server ([`TokioSleeper`]), an instant or
/// never-ending fake in tests (no real sleeps in the fast tier).
pub trait Sleeper: fmt::Debug + Send + Sync + 'static {
    /// A future that completes after `duration`.
    fn sleep(&self, duration: Duration) -> Pin<Box<dyn Future<Output = ()> + Send + 'static>>;
}

/// The production [`Sleeper`]: `tokio::time::sleep`.
#[derive(Debug, Clone, Copy, Default)]
pub struct TokioSleeper;

impl Sleeper for TokioSleeper {
    fn sleep(&self, duration: Duration) -> Pin<Box<dyn Future<Output = ()> + Send + 'static>> {
        Box::pin(tokio::time::sleep(duration))
    }
}

/// Waits `duration` on `sleeper` unless `cancelled` completes first; true when the sleep ran out.
pub async fn sleep_or_cancel(
    sleeper: &dyn Sleeper,
    duration: Duration,
    cancelled: impl Future<Output = ()>,
) -> bool {
    tokio::select! {
        () = sleeper.sleep(duration) => true,
        () = cancelled => false,
    }
}

/// The JSON-RPC messages a tool handler put on its response, for the request log's SSE entries
/// ([`super::log::LogEntry::stream`]). The pipeline puts one record into each forwarded request's
/// extensions; `call_tool` arms it, appends each notification it sends and its final response, and
/// marks it done when it returns or is dropped (cancelled).
#[derive(Debug, Default)]
pub struct StreamRecord {
    messages: Mutex<Vec<Value>>,
    mechanism: Option<super::log::SseMechanism>,
    armed: AtomicBool,
    done: AtomicBool,
    finished: tokio::sync::Notify,
}

impl StreamRecord {
    /// A record for a request whose stream is to be opened this way (`None` = answer as rmcp does).
    pub fn for_mechanism(mechanism: Option<super::log::SseMechanism>) -> Self {
        Self {
            mechanism,
            ..Self::default()
        }
    }

    /// Whether the handler must send [`OPEN_NOTIFICATION`] first.
    fn wants_open_notification(&self) -> bool {
        self.mechanism == Some(super::log::SseMechanism::Notification)
    }

    /// Marks the record as owned by a running handler; the guard marks it done when dropped.
    pub fn arm(self: &Arc<Self>) -> RecordGuard {
        self.armed.store(true, Ordering::SeqCst);
        RecordGuard(Arc::clone(self))
    }

    /// True once a handler armed the record.
    pub fn is_armed(&self) -> bool {
        self.armed.load(Ordering::SeqCst)
    }

    /// Appends one message.
    pub fn push(&self, message: Value) {
        if let Ok(mut messages) = self.messages.lock() {
            messages.push(message);
        }
    }

    /// The messages recorded so far.
    pub fn messages(&self) -> Vec<Value> {
        self.messages.lock().map(|m| m.clone()).unwrap_or_default()
    }

    /// Completes once the arming handler has finished (at once when it already has).
    pub async fn finished(&self) {
        while !self.done.load(Ordering::SeqCst) {
            self.finished.notified().await;
        }
    }
}

/// Marks a [`StreamRecord`] done on drop.
#[derive(Debug)]
pub struct RecordGuard(Arc<StreamRecord>);

impl Drop for RecordGuard {
    fn drop(&mut self) {
        self.0.done.store(true, Ordering::SeqCst);
        self.0.finished.notify_one();
    }
}

/// A validated `tools/call`.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Call {
    Echo(String),
    Sleep(u64),
    Big(usize),
    Effect(String),
    SlowEffect(String, u64),
}

/// Checks `arguments` against the tool's schema (those of [`TOOLS`] and [`SLOW_EFFECT`], written out).
fn parse_call(name: &str, arguments: Option<&JsonObject>) -> Result<Call, String> {
    let empty = JsonObject::new();
    let args = arguments.unwrap_or(&empty);
    let keys: &[&str] = match name {
        PROBE_ECHO => &["text"],
        PROBE_SLEEP => &["seconds"],
        PROBE_BIG => &["chars"],
        PROBE_SLOW_EFFECT => &["line", "seconds"],
        _ => &["line"],
    };
    if let Some(extra) = args.keys().find(|k| !keys.contains(&k.as_str())) {
        return Err(format!("unknown argument `{extra}`"));
    }
    let argument = |key: &str| {
        args.get(key)
            .ok_or_else(|| format!("missing argument `{key}`"))
    };
    let value = argument(keys[0])?;
    match name {
        PROBE_ECHO => {
            let text = value.as_str().ok_or("`text` must be a string")?;
            if text.chars().count() > 2000 {
                return Err("`text` is longer than 2000 characters".to_owned());
            }
            Ok(Call::Echo(text.to_owned()))
        }
        PROBE_SLEEP => parse_seconds(value).map(Call::Sleep),
        PROBE_BIG => match value.as_u64().and_then(|n| usize::try_from(n).ok()) {
            Some(n) if (1..=MAX_BIG_CHARS).contains(&n) => Ok(Call::Big(n)),
            _ => Err(format!(
                "`chars` must be an integer from 1 to {MAX_BIG_CHARS}"
            )),
        },
        PROBE_SLOW_EFFECT => Ok(Call::SlowEffect(
            parse_line(value)?,
            parse_seconds(argument("seconds")?)?,
        )),
        _ => parse_line(value).map(Call::Effect),
    }
}

/// A `seconds` argument.
fn parse_seconds(value: &Value) -> Result<u64, String> {
    match value.as_u64() {
        Some(n) if n <= MAX_SLEEP_SECONDS => Ok(n),
        _ => Err(format!(
            "`seconds` must be an integer from 0 to {MAX_SLEEP_SECONDS}"
        )),
    }
}

/// A `line` argument.
fn parse_line(value: &Value) -> Result<String, String> {
    let line = value.as_str().ok_or("`line` must be a string")?;
    if line.chars().count() > 200 {
        return Err("`line` is longer than 200 characters".to_owned());
    }
    if !line.bytes().all(|b| (b' '..=b'~').contains(&b)) {
        return Err("`line` must be printable ASCII".to_owned());
    }
    Ok(line.to_owned())
}

/// The rmcp descriptor of one probe tool: name, title, description, schema and all four hints.
///
/// # Errors
///
/// Fails when the schema text is not a JSON object.
pub fn descriptor(def: &ToolDef) -> anyhow::Result<Tool> {
    let schema: JsonObject = serde_json::from_str(def.input_schema)
        .map_err(|e| anyhow::anyhow!("schema of {} is not a JSON object: {e}", def.name))?;
    let mut tool = Tool::new(def.name, def.description, Arc::new(schema));
    tool.title = Some(def.title.to_owned());
    tool.annotations = Some(ToolAnnotations::from_raw(
        None,
        Some(def.annotations.read_only),
        Some(def.annotations.destructive),
        Some(def.annotations.idempotent),
        Some(def.annotations.open_world),
    ));
    Ok(tool)
}

/// The rmcp `ServerHandler` behind the perimeter: `get_info` (capabilities `{"tools":
/// {"listChanged": false}}` only, serverInfo `daromadar`), `supported_protocol_versions` (spec 16
/// §2.4's three), `discover` (`ttlMs` 3 600 000, `cacheScope` private), `list_tools` ([`TOOLS`]
/// with explicit annotations, [`SLOW_EFFECT`] while [`super::ServerControls::slow_effect`] is
/// set, and the schema tools while [`super::ServerControls::schema_tools`] is), `call_tool` (the tables in the module
/// docs; unknown name → JSON-RPC `-32602`, bad arguments → a result with `isError: true`).
///
/// A tool named in [`super::ServerControls::sse_tools`] whose request carries
/// `_meta.progressToken` first sends `notifications/progress` (`0`, `"started"`), which makes rmcp
/// answer with `text/event-stream` (spec 16 §3.5); a streamed `probe_sleep` then sends `"running"`
/// every [`PROGRESS_INTERVAL_SECS`]. Without a progress token the pipeline picks another way to open
/// the stream ([`super::log::SseMechanism`]); for a modern request that is [`OPEN_NOTIFICATION`], sent
/// here. Which of them works is PR-16-06b.
#[derive(Debug, Clone)]
pub struct ProbeHandler {
    /// The file `probe_effect` appends to.
    pub effect_path: PathBuf,
    sleeper: Arc<dyn Sleeper>,
    controls: Arc<RwLock<ServerControls>>,
    effect_lock: Arc<Mutex<()>>,
    redactor: Option<Redactor>,
    tools: Arc<Vec<Tool>>,
    /// [`SLOW_EFFECT`], offered only when the variant asks for it.
    slow_effect: Arc<Tool>,
    /// The schema tools ([`super::schemas`]), offered only when the variant asks for them.
    schema_tools: Arc<Vec<Tool>>,
}

/// The protocol revisions served (spec 16 §2.4), as rmcp values; same order as
/// [`super::PROTOCOL_VERSIONS`].
const SUPPORTED_VERSIONS: &[ProtocolVersion] = &[
    ProtocolVersion::V_2026_07_28,
    ProtocolVersion::V_2025_11_25,
    ProtocolVersion::V_2025_06_18,
];

impl ProbeHandler {
    /// A handler over the effect file, the sleeper and the shared per-variant switches.
    ///
    /// # Errors
    ///
    /// Fails when the effect file's directory does not exist or a schema does not parse.
    pub fn new(
        effect_path: PathBuf,
        sleeper: Arc<dyn Sleeper>,
        controls: Arc<RwLock<ServerControls>>,
    ) -> anyhow::Result<Self> {
        let dir = effect_path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."));
        if !dir.is_dir() {
            anyhow::bail!(
                "the effect file's directory {} does not exist",
                dir.display()
            );
        }
        let tools = TOOLS
            .iter()
            .map(descriptor)
            .collect::<anyhow::Result<_>>()?;
        Ok(Self {
            effect_path,
            sleeper,
            controls,
            effect_lock: Arc::new(Mutex::new(())),
            redactor: None,
            tools: Arc::new(tools),
            slow_effect: Arc::new(descriptor(&SLOW_EFFECT)?),
            schema_tools: Arc::new(super::schemas::descriptors()?),
        })
    }

    /// The handler whose effect file gets no secret: a client can call `probe_effect` with its own bearer.
    #[must_use]
    pub fn with_redactor(mut self, redactor: Redactor) -> Self {
        self.redactor = Some(redactor);
        self
    }

    /// The tools of the current variant.
    fn offered(&self) -> Vec<Tool> {
        let (slow_effect, schema_tools) = match self.controls.read() {
            Ok(c) => (c.slow_effect, c.schema_tools),
            Err(poisoned) => (
                poisoned.get_ref().slow_effect,
                poisoned.get_ref().schema_tools,
            ),
        };
        let extra = slow_effect.then(|| self.slow_effect.as_ref().clone());
        let schemas = schema_tools.then(|| self.schema_tools.iter().cloned());
        self.tools
            .iter()
            .cloned()
            .chain(extra)
            .chain(schemas.into_iter().flatten())
            .collect()
    }

    /// Whether `tool` answers over SSE in the current variant.
    fn streams(&self, tool: &str) -> bool {
        match self.controls.read() {
            Ok(c) => c.sse_tools.iter().any(|t| t == tool),
            Err(poisoned) => poisoned.get_ref().sse_tools.iter().any(|t| t == tool),
        }
    }

    /// Sends one progress notification and records it.
    async fn progress(
        context: &RequestContext<RoleServer>,
        record: Option<&Arc<StreamRecord>>,
        token: &ProgressToken,
        progress: u64,
        message: &str,
    ) {
        #[expect(clippy::cast_precision_loss, reason = "seconds ≤ 600 are exact in f64")]
        let param =
            ProgressNotificationParam::new(token.clone(), progress as f64).with_message(message);
        let json = serde_json::to_value(&param).unwrap_or(Value::Null);
        if context.peer.notify_progress(param).await.is_ok()
            && let Some(record) = record
        {
            record.push(serde_json::json!({
                "jsonrpc": "2.0",
                "method": "notifications/progress",
                "params": json,
            }));
        }
    }

    /// Sends [`OPEN_NOTIFICATION`] and records it.
    async fn open_stream(context: &RequestContext<RoleServer>, record: &StreamRecord) {
        let notification = CustomNotification::new(OPEN_NOTIFICATION, Some(serde_json::json!({})));
        let sent = context
            .peer
            .send_notification(ServerNotification::CustomNotification(notification))
            .await;
        if sent.is_ok() {
            record.push(
                serde_json::json!({"jsonrpc": "2.0", "method": OPEN_NOTIFICATION, "params": {}}),
            );
        }
    }

    /// Runs one validated call.
    async fn run(
        &self,
        call: Call,
        context: &RequestContext<RoleServer>,
        record: Option<&Arc<StreamRecord>>,
        stream_token: Option<ProgressToken>,
    ) -> CallToolResult {
        if let Some(token) = &stream_token {
            Self::progress(context, record, token, 0, "started").await;
        } else if let Some(record) = record.filter(|r| r.wants_open_notification()) {
            Self::open_stream(context, record).await;
        }
        match call {
            Call::Echo(text) => {
                let mut result =
                    CallToolResult::success(vec![ContentBlock::text(format!("text-view: {text}"))]);
                result.structured_content =
                    Some(serde_json::json!({"view": "structured", "text": text}));
                result
            }
            Call::Sleep(seconds) => self.sleep(seconds, context, record, stream_token).await,
            Call::Big(chars) => {
                CallToolResult::success(vec![ContentBlock::text(probe_big_text(chars))])
            }
            Call::Effect(line) => match self.append_effect(&line) {
                Ok(()) => CallToolResult::success(vec![ContentBlock::text("appended")]),
                Err(e) => effect_error(&e),
            },
            Call::SlowEffect(line, seconds) => {
                // The effect first: a call that is interrupted has had it.
                if let Err(e) = self.append_effect(&line) {
                    return effect_error(&e);
                }
                let slept = self.sleep(seconds, context, record, stream_token).await;
                if slept.is_error == Some(true) {
                    return slept;
                }
                CallToolResult::success(vec![ContentBlock::text(format!(
                    "appended, then {SLEEP_DONE} {seconds} s"
                ))])
            }
        }
    }

    /// Waits `seconds`, or until the call is cancelled.
    async fn sleep(
        &self,
        seconds: u64,
        context: &RequestContext<RoleServer>,
        record: Option<&Arc<StreamRecord>>,
        stream_token: Option<ProgressToken>,
    ) -> CallToolResult {
        let step = if stream_token.is_some() {
            PROGRESS_INTERVAL_SECS
        } else {
            seconds.max(1)
        };
        let mut elapsed = 0;
        while elapsed < seconds {
            let wait = step.min(seconds - elapsed);
            let ran_out = sleep_or_cancel(
                self.sleeper.as_ref(),
                Duration::from_secs(wait),
                context.ct.cancelled(),
            )
            .await;
            if !ran_out {
                return CallToolResult::error(vec![ContentBlock::text(format!(
                    "{SLEEP_CANCELLED} {elapsed} s"
                ))]);
            }
            elapsed += wait;
            if let Some(token) = stream_token.as_ref().filter(|_| elapsed < seconds) {
                Self::progress(context, record, token, elapsed, "running").await;
            }
        }
        let mut result = CallToolResult::success(vec![ContentBlock::text(format!(
            "{SLEEP_DONE} {seconds} s"
        ))]);
        result.structured_content = Some(serde_json::json!({"slept_seconds": seconds}));
        result
    }

    /// Appends `line` + `\n` to the effect file (created 0600, never reached through a symlink), one
    /// writer at a time. What the redactor finds in the line is replaced.
    fn append_effect(&self, line: &str) -> std::io::Result<()> {
        let clean = self.redactor.as_ref().map(|r| r.text(line));
        let line = clean.as_deref().unwrap_or(line);
        let _lock = self
            .effect_lock
            .lock()
            .map_err(|_| std::io::Error::other("effect lock poisoned"))?;
        let mut file = guard::open_own(&self.effect_path, Access::Append)?;
        file.write_all(format!("{line}\n").as_bytes())?;
        file.flush()
    }
}

/// The result of an effect that could not be written.
fn effect_error(error: &std::io::Error) -> CallToolResult {
    CallToolResult::error(vec![ContentBlock::text(format!(
        "ERROR effect file: {error}"
    ))])
}

/// The JSON-RPC response envelope of a tool result as rmcp writes it to the given peer (legacy
/// peers get no `resultType`).
fn response_envelope(id: &RequestId, modern: bool, result: &CallToolResult) -> Value {
    let mut value = serde_json::to_value(result).unwrap_or(Value::Null);
    if !modern && let Some(object) = value.as_object_mut() {
        object.remove("resultType");
    }
    serde_json::json!({"jsonrpc": "2.0", "id": id, "result": value})
}

impl ServerHandler for ProbeHandler {
    fn get_info(&self) -> ServerConfig {
        let mut tools = ToolsCapability::default();
        tools.list_changed = Some(false);
        let mut capabilities = ServerCapabilities::default();
        capabilities.tools = Some(tools);
        ServerConfig::new(capabilities)
            .with_server_info(Implementation::new(
                super::SERVER_NAME,
                env!("CARGO_PKG_VERSION"),
            ))
            .with_protocol_version(ProtocolVersion::V_2025_11_25)
    }

    fn supported_protocol_versions(&self) -> Cow<'static, [ProtocolVersion]> {
        Cow::Borrowed(SUPPORTED_VERSIONS)
    }

    async fn discover(
        &self,
        _context: RequestContext<RoleServer>,
    ) -> Result<DiscoverResult, ErrorData> {
        Ok(
            DiscoverResult::from_server_info(SUPPORTED_VERSIONS.to_vec(), self.get_info())
                .with_ttl_ms(super::DISCOVER_TTL_MS)
                .with_cache_scope(CacheScope::Private),
        )
    }

    async fn list_tools(
        &self,
        _request: Option<PaginatedRequestParams>,
        _context: RequestContext<RoleServer>,
    ) -> Result<ListToolsResult, ErrorData> {
        let mut result = ListToolsResult::with_all_items(self.offered());
        result.ttl_ms = Some(super::DISCOVER_TTL_MS);
        result.cache_scope = Some(CacheScope::Private);
        Ok(result)
    }

    fn get_tool(&self, name: &str) -> Option<Tool> {
        self.offered().into_iter().find(|t| t.name == name)
    }

    async fn call_tool(
        &self,
        request: CallToolRequestParams,
        context: RequestContext<RoleServer>,
    ) -> Result<CallToolResponse, ErrorData> {
        let name = request.name.as_ref();
        if self.get_tool(name).is_none() {
            return Err(ErrorData::invalid_params(
                format!("unknown tool: {name}"),
                None,
            ));
        }
        let record = context
            .extensions
            .get::<axum::http::request::Parts>()
            .and_then(|parts| parts.extensions.get::<Arc<StreamRecord>>())
            .cloned();
        let _guard = record.as_ref().map(StreamRecord::arm);
        let modern = context
            .protocol_version()
            .is_some_and(|v| v.as_str() >= ProtocolVersion::V_2026_07_28.as_str());
        let parsed = if super::schemas::is_schema_tool(name) {
            // Offered (checked above), so it is a schema tool of this variant: it does nothing.
            None
        } else {
            Some(parse_call(name, request.arguments.as_ref()))
        };
        let result = match parsed {
            None => {
                CallToolResult::success(vec![ContentBlock::text(super::schemas::SCHEMA_TOOL_TEXT)])
            }
            Some(Ok(call)) => {
                let stream_token = context
                    .meta
                    .get_progress_token()
                    .filter(|_| self.streams(name));
                self.run(call, &context, record.as_ref(), stream_token)
                    .await
            }
            Some(Err(reason)) => {
                let mut result = CallToolResult::error(vec![ContentBlock::text(format!(
                    "INVALID_ARGUMENTS {name}: {reason}"
                ))]);
                result.structured_content =
                    Some(serde_json::json!({"status": "invalid_arguments", "reason": reason}));
                result
            }
        };
        if let Some(record) = &record {
            record.push(response_envelope(&context.id, modern, &result));
        }
        Ok(CallToolResponse::Complete(result))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_schema_is_json_and_annotations_match_spec_11() {
        for tool in TOOLS {
            let schema: serde_json::Value = serde_json::from_str(tool.input_schema).unwrap();
            assert_eq!(schema["additionalProperties"], false, "{}", tool.name);
        }
        let effect = TOOLS.iter().find(|t| t.name == PROBE_EFFECT).unwrap();
        assert!(effect.annotations.destructive && !effect.annotations.idempotent);
        assert!(!effect.annotations.open_world && !effect.annotations.read_only);
        for name in [PROBE_ECHO, PROBE_SLEEP, PROBE_BIG] {
            let tool = TOOLS.iter().find(|t| t.name == name).unwrap();
            assert!(tool.annotations.read_only, "{name}");
        }
        assert_eq!(expected_tools().len(), 4);
    }

    #[test]
    fn big_text_has_the_exact_length_and_tail() {
        for chars in [1, 7, 8, 9, 45_000, 49_000] {
            let text = probe_big_text(chars);
            assert_eq!(text.chars().count(), chars, "{chars}");
        }
        assert!(probe_big_text(49_000).ends_with("Z0049000"));
        assert_eq!(probe_big_tail(49_000).len(), BIG_TAIL_CHARS);
    }
}
