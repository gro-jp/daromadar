//! `cargo xtask probes server`: the probe MCP server of build step P (spec 11 §3.2 "Tooling").
//!
//! A minimal rmcp Streamable-HTTP server on `http://127.0.0.1:<ephemeral>/mcp` that behaves like the
//! production server at its perimeter (spec 16 §2.3: path, method, Host, Origin, bearer, content type,
//! size, batch, notifications) and in its rmcp configuration (spec 16 §2.5: stateless,
//! `json_response`, allowed hosts, Origin enforcement), but serves only four probe tools
//! ([`tools`]): `probe_echo`, `probe_sleep`, `probe_big`, `probe_effect`, each with all four
//! annotations explicit. PR-16-11's variants switch on a fifth, `probe_slow_effect`, and one of them
//! makes the server drop the connection of a running call; PR-16-08's variant switches on the schema tools, copies
//! of the published input schemas of spec 16 §5.4 that do nothing ([`schemas`], [`ServerControls`]).
//!
//! Every HTTP exchange is appended to a JSONL request log ([`log`]): the request (method, path,
//! headers with `Authorization` replaced by `REDACTED`, body) and the response (status, headers,
//! body), with every credential-like value replaced ([`log::Redactor`]). Unlike production (which never
//! logs rejected requests, spec 16 §2.3), the probe server logs rejected requests too: PM-2 needs to see
//! what a client sends after a 401.
//!
//! The server writes three files: the request log, the effect file next to it and, in the foreground, the
//! token file. None of them can be in the owner's real vendor directories, and none is reached through a
//! symlink ([`super::guard`]; [`log_paths`], [`SecretFile::create`]).
//!
//! The server runs in two ways:
//! - `cargo xtask probes server [--log <file>] [--token-file <file>] [--port <n>]` runs it in the
//!   foreground until Ctrl-C, SIGTERM, SIGHUP or SIGQUIT (owner debugging, and the agy/codex probes later);
//! - `cargo xtask probes run` starts it in-process with [`start_checked`] and stops it with
//!   [`ServerHandle::shutdown`] when the run ends.
//!
//! Nothing outside these files uses `rmcp` or `axum`, and only the signal listener of both subcommands
//! ([`super::run::interrupt`]) also uses `tokio` (spec 00 row 33: "probe server only", `probes server`
//! and `probes run`).

#[cfg(test)]
mod conformance;
mod connections;
pub mod log;
pub mod perimeter;
mod pipeline;
pub mod schemas;
pub mod system;
pub mod tools;

use std::fmt;
use std::io::Write as _;
use std::net::{Ipv4Addr, SocketAddr};
use std::os::unix::fs::{MetadataExt as _, OpenOptionsExt as _};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, RwLock};
use std::thread::JoinHandle;
use std::time::Duration;

use anyhow::Context as _;
use clap::Args;
use rmcp::transport::StreamableHttpServerConfig;
use rmcp::transport::streamable_http_server::session::never::NeverSessionManager;

use self::connections::Connections;
use self::log::{LogEntry, RequestLog};
use self::perimeter::PerimeterConfig;
use self::pipeline::{McpService, Shared};
use self::tools::{ProbeHandler, Sleeper, TokioSleeper};
use super::guard;

/// The one MCP path (spec 16 §2.1, §2.3 check 1).
pub const MCP_PATH: &str = "/mcp";

/// The bind host. Always the IPv4 loopback literal, never `0.0.0.0`, `::` or `localhost`
/// (spec 16 §2.1, CLAUDE.md rule 9).
pub const BIND_HOST: &str = "127.0.0.1";

/// `serverInfo.name` the probe server answers with. The client-side server key in the generated
/// configs is also `daromadar` (spec 16 §4.4), so tool names look exactly like production
/// (`mcp__daromadar__probe_echo`).
pub const SERVER_NAME: &str = "daromadar";

/// Protocol revisions served, newest first (spec 16 §2.4 `McpServer::protocol_versions`).
pub const PROTOCOL_VERSIONS: &[&str] = &["2026-07-28", "2025-11-25", "2025-06-18"];

/// The latest legacy (initialize-based) revision, answered to an unknown `initialize` version
/// (spec 16 §3.2).
pub const LATEST_LEGACY_VERSION: &str = "2025-11-25";

/// Request body limit, the production default `mcp.max_request_size = "4MiB"` (spec 16 §2.3 check 7).
pub const MAX_REQUEST_BYTES: usize = 4 * 1024 * 1024;

/// SSE keep-alive interval, the production default `mcp.sse_keep_alive = "15s"` (spec 16 §2.5).
pub const SSE_KEEP_ALIVE_SECS: u64 = 15;

/// `server/discover` and modern `tools/list` cache hint (spec 16 §3.3).
pub const DISCOVER_TTL_MS: u64 = 3_600_000;

/// Default request-log path when `--log` is not given, relative to the repository root; the file
/// name gets a timestamp label (`server-<label>.jsonl`).
pub const DEFAULT_LOG_DIR: &str = "target/probes/server";

/// Default token file of the foreground server, under `root`: one per start, so two servers never
/// share or delete each other's.
pub fn default_token_path(root: &Path, label: &str, pid: u32) -> PathBuf {
    root.join(DEFAULT_LOG_DIR)
        .join(format!("token-{label}-{pid}"))
}

/// How long [`ServerHandle::shutdown`] lets open exchanges finish after it has cancelled rmcp's
/// streams and handlers (the production default `mcp.shutdown_grace = "15s"` is for real turns;
/// a probe run has nothing worth waiting longer for).
pub const SHUTDOWN_GRACE: Duration = Duration::from_secs(5);

/// How long [`ServerHandle::finish_log`] waits for the server to have read what a client sent before it exited.
/// Long, because on a busy machine the server's thread may be late; it is spent only when something keeps a
/// connection open.
pub const DRAIN_WAIT: Duration = Duration::from_secs(30);

