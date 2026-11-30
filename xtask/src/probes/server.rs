//! `cargo xtask probes server`: the probe MCP server of build step P (spec 11 §3.2 "Tooling").
//!
//! A minimal rmcp Streamable-HTTP server on `http://127.0.0.1:<ephemeral>/mcp` that behaves like the
//! production server at its perimeter (spec 16 §2.3: path, method, Host, Origin, bearer, content type,
//! size, batch, notifications) and in its rmcp configuration (spec 16 §2.5: stateless,
//! `json_response`, allowed hosts, Origin enforcement), but serves only four probe tools
//! ([`tools`]): `probe_echo`, `probe_sleep`, `probe_big`, `probe_effect`, each with all four
//! annotations explicit.
//!
//! Every HTTP exchange is appended to a JSONL request log ([`log`]): the request (method, path,
//! headers with `Authorization` replaced by `REDACTED`, body) and the response (status, headers,
//! body), with every credential-like value replaced ([`log::Redactor`]). Unlike production (which never logs rejected requests, spec 16 §2.3), the probe server logs
//! rejected requests too: PM-2 needs to see what a client sends after a 401.
//!
//! The server runs in two ways:
//! - `cargo xtask probes server [--log <file>] [--token-file <file>] [--port <n>]` runs it in the
//!   foreground until Ctrl-C, SIGTERM or SIGHUP (owner debugging, and the agy/codex probes later);
//! - `cargo xtask probes run` starts it in-process with [`start`] and stops it with
//!   [`ServerHandle::shutdown`] when the run ends.
//!
//! Nothing outside these files uses `rmcp` or `axum`, and only the signal listener of both subcommands
//! ([`super::run::interrupt`]) also uses `tokio` (spec 00 row 33: "probe server only", `probes server`
//! and `probes run`).

#[cfg(test)]
mod conformance;
pub mod log;
pub mod perimeter;
mod pipeline;
pub mod system;
pub mod tools;

use std::fmt;
use std::io::Write as _;
use std::os::unix::fs::OpenOptionsExt as _;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, RwLock};
use std::thread::JoinHandle;
use std::time::Duration;

use anyhow::Context as _;
use clap::Args;
use rmcp::transport::StreamableHttpServerConfig;
use rmcp::transport::streamable_http_server::session::never::NeverSessionManager;

use self::log::{LogEntry, RequestLog};
use self::perimeter::PerimeterConfig;
use self::pipeline::{McpService, Shared};
use self::tools::{ProbeHandler, Sleeper, TokioSleeper};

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

/// Arguments of `cargo xtask probes server`.
#[derive(Debug, Clone, Args)]
pub struct ServerArgs {
    /// JSONL request log to append to (default `target/probes/server/server-<timestamp>.jsonl`).
    #[arg(long, value_name = "FILE")]
    pub log: Option<PathBuf>,
    /// File that receives the bearer token clients must send: created 0600 (it must not exist) and
    /// removed when the server stops (default `target/probes/server/token-<timestamp>-<pid>`). The
    /// token is never printed and never put on a command line.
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
    /// Fails when the log cannot be read.
    pub fn log_mark(&self) -> anyhow::Result<u64> {
        Ok(self.log.peek_next_seq())
    }