/// Arguments of `cargo xtask probes server`.
#[derive(Debug, Clone, Args)]
pub struct ServerArgs {
    /// JSONL request log to append to (default `target/probes/server/server-<timestamp>-<pid>.jsonl`). It and
    /// the effect file next to it (`.effects`) must be new or regular files, and an existing log must be one that no
    /// other server has open; symlinks, `..`, vendor state files, the vendor profiles in the data directory and
    /// every path that leads into `~/.claude`, `~/.codex` or `~/.gemini` are refused.
    #[arg(long, value_name = "FILE")]
    pub log: Option<PathBuf>,
    /// File that receives the bearer token clients must send: created 0600 (it must not exist) and
    /// removed when the server stops (default `target/probes/server/token-<timestamp>-<pid>`). The same
    /// paths are refused as for `--log`. The token is never printed and never put on a command line.
    #[arg(long, value_name = "FILE")]
    pub token_file: Option<PathBuf>,
    /// Port to bind on 127.0.0.1; 0 (the default) picks an ephemeral port.
    #[arg(long, default_value_t = 0, value_name = "PORT")]
    pub port: u16,
    /// An `Origin` value to accept (byte-equal match, spec 16 §2.3 check 4); repeatable. Default: none,
    /// so any request that carries an `Origin` header gets 403, like production.
    #[arg(long = "allowed-origin", value_name = "ORIGIN")]
    pub allowed_origins: Vec<String>,
}

/// A per-server bearer token in the production format: `dmcp_` + base64url without padding of 32
/// random bytes, 48 ASCII characters (spec 16 §4.1).
///
/// `Debug` and `Display` print `dmcp_***`. The value reaches a client only through a 0600 file (the
/// generated `mcp.json`, or `--token-file`), never argv, logs or the terminal.
#[derive(Clone, PartialEq, Eq)]
pub struct ProbeToken(String);

impl ProbeToken {
    /// The token prefix (spec 16 §4.1).
    pub const PREFIX: &'static str = "dmcp_";

    /// The token's length in ASCII characters (5 + 43).
    pub const LEN: usize = 48;

    /// A fresh token from 32 bytes of OS randomness (`/dev/urandom`; xtask is exempt from the
    /// determinism bans, spec 00 §9.1).
    ///
    /// # Errors
    ///
    /// Fails when the random device cannot be read.
    pub fn generate() -> anyhow::Result<Self> {
        Ok(Self::from_bytes(&system::random_bytes::<32>()?))
    }

    /// The token for 32 given bytes (tests, and the wrong-token variant of PM-2).
    pub fn from_bytes(bytes: &[u8; 32]) -> Self {
        Self(format!("{}{}", Self::PREFIX, base64url_nopad(bytes)))
    }

    /// The token text, for the 0600 files that carry it.
    pub fn expose(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for ProbeToken {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("dmcp_***")
    }
}

impl fmt::Display for ProbeToken {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("dmcp_***")
    }
}

/// base64url without padding (RFC 4648 §5), the token alphabet of spec 16 §4.1.
pub fn base64url_nopad(bytes: &[u8]) -> String {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let b = [
            chunk[0],
            chunk.get(1).copied().unwrap_or(0),
            chunk.get(2).copied().unwrap_or(0),
        ];
        let n = (u32::from(b[0]) << 16) | (u32::from(b[1]) << 8) | u32::from(b[2]);
        let symbols = chunk.len() + 1;
        for i in 0..symbols {
            let index = (n >> (18 - 6 * i)) & 0x3f;
            out.push(char::from(ALPHABET[index as usize]));
        }
    }
    out
}

/// Everything the server needs to start.
#[derive(Debug, Clone)]
pub struct ServerConfig {
    /// Port on [`BIND_HOST`]; 0 = ephemeral.
    pub port: u16,
    /// The one bearer token that authenticates (perimeter check 5).
    pub token: ProbeToken,
    /// Accepted `Origin` values (perimeter check 4); empty = reject every present `Origin`.
    pub allowed_origins: Vec<String>,
    /// The JSONL request log ([`log`]); created if missing, appended otherwise.
    pub log_path: PathBuf,
    /// The file `probe_effect` appends its `line` to, one line per call (the effect witness the
    /// checks read: an effect ran at most once per call).
    pub effect_path: PathBuf,
    /// The initial per-variant switches ([`ServerHandle::set_controls`] changes them while the
    /// server runs).
    pub controls: ServerControls,
}

/// Switches a runner flips between probe variants without restarting the server (the port, and
/// with it the generated `mcp.json`, stays the same for the whole `probes run`).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ServerControls {
    /// Answer every `/mcp` request with this rejection instead of running the perimeter (PM-2's
    /// 403 variant; Claude sends no `Origin`, so a real 403 cannot be provoked from the client).
    pub forced_rejection: Option<perimeter::Rejection>,
    /// Tools whose `tools/call` is to be answered with `text/event-stream` instead of one JSON body,
    /// for the SSE probes (PR-16-04, PR-16-06). How rmcp is made to open the stream before it has a
    /// result is itself PR-16-06b: the server tries one mechanism per kind of request
    /// ([`log::SseMechanism`]) and the log shows which one and whether a stream came out
    /// ([`log::LogEntry::sse`], `head_ms`, `stream`).
    pub sse_tools: Vec<String>,
    /// Offer [`tools::PROBE_SLOW_EFFECT`] besides the four normal tools (PR-16-11).
    pub slow_effect: bool,
    /// Offer the schema tools ([`schemas`]) besides the four normal tools (PR-16-08).
    pub schema_tools: bool,
    /// Close the TCP connection of one `tools/call` without an answer, while the call runs (PR-16-11). The
    /// first matching call that still runs when its drop is due uses it up, so a repeat is answered like any other
    /// call.
    pub drop_call: Option<DropCall>,
}

/// Which `tools/call` loses its connection, and when.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DropCall {
    /// The tool.
    pub tool: &'static str,
    /// Milliseconds after the request was logged. A call that is answered earlier keeps its connection.
    pub after_ms: u64,
}

/// The bound endpoint (spec 16 §2.1 `McpEndpoint`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Endpoint {
    /// The bound port.
    pub port: u16,
    /// `http://127.0.0.1:<port>/mcp`.
    pub url: String,
}

impl Endpoint {
    /// The endpoint for a bound port.
    pub fn for_port(port: u16) -> Self {
        Self {
            port,
            url: format!("http://{BIND_HOST}:{port}{MCP_PATH}"),
        }
    }
}

/// A running in-process server: a dedicated thread with its own tokio runtime.
#[derive(Debug)]
pub struct ServerHandle {
    /// Where clients connect.
    pub endpoint: Endpoint,
    /// The request log the server appends to.
    pub log_path: PathBuf,
    /// The token clients must present (never printed: `Debug` shows `dmcp_***`).
    token: ProbeToken,
    /// The log, shared with the server (for [`ServerHandle::log_mark`]).
    log: Arc<RequestLog>,
    /// The per-variant switches, shared with the server.
    controls: Arc<RwLock<ServerControls>>,
    /// The first request-log write failure.
    log_error: Arc<Mutex<Option<String>>>,
    /// How long [`ServerHandle::finish_log`] waits ([`DRAIN_WAIT`]).
    drain_wait: Duration,
    /// The connections, shared with the server.
    connections: Arc<Connections>,
    /// Tells the server thread to stop accepting and finish in-flight requests.
    shutdown: Option<tokio::sync::oneshot::Sender<()>>,
    /// The server thread; joined by [`ServerHandle::shutdown`].
    thread: Option<JoinHandle<anyhow::Result<()>>>,
}

impl ServerHandle {
    /// The sequence number the next log entry will get, so a runner can slice the log per probe
    /// variant (entries with `seq >= mark`).
    ///
    /// # Errors
    ///
    /// Fails when a line of the log could not be written.
    pub fn log_mark(&self) -> anyhow::Result<u64> {
        self.no_lost_line()?;
        Ok(self.log.peek_next_seq())
    }

    /// The log entries with `seq >= from` (one variant's slice), also while a request is being logged
    /// ([`RequestLog::since`]).
    ///
    /// # Errors
    ///
    /// Fails when the log cannot be read, or when a line of it could not be written.
    pub fn log_since(&self, from: u64) -> anyhow::Result<Vec<LogEntry>> {
        self.no_lost_line()?;
        self.log.since(from)
    }

    /// Fails once a request-log line could not be written: an evaluator would take what is missing for something
    /// that did not happen.
    fn no_lost_line(&self) -> anyhow::Result<()> {
        match self.log_error.lock().ok().and_then(|e| e.clone()) {
            Some(e) => anyhow::bail!("the probe server lost a request-log line: {e}"),
            None => Ok(()),
        }
    }

    /// The part of the log that belongs to a client that is gone and that began at `from`: waits until everything it
    /// sent has been read and answered ([`Connections::drain`], up to [`DRAIN_WAIT`]), then reads the log
    /// ([`RequestLog::finished_since`]).
    ///
    /// # Errors
    ///
    /// Fails when the log cannot be read, and when something of it is or may be missing: a line could not be
    /// written, the file ends in the middle of one or has a hole, or a connection is still open after the wait.
    pub fn finish_log(&self, from: u64) -> anyhow::Result<Vec<LogEntry>> {
        self.no_lost_line()?;
        let server = SocketAddr::from((Ipv4Addr::LOCALHOST, self.endpoint.port));
        self.connections.drain(server, self.drain_wait)?;
        self.no_lost_line()?;
        self.log.finished_since(from)
    }

    /// Every append to the log fails from now on.
    #[cfg(test)]
    pub(crate) fn break_log_for_test(&self) {
        self.log.break_for_test();
    }

    /// The token this server accepts (for the 0600 files that carry it).
    pub fn token(&self) -> &ProbeToken {
        &self.token
    }

    /// Replaces the per-variant switches; takes effect for the next request.
    ///
    /// # Errors
    ///
    /// Fails when the server thread is gone.
    pub fn set_controls(&self, controls: ServerControls) -> anyhow::Result<()> {
        if self.thread.as_ref().is_none_or(JoinHandle::is_finished) {
            anyhow::bail!("the probe server thread is gone");
        }
        match self.controls.write() {
            Ok(mut current) => *current = controls,
            Err(poisoned) => *poisoned.into_inner() = controls,
        }
        Ok(())
    }

    /// Stops the server (graceful shutdown, then joins the thread).
    ///
    /// # Errors
    ///
    /// Returns the server thread's error, or fails when the thread panicked or a request-log write
    /// failed while the server ran.
    pub fn shutdown(mut self) -> anyhow::Result<()> {
        self.stop()?;
        let log_error = self.log_error.lock().ok().and_then(|mut e| e.take());
        match log_error {
            Some(e) => Err(anyhow::anyhow!(
                "the probe server lost a request-log line: {e}"
            )),
            None => Ok(()),
        }
    }

    /// Signals the thread and joins it (idempotent).
    fn stop(&mut self) -> anyhow::Result<()> {
        if let Some(tx) = self.shutdown.take() {
            let _ = tx.send(());
        }
        match self.thread.take() {
            Some(thread) => thread
                .join()
                .map_err(|_| anyhow::anyhow!("the probe server thread panicked"))?,
            None => Ok(()),
        }
    }
}

impl Drop for ServerHandle {
    fn drop(&mut self) {
        let _ = self.stop();
    }
}

/// What the server reads from its host, injected so tests stay deterministic.
#[derive(Debug, Clone)]
pub struct Deps {
    /// `probe_sleep`'s wait.
    pub sleeper: Arc<dyn Sleeper>,
    /// The request log's clock (epoch milliseconds).
    pub clock: fn() -> i64,
}