    /// The log entries with `seq >= from` (one variant's slice, read from the file).
    ///
    /// # Errors
    ///
    /// Fails when the log cannot be read.
    pub fn log_since(&self, from: u64) -> anyhow::Result<Vec<LogEntry>> {
        let entries = log::read_log(&self.log_path)?;
        Ok(log::slice(&entries, from, u64::MAX))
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
    let handler = ProbeHandler::new(
        config.effect_path.clone(),
        Arc::clone(&deps.sleeper),
        Arc::clone(&controls),
    )?;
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
        redactor: log::Redactor::new(config.token.clone()),
        log_error: Arc::new(Mutex::new(None)),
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
pub struct SecretFile(PathBuf);

impl SecretFile {
    /// Writes `text` to a **new** file `path`, mode 0600, creating the parent directory. An existing
    /// file or symlink is refused and left alone, and so is a path in the owner's real `~/.claude`,
    /// `~/.codex` or `~/.gemini`. The only way the token leaves the process besides `mcp.json`.
    ///
    /// # Errors
    ///
    /// Fails when the path exists or is refused, or when the file cannot be written.
    pub fn create(path: &Path, text: &str, home: Option<&Path>) -> anyhow::Result<Self> {
        if let Some(home) = home {
            crate::probes::guard::refuse_vendor_home(path, home).context("the token file")?;
        }
        if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
            std::fs::create_dir_all(parent)
                .with_context(|| format!("cannot create {}", parent.display()))?;
        }
        // `create_new` (O_EXCL) never follows a symlink.
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(path)
            .with_context(|| {
                format!(
                    "cannot create the token file {} (it must not exist)",
                    path.display()
                )
            })?;
        let guard = Self(path.to_path_buf());
        file.write_all(text.as_bytes())
            .and_then(|()| file.flush())
            .with_context(|| format!("cannot write {}", path.display()))?;
        Ok(guard)
    }
}

impl Drop for SecretFile {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

/// The effect file that goes with a request log: `<log without extension>.effects`.
pub fn effect_path_for(log_path: &Path) -> PathBuf {
    log_path.with_extension("effects")
}

/// `cargo xtask probes server`: starts the server in the foreground with a fresh token, writes the
/// token to the token file (0600, new), prints the endpoint URL, the log path and the token file's
/// path on stdout, and runs until Ctrl-C, SIGTERM or SIGHUP. The token file is removed on the way out.
///
/// # Errors
///
/// Fails when the token file exists or the server cannot start.
pub fn run_cli(args: ServerArgs) -> anyhow::Result<()> {
    let root = crate::root::workspace_root();
    let label = super::run::timestamp_label(system::now_ms());
    let log_path = args.log.unwrap_or_else(|| default_log_path(&root, &label));
    let token_file = args
        .token_file
        .unwrap_or_else(|| default_token_path(&root, &label, std::process::id()));
    let token_file = if token_file.is_absolute() {
        token_file
    } else {
        std::env::current_dir()
            .context("reading the working directory")?
            .join(token_file)
    };
    // Handle the signals before the token file exists.
    let interrupt = super::run::interrupt::Interrupt::default();
    let listener = super::run::interrupt::listen(&interrupt)?;
    let token = ProbeToken::generate()?;
    let home = std::env::var_os("HOME").map(PathBuf::from);
    let secret = SecretFile::create(&token_file, token.expose(), home.as_deref())?;
    let config = ServerConfig {
        port: args.port,
        token,
        allowed_origins: args.allowed_origins,
        effect_path: effect_path_for(&log_path),
        log_path,
        controls: ServerControls::default(),
    };
    let effect_path = config.effect_path.clone();
    let handle = start(config)?;
    crate::output::line(&format!("probe server: {}", handle.endpoint.url));
    crate::output::line(&format!("request log: {}", handle.log_path.display()));
    crate::output::line(&format!("effect file: {}", effect_path.display()));
    crate::output::line(&format!(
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

/// The default log path for a timestamp label, under `root`.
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
        let path = dir.join("sub/token");
        let file = SecretFile::create(&path, "t", None).unwrap();
        let mode = std::fs::metadata(&path).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
        assert!(SecretFile::create(&path, "other", None).is_err());
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "t");
        drop(file);
        assert!(!path.exists());

        // An existing file: refused, contents and mode unchanged, not deleted.
        let existing = dir.join("config.toml");
        std::fs::write(&existing, "owner data").unwrap();
        std::fs::set_permissions(&existing, std::fs::Permissions::from_mode(0o644)).unwrap();
        let err = SecretFile::create(&existing, "t", None).unwrap_err();
        assert!(format!("{err:#}").contains("must not exist"), "{err:#}");
        // A symlink to it, and a dangling one.
        symlink(&existing, dir.join("link")).unwrap();
        symlink(dir.join("nowhere"), dir.join("dangling")).unwrap();
        for link in ["link", "dangling"] {
            assert!(
                SecretFile::create(&dir.join(link), "t", None).is_err(),
                "{link}"
            );
            assert!(std::fs::symlink_metadata(dir.join(link)).is_ok(), "{link}");
        }
        assert!(!dir.join("nowhere").exists());
        assert_eq!(std::fs::read_to_string(&existing).unwrap(), "owner data");
        let mode = std::fs::metadata(&existing).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o644);

        // The owner's vendor directories.
        let home = dir.join("home");
        std::fs::create_dir_all(home.join(".claude")).unwrap();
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
}