impl Deps {
    /// The real timer and wall clock.
    pub fn production() -> Self {
        Self {
            sleeper: Arc::new(TokioSleeper),
            clock: system::now_ms,
        }
    }
}

/// Binds `127.0.0.1:<port>`, spawns the server thread and returns once the listener is bound.
///
/// The router is [`router`]; the runtime is a tokio current-thread runtime owned by the thread.
///
/// # Errors
///
/// Fails when the log cannot be opened or the port cannot be bound.
pub fn start(config: ServerConfig) -> anyhow::Result<ServerHandle> {
    start_with(config, Deps::production())
}

/// [`start`] with injected [`Deps`].
///
/// # Errors
///
/// As [`start`].
pub fn start_with(config: ServerConfig, deps: Deps) -> anyhow::Result<ServerHandle> {
    let log = Arc::new(RequestLog::open(&config.log_path, deps.clock)?);
    let listener = std::net::TcpListener::bind((BIND_HOST, config.port))
        .with_context(|| format!("cannot bind {BIND_HOST}:{}", config.port))?;
    listener
        .set_nonblocking(true)
        .context("cannot make the listener non-blocking")?;
    let port = listener
        .local_addr()
        .context("cannot read the bound address")?
        .port();
    let shared = Arc::new(build(&config, port, Arc::clone(&log), &deps)?);
    let controls = Arc::clone(&shared.controls);
    let log_error = Arc::clone(&shared.log_error);
    let connections = Arc::clone(&shared.connections);
    let (tx, rx) = tokio::sync::oneshot::channel::<()>();
    let thread = std::thread::Builder::new()
        .name("probe-server".to_owned())
        .spawn(move || serve_thread(listener, shared, rx))
        .context("cannot spawn the probe server thread")?;
    Ok(ServerHandle {
        endpoint: Endpoint::for_port(port),
        log_path: config.log_path,
        token: config.token,
        log,
        controls,
        log_error,
        drain_wait: DRAIN_WAIT,
        connections,
        shutdown: Some(tx),
        thread: Some(thread),
    })
}

/// The server thread: a current-thread runtime serving until the shutdown signal, then
/// cancelling rmcp's streams and handlers and giving open exchanges [`SHUTDOWN_GRACE`].
fn serve_thread(
    listener: std::net::TcpListener,
    shared: Arc<Shared>,
    stop: tokio::sync::oneshot::Receiver<()>,
) -> anyhow::Result<()> {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .context("cannot build the probe server runtime")?;
    runtime.block_on(async move {
        let listener =
            tokio::net::TcpListener::from_std(listener).context("cannot register the listener")?;
        let app = routes(Arc::clone(&shared));
        let stopping = Arc::new(tokio::sync::Notify::new());
        let signal = {
            let stopping = Arc::clone(&stopping);
            let shared = Arc::clone(&shared);
            async move {
                let _ = stop.await;
                shared.mcp.config.cancellation_token.cancel();
                shared.mcp_sse.config.cancellation_token.cancel();
                stopping.notify_one();
            }
        };
        let listener = connections::Listener {
            inner: listener,
            connections: Arc::clone(&shared.connections),
        };
        let app = app.into_make_service_with_connect_info::<connections::Unlogged>();
        let server = axum::serve(listener, app).with_graceful_shutdown(signal);
        tokio::select! {
            result = std::future::IntoFuture::into_future(server) => {
                result.context("the probe server failed")
            }
            () = async {
                stopping.notified().await;
                tokio::time::sleep(SHUTDOWN_GRACE).await;
            } => Ok(()),
        }
    })
}

/// The shared state of one server.
fn build(
    config: &ServerConfig,
    port: u16,
    log: Arc<RequestLog>,
    deps: &Deps,
) -> anyhow::Result<Shared> {
    let controls = Arc::new(RwLock::new(config.controls.clone()));
    let redactor = log::Redactor::new(config.token.clone());
    let handler = ProbeHandler::new(
        config.effect_path.clone(),
        Arc::clone(&deps.sleeper),
        Arc::clone(&controls),
    )?
    .with_redactor(redactor.clone());
    let service = |json_response: bool| -> McpService {
        let handler = handler.clone();
        McpService::new(
            move || Ok(handler.clone()),
            Arc::new(NeverSessionManager::default()),
            StreamableHttpServerConfig::default()
                .with_legacy_session_mode(false)
                .with_json_response(json_response)
                .with_sse_keep_alive(Some(Duration::from_secs(SSE_KEEP_ALIVE_SECS)))
                .with_allowed_hosts([BIND_HOST, "localhost"])
                .with_allowed_origins(config.allowed_origins.clone())
                .enforce_origin_validation()
                .with_max_request_body_bytes(MAX_REQUEST_BYTES),
        )
    };
    Ok(Shared {
        perimeter: PerimeterConfig {
            port,
            token: config.token.clone(),
            allowed_origins: config.allowed_origins.clone(),
            max_request_bytes: MAX_REQUEST_BYTES,
        },
        log,
        controls,
        mcp: service(true),
        mcp_sse: service(false),
        redactor,
        log_error: Arc::new(Mutex::new(None)),
        connections: Arc::new(Connections::default()),
    })
}

/// Every path and method goes to [`pipeline::serve`], which answers 404/405 itself, so even those
/// requests are logged.
fn routes(shared: Arc<Shared>) -> axum::Router {
    axum::Router::new().fallback(move |request: axum::extract::Request| {
        let shared = Arc::clone(&shared);
        async move { pipeline::serve(shared, request).await }
    })
}

/// The axum router: `/mcp` → [`perimeter`] checks → logging → rmcp `StreamableHttpService`
/// (stateless: `legacy_session_mode = false`, `json_response = true`, `allowed_hosts =
/// ["127.0.0.1", "localhost"]`, `enforce_origin_validation` with `allowed_origins`,
/// `sse_keep_alive = 15 s`; spec 16 §2.5) over [`tools::ProbeHandler`]; every other path → 404
/// (still logged). The router's per-variant switches start as `config.controls` and are not
/// reachable afterwards; [`start`] keeps them for [`ServerHandle::set_controls`].
///
/// # Errors
///
/// Fails when the handler cannot be built (effect file directory missing).
pub fn router(
    config: &ServerConfig,
    port: u16,
    log: Arc<RequestLog>,
) -> anyhow::Result<axum::Router> {
    Ok(routes(Arc::new(build(
        config,
        port,
        log,
        &Deps::production(),
    )?)))
}

/// A secret in a file of its own, removed again when this is dropped.
#[derive(Debug)]
pub struct SecretFile {
    path: PathBuf,
    /// Device and inode: a file that took its place is not ours to remove.
    id: (u64, u64),
}

impl SecretFile {
    /// Writes `text` to a **new** file `path`, mode 0600, creating the parent directory. An existing
    /// file or symlink is refused and left alone, and so is a path that is or may be in the owner's real
    /// `~/.claude`, `~/.codex` or `~/.gemini` ([`guard`]): one that is not plain absolute, one that
    /// cannot be resolved, every path while `home` is unknown, and one that was swapped after the check.
    /// Nothing is written before the last of these checks. The only way the token leaves the process
    /// besides `mcp.json`.
    ///
    /// # Errors
    ///
    /// Fails when the path exists or is refused, or when the file cannot be written.
    pub fn create(path: &Path, text: &str, home: Option<&Path>) -> anyhow::Result<Self> {
        Self::create_with(path, text, home, || {})
    }

    /// [`SecretFile::create`]; `checked` runs when every path check is done, just before the open.
    fn create_with(
        path: &Path,
        text: &str,
        home: Option<&Path>,
        checked: impl FnOnce(),
    ) -> anyhow::Result<Self> {
        let home = guard::known_home(home).context("the token file")?;
        let path = guard::prepare_file(path, home).context("the token file")?;
        checked();
        // `create_new` (O_EXCL) never follows a symlink.
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&path)
            .with_context(|| {
                format!(
                    "cannot create the token file {} (it must not exist)",
                    path.display()
                )
            })?;
        let meta = file
            .metadata()
            .with_context(|| format!("cannot check {}", path.display()))?;
        let secret = Self {
            path,
            id: (meta.dev(), meta.ino()),
        };
        guard::still_there(&secret.path, &file, home).context("the token file")?;
        file.write_all(text.as_bytes())
            .and_then(|()| file.flush())
            .with_context(|| format!("cannot write {}", secret.path.display()))?;
        Ok(secret)
    }
}

impl Drop for SecretFile {
    fn drop(&mut self) {
        let ours = std::fs::symlink_metadata(&self.path)
            .is_ok_and(|meta| (meta.dev(), meta.ino()) == self.id);
        if ours {
            let _ = std::fs::remove_file(&self.path);
        }
    }
}

/// The effect file that goes with a request log: `<name>.effects` for `<name>.jsonl`, and the whole name with
/// `.effects` appended for a log with another extension (or `.effects` itself would be both files).
pub fn effect_path_for(log_path: &Path) -> PathBuf {
    if log_path.extension().is_some_and(|e| e == "jsonl") {
        return log_path.with_extension("effects");
    }
    let mut name = log_path.as_os_str().to_owned();
    name.push(".effects");
    PathBuf::from(name)
}

/// The request log `log` and the effect file derived from it, both checked like the token file before
/// anything is opened ([`guard::prepare_file`]) and with their directory resolved. An existing regular
/// file is accepted: both files are appended to.
///
/// # Errors
///
/// Fails when the home is unknown or one of the two paths is refused.
pub fn log_paths(log: &Path, home: Option<&Path>) -> anyhow::Result<(PathBuf, PathBuf)> {
    let home = guard::known_home(home).context("the request log")?;
    let log = guard::prepare_file(log, home).context("the request log")?;
    let effects = guard::prepare_file(&effect_path_for(&log), home).context("the effect file")?;
    Ok((log, effects))
}

/// [`log_paths`] of `log`, when neither of the two is the token file. Names are compared without case, because the
/// files need not exist and the file system may not tell them apart.
///
/// # Errors
///
/// As [`log_paths`], and when two of the three paths name one file.
pub fn distinct_paths(
    log: &Path,
    token: &Path,
    home: Option<&Path>,
) -> anyhow::Result<(PathBuf, PathBuf)> {
    let paths = log_paths(log, home)?;
    let token = guard::prepare_file(token, guard::known_home(home)?).context("the token file")?;
    let same = |a: &Path, b: &Path| a.as_os_str().eq_ignore_ascii_case(b.as_os_str());
    for (path, what) in [(&paths.0, "the request log"), (&paths.1, "the effect file")] {
        if same(path, &token) {
            anyhow::bail!(
                "refusing {}: the token file and {what} would be the same file",
                token.display()
            );
        }
    }
    Ok(paths)
}

/// Refuses a path in a vendor profile: `<data>/providers` of the default data directory and of the one that the
/// environment names.
///
/// # Errors
///
/// Fails with the path.
pub fn refuse_profiles(
    path: &Path,
    get: &dyn Fn(&str) -> Option<std::ffi::OsString>,
) -> anyhow::Result<()> {
    let os = super::run::host_os();
    let default = |k: &str| get(k).filter(|_| !k.starts_with("DAROMADAR_"));
    for data in [
        super::run::resolve_data_dir(os, get),
        super::run::resolve_data_dir(os, &default),
    ] {
        let providers = data?.join("providers");
        guard::refuse_inside(path, &providers, "a vendor profile")?;
    }
    Ok(())
}

/// [`start`] with [`log_paths`] of `config.log_path`, asked again once the log is open: a directory that
/// was swapped for a symlink in between stops the server.
///
/// # Errors
///
/// As [`log_paths`] and [`start`].
pub fn start_checked(
    mut config: ServerConfig,
    home: Option<&Path>,
) -> anyhow::Result<ServerHandle> {
    let paths = log_paths(&config.log_path, home)?;
    (config.log_path, config.effect_path) = paths.clone();
    let handle = start(config)?;
    unchanged(&paths, home)?;
    Ok(handle)
}

/// Whether paths from [`log_paths`] still lead where they led then.
fn unchanged(paths: &(PathBuf, PathBuf), home: Option<&Path>) -> anyhow::Result<()> {
    if log_paths(&paths.0, home)? != *paths {
        anyhow::bail!(
            "refusing {}: its directory was replaced while the server started",
            paths.0.display()
        );
    }
    Ok(())
}

/// `cargo xtask probes server`: starts the server in the foreground with a fresh token, writes the
/// token to the token file (0600, new), prints the endpoint URL, the log path and the token file's
/// path on stdout, and runs until Ctrl-C, SIGTERM, SIGHUP or SIGQUIT. The token file is removed on the way out.
///
/// A relative `--log` or `--token-file` is resolved against the working directory. Both, and the effect
/// file, are checked before anything is written ([`log_paths`], [`SecretFile::create`]).
///
/// # Errors
///
/// Fails when the token file exists, a path is refused or the server cannot start.
pub fn run_cli(args: ServerArgs) -> anyhow::Result<()> {
    let root = crate::root::workspace_root();
    let label = super::run::timestamp_label(system::now_ms());
    let pid = std::process::id();
    let cwd = std::env::current_dir().context("reading the working directory")?;
    let home = std::env::var_os("HOME").map(PathBuf::from);
    let log_path = args.log.map_or_else(
        || default_log_path(&root, &log_label(&label, pid)),
        |log| cwd.join(log),
    );
    let token_file = args.token_file.map_or_else(
        || default_token_path(&root, &label, pid),
        |file| cwd.join(file),
    );
    for path in [&log_path, &token_file] {
        refuse_profiles(path, &|k| std::env::var_os(k))?;
    }
    let (log_path, effect_path) = distinct_paths(&log_path, &token_file, home.as_deref())?;
    // Handle the signals before the token file exists.
    let interrupt = super::run::interrupt::Interrupt::default();
    let listener = super::run::interrupt::listen(&interrupt)?;
    let token = ProbeToken::generate()?;
    let secret = SecretFile::create(&token_file, token.expose(), home.as_deref())?;
    let config = ServerConfig {
        port: args.port,
        token,
        allowed_origins: args.allowed_origins,
        effect_path: effect_path.clone(),
        log_path,
        controls: ServerControls::default(),
    };
    let handle = start_checked(config, home.as_deref())?;
    crate::output::line_lossy(&format!("probe server: {}", handle.endpoint.url));
    crate::output::line_lossy(&format!("request log: {}", handle.log_path.display()));
    crate::output::line_lossy(&format!("effect file: {}", effect_path.display()));
    crate::output::line_lossy(&format!(
        "token file (0600): {} (Ctrl-C stops the server)",
        token_file.display()
    ));
    while !interrupt.requested() {
        std::thread::sleep(Duration::from_millis(100));
    }
    let stopped = handle.shutdown();
    drop(secret);
    drop(listener);
    stopped
}

/// The label of a default log: the time has a resolution of a second, and two servers need two logs.
pub fn log_label(timestamp: &str, pid: u32) -> String {
    format!("{timestamp}-{pid}")
}

/// The default log path for a label ([`log_label`]), under `root`.
pub fn default_log_path(root: &Path, label: &str) -> PathBuf {
    root.join(DEFAULT_LOG_DIR)
        .join(format!("server-{label}.jsonl"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn token_has_the_production_shape_and_never_prints() {
        let token = ProbeToken::from_bytes(&[0; 32]);
        assert_eq!(token.expose().len(), ProbeToken::LEN);
        assert_eq!(
            token.expose(),
            format!("dmcp_{}", "A".repeat(43)),
            "32 zero bytes give the fixture placeholder of spec 11 §9"
        );
        assert_eq!(format!("{token:?}"), "dmcp_***");
        assert_eq!(token.to_string(), "dmcp_***");
    }

    #[test]
    fn base64url_matches_rfc_4648_vectors() {
        assert_eq!(base64url_nopad(b""), "");
        assert_eq!(base64url_nopad(b"f"), "Zg");
        assert_eq!(base64url_nopad(b"fo"), "Zm8");
        assert_eq!(base64url_nopad(b"foo"), "Zm9v");
        assert_eq!(base64url_nopad(b"foob"), "Zm9vYg");
        assert_eq!(base64url_nopad(&[0xfb, 0xff]), "-_8");
    }

    #[test]
    fn endpoint_is_loopback_mcp() {
        assert_eq!(Endpoint::for_port(4123).url, "http://127.0.0.1:4123/mcp");
    }

    #[test]
    fn a_token_file_is_new_private_and_removed_only_by_its_owner() {
        use std::os::unix::fs::{PermissionsExt as _, symlink};
        let dir = crate::verify::exec::scratch_dir("probe-token");
        let home = dir.join("home");
        std::fs::create_dir_all(home.join(".claude")).unwrap();
        let path = dir.join("sub/token");
        let file = SecretFile::create(&path, "t", Some(&home)).unwrap();
        let mode = std::fs::metadata(&path).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
        assert!(SecretFile::create(&path, "other", Some(&home)).is_err());
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "t");
        drop(file);
        assert!(!path.exists());

        // An existing file: refused, contents and mode unchanged, not deleted.
        let existing = dir.join("config.toml");
        std::fs::write(&existing, "owner data").unwrap();
        std::fs::set_permissions(&existing, std::fs::Permissions::from_mode(0o644)).unwrap();
        let err = SecretFile::create(&existing, "t", Some(&home)).unwrap_err();
        assert!(format!("{err:#}").contains("must not exist"), "{err:#}");
        // A symlink to it, and a dangling one.
        symlink(&existing, dir.join("link")).unwrap();
        symlink(dir.join("nowhere"), dir.join("dangling")).unwrap();
        for link in ["link", "dangling"] {
            assert!(
                SecretFile::create(&dir.join(link), "t", Some(&home)).is_err(),
                "{link}"
            );
            assert!(std::fs::symlink_metadata(dir.join(link)).is_ok(), "{link}");
        }
        assert!(!dir.join("nowhere").exists());
        assert_eq!(std::fs::read_to_string(&existing).unwrap(), "owner data");
        let mode = std::fs::metadata(&existing).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o644);

        // The owner's vendor directories.
        for bad in [".claude/token", ".Claude/token", ".codex/token"] {
            let err = SecretFile::create(&home.join(bad), "t", Some(&home)).unwrap_err();
            assert!(format!("{err:#}").contains("refusing"), "{bad}: {err:#}");
        }
        assert!(!home.join(".codex").exists());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn the_default_token_file_is_one_per_start() {
        let root = Path::new("/r");
        assert_ne!(
            default_token_path(root, "L", 1),
            default_token_path(root, "L", 2)
        );
        assert_eq!(
            default_token_path(root, "L", 7),
            Path::new("/r/target/probes/server/token-L-7")
        );
    }

    /// A scratch directory with a home that has a `.claude`.
    fn scratch_home(name: &str) -> (PathBuf, PathBuf) {
        let dir = crate::verify::exec::scratch_dir(name);
        let home = dir.join("home");
        std::fs::create_dir_all(home.join(".claude")).unwrap();
        (dir, home)
    }

    fn count(dir: &Path) -> usize {
        std::fs::read_dir(dir).unwrap().count()
    }

    #[test]
    fn a_missing_directory_and_dotdot_do_not_lead_the_token_into_the_vendor_home() {
        let (dir, home) = scratch_home("probe-token-dotdot");
        for bad in [
            "missing/../.claude/token",
            "missing/deeper/../../.claude/token",
            ".claude/../elsewhere/token",
        ] {
            let err = SecretFile::create(&home.join(bad), "t", Some(&home)).map(drop);
            assert!(err.is_err(), "{bad}");
            assert!(format!("{:#}", err.unwrap_err()).contains("`..`"), "{bad}");
        }
        let err = SecretFile::create(Path::new("token"), "t", Some(&home)).map(drop);
        assert!(format!("{:#}", err.unwrap_err()).contains("absolute"));
        assert_eq!(count(&home.join(".claude")), 0);
        assert_eq!(count(&home), 1, "no directory was created on the way");
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_token_file_without_a_known_home_is_refused() {
        let (dir, home) = scratch_home("probe-token-nohome");
        let path = home.join(".claude/token");
        let err = SecretFile::create(&path, "t", None).map(drop);
        assert!(format!("{:#}", err.unwrap_err()).contains("HOME"));
        let err = SecretFile::create(&dir.join("sub/token"), "t", Some(Path::new("home")));
        assert!(format!("{:#}", err.map(drop).unwrap_err()).contains("HOME"));
        assert!(!dir.join("sub").exists());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_token_file_is_not_created_through_a_symlink_that_leads_into_the_vendor_home() {
        use std::os::unix::fs::symlink;
        let (dir, home) = scratch_home("probe-token-links");
        symlink(home.join(".claude"), dir.join("to-claude")).unwrap();
        symlink(home.join(".codex"), dir.join("to-codex")).unwrap();
        for bad in ["to-claude/token", "to-claude/sub/token", "to-codex/token"] {
            let err = SecretFile::create(&dir.join(bad), "t", Some(&home)).map(drop);
            assert!(err.is_err(), "{bad}");
        }
        assert_eq!(count(&home.join(".claude")), 0);
        assert!(!home.join(".codex").exists());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_token_file_that_was_replaced_is_not_removed() {
        let (dir, home) = scratch_home("probe-token-replaced");
        let path = dir.join("token");
        let file = SecretFile::create(&path, "t", Some(&home)).unwrap();
        std::fs::rename(&path, dir.join("moved")).unwrap();
        std::fs::write(&path, "owner data").unwrap();
        drop(file);
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "owner data");
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_directory_or_file_swapped_after_the_check_gets_no_token() {
        use std::os::unix::fs::symlink;
        let (dir, home) = scratch_home("probe-token-swap");
        let vendor = home.join(".claude");
        let sub = dir.join("sub");
        let token = sub.join("token");
        // The directory becomes a symlink into the vendor home.
        let swap = || {
            std::fs::rename(&sub, dir.join("sub-before")).unwrap();
            symlink(&vendor, &sub).unwrap();
        };
        let err = SecretFile::create_with(&token, "secret", Some(&home), swap).map(drop);
        assert!(err.is_err());
        assert_eq!(count(&vendor), 0, "nothing is left in the vendor home");
        std::fs::remove_file(&sub).unwrap();
        // The directory becomes another one, and the file that was created is not the one there.
        let other = dir.join("other");
        std::fs::create_dir_all(&other).unwrap();
        let swap = || {
            std::fs::rename(&sub, dir.join("sub-gone")).unwrap();
            symlink(&other, &sub).unwrap();
        };
        let err = SecretFile::create_with(&token, "secret", Some(&home), swap).map(drop);
        assert!(err.is_err());
        assert_eq!(count(&other), 0);
        std::fs::remove_file(&sub).unwrap();
        // The file becomes a symlink.
        let swap = || symlink(vendor.join("token"), &token).unwrap();
        let err = SecretFile::create_with(&token, "secret", Some(&home), swap).map(drop);
        assert!(err.is_err());
        assert_eq!(count(&vendor), 0);
        assert!(
            std::fs::symlink_metadata(&token).is_ok(),
            "not ours to remove"
        );
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn the_default_log_works_also_with_target_on_another_disk() {
        let (dir, home) = scratch_home("probe-log-default");
        let dir = dir.canonicalize().unwrap();
        for (name, disk) in [("plain", None), ("linked", Some(dir.join("disk")))] {
            let root = dir.join(name);
            std::fs::create_dir(&root).unwrap();
            if let Some(disk) = &disk {
                std::fs::create_dir(disk).unwrap();
                std::os::unix::fs::symlink(disk, root.join("target")).unwrap();
            }
            let target = disk.unwrap_or_else(|| root.join("target"));
            let (log, effects) = log_paths(&default_log_path(&root, "L"), Some(&home)).unwrap();
            assert_eq!(log, target.join("probes/server/server-L.jsonl"));
            assert_eq!(effects, target.join("probes/server/server-L.effects"));
            assert!(!log.exists() && !effects.exists(), "checked, not created");
            let token = default_token_path(&root, "L", 1);
            drop(SecretFile::create(&token, "t", Some(&home)).unwrap());
            // Existing regular files are accepted: they are appended to.
            std::fs::write(&log, "").unwrap();
            std::fs::write(&effects, "").unwrap();
            unchanged(&(log, effects), Some(&home)).unwrap();
        }
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_log_or_an_effect_file_that_is_refused_creates_nothing() {
        use std::os::unix::fs::symlink;
        let (dir, home) = scratch_home("probe-log-refused");
        let vendor = home.join(".claude");
        symlink(&vendor, dir.join("to-claude")).unwrap();
        symlink(dir.join("nowhere"), dir.join("a.jsonl")).unwrap();
        symlink(dir.join("plain"), dir.join("b.effects")).unwrap();
        std::fs::write(dir.join("plain"), "owner data").unwrap();
        for (log, needle) in [
            (vendor.join("new/server.jsonl"), "the request log"),
            (dir.join("to-claude/new/server.jsonl"), "the request log"),
            (home.join("x/../.claude/server.jsonl"), "the request log"),
            (PathBuf::from("server.jsonl"), "the request log"),
            (dir.join("a.jsonl"), "the request log"),
            (dir.join("b.jsonl"), "the effect file"),
        ] {
            let err = format!("{:#}", log_paths(&log, Some(&home)).unwrap_err());
            assert!(err.starts_with(needle), "{}: {err}", log.display());
        }
        let err = format!("{:#}", log_paths(&dir.join("c.jsonl"), None).unwrap_err());
        assert!(err.contains("HOME"), "{err}");
        assert_eq!((count(&vendor), count(&home)), (0, 1));
        assert!(!dir.join("nowhere").exists());
        assert_eq!(
            std::fs::read_to_string(dir.join("plain")).unwrap(),
            "owner data"
        );
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_log_directory_swapped_after_the_check_is_noticed() {
        let (dir, home) = scratch_home("probe-log-swap");
        for target in [home.join(".claude"), dir.join("other")] {
            let logs = dir.join("logs");
            std::fs::create_dir_all(&target).unwrap();
            let paths = log_paths(&logs.join("server.jsonl"), Some(&home)).unwrap();
            unchanged(&paths, Some(&home)).unwrap();
            std::fs::remove_dir(&logs).unwrap();
            std::os::unix::fs::symlink(&target, &logs).unwrap();
            assert!(
                unchanged(&paths, Some(&home)).is_err(),
                "{}",
                target.display()
            );
            std::fs::remove_file(&logs).unwrap();
        }
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn the_log_the_effect_file_and_the_token_file_are_three_files() {
        let (dir, home) = scratch_home("probe-three-files");
        for log in ["run1.jsonl", "run1.effects", "run1", "run1.log"] {
            let log = dir.join(log);
            let (log, effects) = log_paths(&log, Some(&home)).unwrap();
            assert_ne!(log, effects);
        }
        let log = dir.join("a.jsonl");
        for token in ["a.effects", "A.effects", "a.jsonl"] {
            let err = distinct_paths(&log, &dir.join(token), Some(&home)).unwrap_err();
            assert!(
                format!("{err:#}").contains("the same file"),
                "{token}: {err:#}"
            );
        }
        distinct_paths(&log, &dir.join("token"), Some(&home)).unwrap();
        assert!(
            !log.exists() && !dir.join("token").exists(),
            "nothing is created"
        );
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn no_file_of_the_server_is_in_a_vendor_profile() {
        let (dir, home) = scratch_home("probe-profiles");
        let data = dir.join("data");
        std::fs::create_dir_all(data.join("providers/claude/config")).unwrap();
        std::os::unix::fs::symlink(data.join("providers"), dir.join("alias")).unwrap();
        let get = |k: &str| match k {
            "HOME" => Some(home.clone().into_os_string()),
            "DAROMADAR_DATA_DIR" => Some(data.clone().into_os_string()),
            _ => None,
        };
        let refused = |path: &Path| refuse_profiles(path, &get).is_err();
        let default = super::super::run::resolve_data_dir(super::super::run::host_os(), &|k| {
            (k == "HOME").then(|| home.clone().into_os_string())
        })
        .unwrap();
        for bad in [
            data.join("providers/claude/config/server.jsonl"),
            data.join("providers/x"),
            dir.join("alias/claude/config/x.jsonl"),
            default.join("providers/claude/config/x.jsonl"),
        ] {
            assert!(refused(&bad), "{}", bad.display());
        }
        for ok in [data.join("x.jsonl"), dir.join("x.jsonl"), default.join("x")] {
            assert!(!refused(&ok), "{}", ok.display());
        }
        std::fs::remove_dir_all(dir).unwrap();
    }
}
