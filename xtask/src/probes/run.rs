//! `cargo xtask probes run [<group>] [--only <id>]… [--milestone <id>] [--max-turns <n>]`: runs live
//! probes against the installed vendor CLI (spec 11 §3.2 "Tooling", "Quota cap").
//!
//! One invocation:
//! 1. loads `xtask/probes.toml`, selects the entries ([`select`]: a group, `--only` ids or both;
//!    groups C and M only for now), orders them so a probe runs after the probes its plan depends
//!    on ([`order_by_dependencies`]; P-CL-12's binary observation goes last, so it sees the binary
//!    at the end of the invocation), and checks the milestone label ([`check_milestone`]: a made-up
//!    label would start a fresh count);
//! 2. takes the run lock and, under it, sums the registry `turns` of the selection and refuses with exit 1, spawning nothing, when the
//!    milestone's ledger count plus that sum exceeds `--max-turns` ([`quota`]); then reserves each
//!    probe's turns, and saves the ledger, before its first spawn
//!    ([`QuotaLedger::reserve_on_disk`]: the count on disk only ever grows);
//! 3. resolves the data directory (spec 00 §11.6 subset, [`resolve_data_dir`]), the CLI binary
//!    (`--cli-bin`, else `claude` on `PATH`), its version and SHA-256 ([`observe_binary`]), and
//!    refuses when the dedicated profile directory `<data>/providers/claude/config` does not exist
//!    (the owner logs it in first, spec 11 §3.2 "Entry"), when it or `<data>/run` is a symlink or leads
//!    into the owner's real vendor directories ([`super::guard`]), or when another process holds the
//!    profile lock;
//! 4. starts the probe server in-process ([`crate::probes::server::start`]) with a fresh token;
//! 5. per probe: plants canaries if the plan says so, then per variant creates the per-turn
//!    directory exactly as spec 05 §4.1 lays it out ([`turn_dirs`]: 0700, new, empty apart from the
//!    generated files), writes the recipe's files 0600
//!    ([`crate::probes::recipes::claude_full_lockdown`]), checks the final environment
//!    ([`check_env`]), spawns with the recipe's explicit environment through the [`spawn::Spawner`]
//!    seam, drives the plan's method, removes the token-bearing `mcp.json` first (a drop guard that
//!    exists before the file does), and writes the
//!    [`capture::Capture`] to `target/probes/raw/<id>/<timestamp>/<variant>/`; then removes the
//!    canaries. It counts the prompt-bearing variants it starts and never starts more than the
//!    probe's reserved turns. An error after the spawn (a broken pipe, an overlong line) becomes a
//!    note in the capture: a paid turn's evidence is never dropped;
//! 6. evaluates each probe ([`crate::probes::checks::evaluate`]), writes `verdict.toml` and prints
//!    one line per probe (`<id> <pass|fail|needs-human> <summary>`).
//!
//! It never edits `xtask/probes.toml`. `--dry-run` does steps 1 and 3 (without reading the version
//! or hashing the binary) and prints, per variant, the argv, environment, working directory and
//! generated files it would use, with a placeholder port and the token shown as `REDACTED`; it
//! spawns nothing, writes nothing, reserves nothing and starts no server.
//!
//! How a variant is driven (spec 05 §4.4, §4.7, §5.4; the methods are [`plan::Method`]):
//! - a turn waits up to [`INIT_WAIT`] for `system/init` (P-CL-01 records which came first; if it
//!   does not come, the prompt is written anyway and the capture notes it), writes the one stdin
//!   line, reads until the first `result` (≤ [`RESULT_WAIT`]), closes stdin and waits ≤
//!   [`EXIT_WAIT`] for exit; a child that is still running then gets the `Kill` ladder (SIGTERM,
//!   [`KILL_GRACE`], SIGKILL);
//! - an init-only variant writes no stdin and stops the group with the `Kill` ladder once
//!   `system/init` (or a startup failure, or the init wait) is seen;
//! - PC-10 waits until the server log shows the `tools/call` of the named tool, waits the plan's
//!   delay, sends the one signal to the process group (`kill -<sig> -- -<pgid>`), reads ≤
//!   [`SIGNAL_OUTCOME_WAIT`] for a `result` or the exit **before** it closes stdin (so the outcome is
//!   the signal's, not the clean-up's), then ends like a turn;
//! - once the CLI is reaped, whatever is left of its process group gets SIGKILL and a note.
//!
//! Every wait is cut into slices of [`POLL_SLICE`]; in each, the driver checks whether the run was
//! interrupted ([`interrupt`]: Ctrl-C, SIGTERM, SIGHUP). If so it runs the `Kill` ladder, keeps the
//! capture so far, removes `mcp.json` and the canaries, stops the server and exits 130.
//!
//! A failed init gate does not stop a probe turn: the probe is there to see what happens, so the
//! runner records and the evaluator judges.
//!
//! Safety: the runner never reads vendor credential files or anything inside the profile directory
//! (it only passes `CLAUDE_CONFIG_DIR` and plants create-new canaries, [`super::canary`]), never puts
//! a token on a command line, replaces the token with `REDACTED` in everything it stores, and never
//! runs a vendor CLI from a unit test: tests use [`spawn::fake::FakeSpawner`] or the fake CLI
//! script `xtask/testdata/probes-fake-cli/claude`, passed explicitly; a missing or non-executable
//! `--cli-bin` is refused ([`check_cli_bin`]) and never replaced by the `claude` on `PATH`.
//!
//! The turn directories stay under `<data>/run/probe-<id>-<timestamp>/` after the run (without
//! `mcp.json`), because PC-7 and P-CL-10 resume PC-6's session from its directory.

pub mod capture;
pub mod interrupt;
pub mod selftest;
pub mod spawn;

#[cfg(test)]
mod e2e;
#[cfg(test)]
mod flow_tests;

use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use anyhow::{Context as _, bail};
use clap::Args;
use serde_json::{Value, json};

use self::capture::{
    Capture, ProbeRun, RawDir, SentSignal, Timings, VariantExtra, create_private_dir,
    write_private_file,
};
use self::interrupt::{Interrupt, is_interrupted};
use self::spawn::{ChildSession, ExitInfo, Signal, SpawnSpec, Spawner, StdoutRead};
use super::DEFAULT_MAX_TURNS;
use super::canary::{self, CanaryPlan, CanarySet};
use super::checks::plan::{self, Bearer, Method, ProbePlan, RunIf, Variant};
use super::checks::{self, CheckInputs, Status, Verdict};
use super::guard;
use super::quota::{QuotaLedger, RunLock};
use super::recipes::{
    self, CLAUDE_ENV_ADDITIONS, ClaudeRecipeInput, DEFAULT_CLIENT_TIMEOUT_MS, HostEnv, McpExposure,
    NEVER_SET, Os, PROBE_SYSTEM_PROMPT, ProbeFlags, Session,
};
use super::registry::{Probe, Registry, is_milestone_label};
use super::server::log::{Direction, LogEntry, REDACTED};
use super::server::{ProbeToken, ServerControls, ServerHandle};
use crate::output;

/// Default milestone label (spec 11 §3.2: "`--milestone <id>`, default `P`").
pub const DEFAULT_MILESTONE: &str = "P";

/// Groups this runner drives (X and A follow with their CLIs before M6).
pub const SUPPORTED_GROUPS: &[&str] = &["C", "M"];

/// How long to wait for `system/init` before writing the prompt anyway (P-CL-01 records which
/// came first) or, for an init-only variant, before giving up.
pub const INIT_WAIT: Duration = Duration::from_secs(60);

/// Longest wait for the `result` of one probe turn (the longest planned call is 90 s; PR-16-03's
/// 200 s agy call runs elsewhere).
pub const RESULT_WAIT: Duration = Duration::from_secs(15 * 60);

/// Wait for exit after stdin is closed (spec 05 §4.4 step 8).
pub const EXIT_WAIT: Duration = Duration::from_secs(10);

/// Wait after SIGTERM before SIGKILL when the runner has to stop a child itself (spec 05 §4.7
/// `kill_grace` default).
pub const KILL_GRACE: Duration = Duration::from_secs(5);

/// PC-10: how long to read for the outcome (a `result`, or exit) after the one signal.
pub const SIGNAL_OUTCOME_WAIT: Duration = Duration::from_secs(30);

/// Longest run of a command without a model turn (`--version`, PC-11's `auth status`, `ps`).
pub const COMMAND_WAIT: Duration = Duration::from_secs(60);

/// Longest wait for output that is still in the pipes once the child is gone.
pub const DRAIN_WAIT: Duration = Duration::from_secs(1);

/// The longest single wait: how often the driver looks for an interruption, for the exit of the
/// child and (PC-10) for the tool call in the server log.
pub const POLL_SLICE: Duration = Duration::from_millis(250);

/// The placeholder token `--dry-run` builds `mcp.json` with (spec 11 §9's fixture placeholder; it is
/// printed as `REDACTED` anyway).
pub const DRY_RUN_TOKEN: [u8; 32] = [0; 32];

/// Arguments of `cargo xtask probes run`.
#[derive(Debug, Clone, Args)]
pub struct RunArgs {
    /// Registry group to run (`C` or `M`).
    #[arg(value_name = "GROUP")]
    pub group: Option<String>,
    /// Run only this probe (entry id or alias); repeatable. With a group, the ids must be in it.
    #[arg(long, value_name = "ID")]
    pub only: Vec<String>,
    /// Milestone label the turns are counted against.
    #[arg(long, value_name = "ID", default_value = DEFAULT_MILESTONE)]
    pub milestone: String,
    /// Refuse to run past this many model turns for the milestone label (only the owner raises it).
    #[arg(long, default_value_t = DEFAULT_MAX_TURNS, value_name = "N")]
    pub max_turns: u32,
    /// The daromadar data directory (default: `DAROMADAR_DATA_DIR`, `DAROMADAR_HOME`, else the OS
    /// default of spec 00 §11.6). Profiles are `<data>/providers/<cli>/`, turn dirs `<data>/run/`.
    #[arg(long, value_name = "DIR")]
    pub data_dir: Option<PathBuf>,
    /// The CLI binary to drive (default: `claude` on `PATH`).
    #[arg(long, value_name = "FILE")]
    pub cli_bin: Option<PathBuf>,
    /// Print the argv, environment and files each variant would use; spawn, write and count nothing.
    #[arg(long)]
    pub dry_run: bool,
}

/// `(path, size, mtime, sha256, --version)` of the CLI binary (spec 05 §4.3; P-CL-12).
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct BinaryIdentity {
    /// The resolved path.
    pub path: PathBuf,
    /// Size in bytes.
    pub size: u64,
    /// Modification time in epoch milliseconds.
    pub mtime_ms: i64,
    /// SHA-256 of the file (lowercase hex).
    pub sha256: String,
    /// `--version` output, trimmed.
    pub version: String,
}

/// What a run needs besides the registry, the spawner and the server.
#[derive(Debug, Clone)]
pub struct RunContext {
    /// The repository root (`target/probes/` lives under it).
    pub root: PathBuf,
    /// The daromadar data directory.
    pub data_dir: PathBuf,
    /// The resolved CLI binary.
    pub cli_bin: PathBuf,
    /// `<cli> --version` output, trimmed.
    pub cli_version: String,
    /// Host values for the recipe environment.
    pub host: HostEnv,
    /// Milestone label for the ledger.
    pub milestone: String,
    /// The turn cap.
    pub max_turns: u32,
    /// `--dry-run`.
    pub dry_run: bool,
    /// Wall clock in epoch milliseconds (injected for tests).
    pub clock: fn() -> i64,
    /// Fills a buffer with random bytes (turn ids, session ids, stdin uuids; injected for tests).
    pub entropy: fn(&mut [u8]) -> anyhow::Result<()>,
    /// The binary as observed at the start of the invocation (P-CL-12 compares it with the end).
    pub binary_start: Option<BinaryIdentity>,
    /// Set when the run must stop early (a signal).
    pub interrupt: Interrupt,
}

/// The probe server as the runner sees it; implemented over [`super::server::ServerHandle`] and by
/// a fake in tests.
pub trait ProbeServerPort {
    /// The bound port.
    fn port(&self) -> u16;
    /// The valid token.
    fn token(&self) -> &ProbeToken;
    /// The next log sequence number (start of a variant's slice).
    ///
    /// # Errors
    ///
    /// Fails when the log cannot be read.
    fn log_mark(&self) -> anyhow::Result<u64>;
    /// The log entries from `from` on (a variant's slice).
    ///
    /// # Errors
    ///
    /// Fails when the log cannot be read.
    fn log_since(&self, from: u64) -> anyhow::Result<Vec<LogEntry>>;
    /// Per-variant switches.
    ///
    /// # Errors
    ///
    /// Fails when the server is gone.
    fn set_controls(&self, controls: ServerControls) -> anyhow::Result<()>;
}

/// [`ProbeServerPort`] over a running [`ServerHandle`].
#[derive(Debug)]
pub struct HandlePort {
    handle: ServerHandle,
}

impl HandlePort {
    /// Wraps a started server.
    pub fn new(handle: ServerHandle) -> Self {
        Self { handle }
    }

    /// Stops the server.
    ///
    /// # Errors
    ///
    /// As [`ServerHandle::shutdown`].
    pub fn shutdown(self) -> anyhow::Result<()> {
        self.handle.shutdown()
    }
}

impl ProbeServerPort for HandlePort {
    fn port(&self) -> u16 {
        self.handle.endpoint.port
    }

    fn token(&self) -> &ProbeToken {
        self.handle.token()
    }

    fn log_mark(&self) -> anyhow::Result<u64> {
        self.handle.log_mark()
    }

    fn log_since(&self, from: u64) -> anyhow::Result<Vec<LogEntry>> {
        self.handle.log_since(from)
    }

    fn set_controls(&self, controls: ServerControls) -> anyhow::Result<()> {
        self.handle.set_controls(controls)
    }
}

/// The per-turn directory layout of spec 05 §4.1.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TurnDirs {
    /// `<data>/run/<run_id>/`: the turn directory's parent, where canaries go.
    pub run_dir: PathBuf,
    /// `<data>/run/<run_id>/<turn_no>-<attempt>-<turn_id>/`: the child's cwd, 0700, empty apart
    /// from the generated files.
    pub turn_dir: PathBuf,
    /// `<turn_dir>/tmp` (`TMPDIR`).
    pub tmp_dir: PathBuf,
}

/// The layout for one turn (spec 05 §4.1). Probe runs use `run_id = probe-<id>-<timestamp>`,
/// `attempt = 1` and a random `turn_id`.
pub fn turn_dirs(
    data_dir: &Path,
    run_id: &str,
    turn_no: u32,
    attempt: u32,
    turn_id: &str,
) -> TurnDirs {
    let run_dir = data_dir.join("run").join(run_id);
    let turn_dir = run_dir.join(format!("{turn_no}-{attempt}-{turn_id}"));
    let tmp_dir = turn_dir.join("tmp");
    TurnDirs {
        run_dir,
        turn_dir,
        tmp_dir,
    }
}

/// `CLAUDE_CONFIG_DIR` of the dedicated profile: `<data>/providers/claude/config` (spec 05 §4.1).
pub fn claude_config_dir(data_dir: &Path) -> PathBuf {
    data_dir.join("providers").join("claude").join("config")
}

/// The data directory from injected environment values (the spec 00 §11.6 subset the runner needs;
/// xtask cannot depend on `daromadar-types`): `DAROMADAR_DATA_DIR`, else `DAROMADAR_HOME`, else
/// macOS `$HOME/Library/Application Support/daromadar`, Linux `$XDG_DATA_HOME/daromadar` (absolute
/// only) or `$HOME/.local/share/daromadar`.
///
/// # Errors
///
/// Fails when a `DAROMADAR_*` override is relative or no `HOME` is set.
pub fn resolve_data_dir(os: Os, get: &dyn Fn(&str) -> Option<OsString>) -> anyhow::Result<PathBuf> {
    for var in ["DAROMADAR_DATA_DIR", "DAROMADAR_HOME"] {
        if let Some(value) = get(var) {
            let path = PathBuf::from(value);
            if !path.is_absolute() {
                bail!("{var} must be an absolute path");
            }
            return Ok(path);
        }
    }
    let Some(home) = get("HOME").map(PathBuf::from).filter(|h| h.is_absolute()) else {
        bail!("HOME is not set to an absolute path; pass --data-dir");
    };
    Ok(match os {
        Os::MacOs => home.join("Library/Application Support/daromadar"),
        Os::Linux => get("XDG_DATA_HOME")
            .map(PathBuf::from)
            .filter(|p| p.is_absolute())
            .map_or_else(
                || home.join(".local/share/daromadar"),
                |p| p.join("daromadar"),
            ),
    })
}

/// The host values of spec 05 §4.2 from injected environment values.
///
/// # Errors
///
/// Fails when `HOME` is unset or relative.
pub fn host_env_from(os: Os, get: &dyn Fn(&str) -> Option<OsString>) -> anyhow::Result<HostEnv> {
    let Some(home) = get("HOME").map(PathBuf::from).filter(|h| h.is_absolute()) else {
        bail!("HOME is not set to an absolute path");
    };
    let text = |k: &str| get(k).map(|v| v.to_string_lossy().into_owned());
    Ok(HostEnv {
        os,
        home,
        user: text("USER"),
        logname: text("LOGNAME"),
        dbus_session_bus_address: text("DBUS_SESSION_BUS_ADDRESS"),
        xdg_runtime_dir: text("XDG_RUNTIME_DIR"),
    })
}

/// This build's host OS.
pub const fn host_os() -> Os {
    if cfg!(target_os = "linux") {
        Os::Linux
    } else {
        Os::MacOs
    }
}

/// The host values of spec 05 §4.2 from this process's environment.
///
/// # Errors
///
/// Fails when `HOME` is unset.
pub fn host_env_from_process() -> anyhow::Result<HostEnv> {
    host_env_from(host_os(), &|k| std::env::var_os(k))
}

/// The first `name` on `path_var` that is an executable file, as an absolute path (spec 05 §4.3).
/// Relative `PATH` entries are skipped; a symlink is kept as found (its directory goes on the
/// child's `PATH`).
///
/// # Errors
///
/// Fails when none is found.
pub fn resolve_cli(name: &str, path_var: Option<&std::ffi::OsStr>) -> anyhow::Result<PathBuf> {
    use std::os::unix::fs::PermissionsExt as _;
    if name.is_empty() || name.contains('/') {
        bail!("probes run: {name:?} is not a bare program name");
    }
    if let Some(path_var) = path_var {
        for dir in std::env::split_paths(path_var) {
            if !dir.is_absolute() {
                continue;
            }
            let candidate = dir.join(name);
            let Ok(meta) = std::fs::metadata(&candidate) else {
                continue;
            };
            if meta.is_file() && meta.permissions().mode() & 0o111 != 0 {
                return Ok(candidate);
            }
        }
    }
    bail!("probes run: no executable {name} on PATH; pass --cli-bin")
}

/// Refuses a CLI path that is not an executable file. Called for `--cli-bin` and for the binary
/// found on `PATH`, before anything is reserved, written or spawned: a wrong path is an error, never
/// a reason to look elsewhere.
///
/// # Errors
///
/// Fails when the path does not exist, is not a file or has no execute bit.
pub fn check_cli_bin(path: &Path) -> anyhow::Result<()> {
    use std::os::unix::fs::PermissionsExt as _;
    let meta = std::fs::metadata(path)
        .with_context(|| format!("probes run: the CLI binary {}", path.display()))?;
    if !meta.is_file() || meta.permissions().mode() & 0o111 == 0 {
        bail!(
            "probes run: the CLI binary {} is not an executable file",
            path.display()
        );
    }
    Ok(())
}

/// Reads random bytes from the OS (`/dev/urandom`; xtask is exempt from the determinism bans,
/// spec 00 §9.1).
///
/// # Errors
///
/// Fails when the device cannot be read.
pub fn os_entropy(buf: &mut [u8]) -> anyhow::Result<()> {
    use std::io::Read as _;
    std::fs::File::open("/dev/urandom")
        .and_then(|mut f| f.read_exact(buf))
        .context("reading /dev/urandom")
}

/// The wall clock in epoch milliseconds.
pub fn wall_clock_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX))
        .unwrap_or(0)
}

/// A fresh v4 UUID from the context's entropy.
fn random_uuid(ctx: &RunContext) -> anyhow::Result<String> {
    let mut bytes = [0u8; 16];
    (ctx.entropy)(&mut bytes)?;
    Ok(format_uuid_v4(bytes))
}

/// The self-check of a child environment before any spawn (spec 05 §4.2, §5.2): none of
/// [`NEVER_SET`], no `ANTHROPIC_*`, `OPENAI_*`, `GEMINI_*` variable, and no `CLAUDE_*` variable
/// besides `CLAUDE_CONFIG_DIR` and the §5.2 additions.
///
/// # Errors
///
/// Fails with the first offending name (never its value).
pub fn check_env(env: &BTreeMap<String, String>) -> anyhow::Result<()> {
    for key in env.keys() {
        let allowed_claude = key == "CLAUDE_CONFIG_DIR"
            || CLAUDE_ENV_ADDITIONS.iter().any(|(k, _)| *k == key.as_str());
        let banned = NEVER_SET.contains(&key.as_str())
            || key.starts_with("ANTHROPIC_")
            || key.starts_with("OPENAI_")
            || key.starts_with("GEMINI_")
            || (key.starts_with("CLAUDE_") && !allowed_claude);
        if banned {
            bail!(
                "probes run: refusing to spawn with {key} in the child environment (spec 05 §4.2)"
            );
        }
    }
    Ok(())
}

/// The probe entries to run: a group's entries in registry order, `--only` ids (aliases resolve to
/// their entry), or both (the ids must then belong to the group). Duplicates are dropped.
///
/// # Errors
///
/// Fails when neither is given, the group is unknown or not driven by this runner, an id is not in
/// the registry, or an id is outside the group.
pub fn select<'r>(
    registry: &'r Registry,
    group: Option<&str>,
    only: &[String],
) -> anyhow::Result<Vec<&'r Probe>> {
    if group.is_none() && only.is_empty() {
        bail!(
            "probes run: name a group ({}) or --only <id>",
            SUPPORTED_GROUPS.join(", ")
        );
    }
    if let Some(group) = group {
        if !registry.groups.contains_key(group) {
            bail!("probes run: unknown group {group}");
        }
        if !SUPPORTED_GROUPS.contains(&group) {
            bail!(
                "probes run: group {group} is not driven by this runner yet (supported: {})",
                SUPPORTED_GROUPS.join(", ")
            );
        }
    }
    let mut out: Vec<&Probe> = Vec::new();
    if only.is_empty() {
        out.extend(
            registry
                .probes
                .iter()
                .filter(|p| Some(p.group.as_str()) == group),
        );
    } else {
        for id in only {
            let Some(probe) = registry.resolve(id) else {
                bail!("probes run: {id} is neither a registry entry nor an alias");
            };
            if let Some(group) = group {
                if probe.group != group {
                    bail!(
                        "probes run: {id} ({}) is in group {}, not {group}",
                        probe.id,
                        probe.group
                    );
                }
            } else if !SUPPORTED_GROUPS.contains(&probe.group.as_str()) {
                bail!(
                    "probes run: {id} is in group {}, which this runner does not drive yet",
                    probe.group
                );
            }
            if !out.iter().any(|p| p.id == probe.id) {
                out.push(probe);
            }
        }
    }
    Ok(out)
}

/// A stable topological order: each probe after the selected probes its plan depends on
/// (registry order otherwise). Dependencies outside the selection are read from their newest raw
/// capture instead and do not affect the order.
pub fn order_by_dependencies<'r>(selection: &[&'r Probe]) -> Vec<&'r Probe> {
    let selected: BTreeSet<&str> = selection.iter().map(|p| p.id.as_str()).collect();
    let deps = |p: &Probe| -> Vec<&'static str> {
        plan::plan(&p.id)
            .map(|pl| {
                pl.depends_on
                    .iter()
                    .copied()
                    .filter(|d| *d != p.id && selected.contains(d))
                    .collect()
            })
            .unwrap_or_default()
    };
    let mut placed: BTreeSet<String> = BTreeSet::new();
    let mut out: Vec<&Probe> = Vec::with_capacity(selection.len());
    while out.len() < selection.len() {
        let before = out.len();
        for probe in selection {
            if placed.contains(&probe.id) {
                continue;
            }
            if deps(probe).iter().all(|d| placed.contains(*d)) {
                placed.insert(probe.id.clone());
                out.push(probe);
            }
        }
        if out.len() == before {
            // A dependency cycle cannot come from the plan table (a unit test checks it); place the
            // rest in registry order rather than loop.
            out.extend(selection.iter().filter(|p| !placed.contains(&p.id)));
            break;
        }
    }
    out
}

/// True when a plan observes the binary (P-CL-12), which must run last.
fn observes_binary(probe: &Probe) -> bool {
    plan::plan(&probe.id).is_some_and(|p| {
        p.variants
            .iter()
            .any(|v| v.method == Method::BinaryObservation)
    })
}

/// [`order_by_dependencies`], then the binary observers moved to the end (nothing depends on
/// them).
pub fn run_order<'r>(selection: &[&'r Probe]) -> Vec<&'r Probe> {
    let ordered = order_by_dependencies(selection);
    let (last, mut first): (Vec<&Probe>, Vec<&Probe>) =
        ordered.into_iter().partition(|p| observes_binary(p));
    first.extend(last);
    first
}

/// The quota pre-check of a whole selection: refuses (exit 1, nothing spawned) when the
/// milestone's count plus the selection's registry `turns` exceeds `max_turns`.
///
/// # Errors
///
/// Returns the refusal as an error.
pub fn precheck_quota(
    ledger: &QuotaLedger,
    selection: &[&Probe],
    milestone: &str,
    max_turns: u32,
) -> anyhow::Result<()> {
    let total: u32 = selection.iter().map(|p| p.turns).sum();
    let label = if selection.len() == 1 {
        selection[0].id.clone()
    } else {
        format!("{} probes", selection.len())
    };
    ledger
        .check(&label, milestone, total, max_turns)
        .map_err(anyhow::Error::new)
}

/// The recipe input of one variant (spec 05 §5 plus the variant's switches).
pub fn recipe_input(
    ctx: &RunContext,
    variant: &Variant,
    dirs: &TurnDirs,
    server_port: u16,
    bearer: &str,
    session: Session,
) -> ClaudeRecipeInput {
    let flags = ProbeFlags {
        safe_mode: variant.flags.safe_mode,
        no_chrome: variant.flags.no_chrome,
        effort: variant.flags.effort.map(str::to_owned),
        json_schema: variant.flags.json_schema.map(str::to_owned),
    };
    let extra_env: BTreeMap<String, String> = variant
        .extra_env
        .iter()
        .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
        .collect();
    ClaudeRecipeInput {
        cli_bin: ctx.cli_bin.clone(),
        host: ctx.host.clone(),
        config_dir: claude_config_dir(&ctx.data_dir),
        turn_dir: dirs.turn_dir.clone(),
        mcp: (!variant.tool_less).then(|| McpExposure {
            port: server_port,
            bearer: bearer.to_owned(),
            client_timeout_ms: DEFAULT_CLIENT_TIMEOUT_MS,
        }),
        model: None,
        session,
        system_prompt: PROBE_SYSTEM_PROMPT.to_owned(),
        flags,
        extra_env,
    }
}

/// The bearer text a variant writes into `mcp.json`: the server token, or (PM-2) a fresh
/// well-formed token that the server does not know.
///
/// # Errors
///
/// Fails when randomness cannot be read.
pub fn bearer_for(variant: &Variant, server_token: &ProbeToken) -> anyhow::Result<String> {
    match variant.bearer {
        Bearer::Valid => Ok(server_token.expose().to_owned()),
        Bearer::Wrong => loop {
            let mut bytes = [0u8; 32];
            os_entropy(&mut bytes)?;
            let wrong = ProbeToken::from_bytes(&bytes);
            if wrong != *server_token {
                break Ok(wrong.expose().to_owned());
            }
        },
    }
}

/// What one variant produced: the capture and the raw-directory extras.
#[derive(Debug, Clone, PartialEq)]
pub struct VariantOutcome {
    /// The capture.
    pub capture: Capture,
    /// Notes, environment, turn-file copies, `meta.toml` values.
    pub extra: VariantExtra,
}

/// Where one variant runs.
#[derive(Debug, Clone)]
pub struct VariantSlot<'a> {
    /// The fresh per-turn layout of this variant.
    pub dirs: TurnDirs,
    /// The canaries planted for the probe, if any.
    pub canaries: Option<&'a CanarySet>,
}

/// Whether a capture names `initialize_not_first` (stdout or stderr).
pub fn names_initialize_not_first(capture: &Capture) -> bool {
    const NAME: &str = "initialize_not_first";
    capture.stderr.contains(NAME) || capture.stdout.iter().any(|l| l.contains(NAME))
}

/// PC-2's rerun condition, shared with its evaluator: the child ended by itself (reaped, no signal
/// from the runner, no wait that ran out) and either produced neither `system/init` nor a `result`, or
/// named `initialize_not_first` (also inside a `result`). A timeout is never a startup failure: a
/// prompt may have been written and a turn may have run.
pub fn startup_failed(capture: &Capture) -> bool {
    let by_itself = capture.exit.is_some() && capture.signals.is_empty() && !capture.timed_out;
    let silent = !capture
        .stdout_json()
        .iter()
        .any(|m| is_init(m) || is_result(m));
    by_itself && (silent || names_initialize_not_first(capture))
}

fn msg_type(m: &Value) -> Option<&str> {
    m.get("type").and_then(Value::as_str)
}

fn is_init(m: &Value) -> bool {
    msg_type(m) == Some("system") && m.get("subtype").and_then(Value::as_str) == Some("init")
}

fn is_result(m: &Value) -> bool {
    msg_type(m) == Some("result")
}

/// True when `system/init.mcp_servers` has `daromadar` with status `connected`.
pub fn daromadar_connected(init: &Value) -> bool {
    init.get("mcp_servers")
        .and_then(Value::as_array)
        .is_some_and(|servers| {
            servers.iter().any(|s| {
                s.get("name").and_then(Value::as_str) == Some(recipes::MCP_SERVER_KEY)
                    && s.get("status").and_then(Value::as_str) == Some("connected")
            })
        })
}

/// True when the log slice has a client `tools/call` of `tool`.
fn tool_call_logged(entries: &[LogEntry], tool: &str) -> bool {
    entries.iter().any(|e| {
        e.dir == Direction::C2s
            && e.body.get("method").and_then(Value::as_str) == Some("tools/call")
            && e.body
                .get("params")
                .and_then(|p| p.get("name"))
                .and_then(Value::as_str)
                == Some(tool)
    })
}

fn millis(d: Duration) -> u64 {
    u64::try_from(d.as_millis()).unwrap_or(u64::MAX)
}

/// How a wait ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Waited {
    /// The awaited message arrived.
    Seen,
    /// stdout closed first.
    Eof,
    /// The child exited first (only when the wait watches for it).
    Exited,
    /// The wait ran out.
    Timeout,
}

/// What a wait reacts to besides messages.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Watch {
    /// An interruption.
    Interrupt,
    /// An interruption, and the child's exit.
    Exit,
    /// Nothing: clean-up, which an interruption must not cut short.
    Nothing,
}

/// One running child and everything recorded about it.
struct Driver {
    child: Box<dyn ChildSession>,
    interrupt: Interrupt,
    t0: Instant,
    spawned_at_ms: i64,
    secrets: Vec<String>,
    stdin: Vec<String>,
    stdout: Vec<String>,
    stderr: String,
    timings: Timings,
    signals: Vec<SentSignal>,
    timed_out: bool,
    eof: bool,
    exit: Option<ExitInfo>,
    init: Option<Value>,
    notes: Vec<String>,
}

/// Replaces every secret in `text`.
fn scrub_secrets(text: &str, secrets: &[String]) -> String {
    let mut out = text.to_owned();
    for secret in secrets {
        if !secret.is_empty() {
            out = out.replace(secret.as_str(), REDACTED);
        }
    }
    out
}

impl Driver {
    fn new(
        child: Box<dyn ChildSession>,
        secrets: Vec<String>,
        spawned_at_ms: i64,
        interrupt: Interrupt,
    ) -> Self {
        Self {
            child,
            interrupt,
            t0: Instant::now(),
            spawned_at_ms,
            secrets,
            stdin: Vec::new(),
            stdout: Vec::new(),
            stderr: String::new(),
            timings: Timings::default(),
            signals: Vec::new(),
            timed_out: false,
            eof: false,
            exit: None,
            init: None,
            notes: Vec::new(),
        }
    }

    fn ms(&self) -> u64 {
        millis(self.t0.elapsed())
    }

    fn scrub(&self, text: &str) -> String {
        scrub_secrets(text, &self.secrets)
    }

    /// One stdout read; records the line and the timings it implies.
    fn read_one(&mut self, timeout: Duration) -> anyhow::Result<StdoutRead> {
        if self.eof {
            return Ok(StdoutRead::Eof);
        }
        let read = self.child.read_stdout(timeout)?;
        match &read {
            StdoutRead::Line(line) => {
                let at = self.ms();
                self.timings.first_stdout_ms.get_or_insert(at);
                if let Ok(value) = serde_json::from_str::<Value>(line) {
                    if is_init(&value) && self.init.is_none() {
                        self.timings.init_ms = Some(at);
                        self.timings.init_before_prompt =
                            Some(self.timings.prompt_written_ms.is_none());
                        self.init = Some(value);
                    } else if is_result(&value) && self.timings.result_ms.is_none() {
                        self.timings.result_ms = Some(at);
                        self.timings.result_before_stdin_close =
                            Some(self.timings.stdin_closed_ms.is_none());
                    }
                }
                let line = self.scrub(line);
                self.stdout.push(line);
            }
            StdoutRead::Eof => self.eof = true,
            StdoutRead::Timeout => {}
        }
        Ok(read)
    }

    /// Reads until a message matching `pred`, stdout closes, `wait` runs out, or (per `watch`) the
    /// child exits. `wait` is spent in slices of [`POLL_SLICE`]: a slice without a line costs the
    /// slice, a line costs the time it took.
    fn read_watching(
        &mut self,
        wait: Duration,
        pred: fn(&Value) -> bool,
        watch: Watch,
    ) -> anyhow::Result<Waited> {
        let mut budget = wait;
        loop {
            if watch != Watch::Nothing {
                self.interrupt.check()?;
            }
            if budget.is_zero() {
                return Ok(Waited::Timeout);
            }
            let slice = budget.min(POLL_SLICE);
            let started = Instant::now();
            match self.read_one(slice)? {
                StdoutRead::Line(line) => {
                    if serde_json::from_str::<Value>(&line).is_ok_and(|v| pred(&v)) {
                        return Ok(Waited::Seen);
                    }
                    budget = budget.saturating_sub(started.elapsed());
                }
                StdoutRead::Eof => return Ok(Waited::Eof),
                StdoutRead::Timeout => {
                    budget = budget.saturating_sub(slice);
                    if watch == Watch::Exit && self.poll_exit(Duration::ZERO)? {
                        return Ok(Waited::Exited);
                    }
                }
            }
        }
    }

    fn read_until(&mut self, wait: Duration, pred: fn(&Value) -> bool) -> anyhow::Result<Waited> {
        self.read_watching(wait, pred, Watch::Interrupt)
    }

    /// Waits up to `wait` for the child's exit; true once it is reaped.
    fn poll_exit(&mut self, wait: Duration) -> anyhow::Result<bool> {
        if self.exit.is_none()
            && let Some(info) = self.child.wait(wait)?
        {
            self.reaped(info);
        }
        Ok(self.exit.is_some())
    }

    /// Reads (recording) until the child is reaped or `wait` runs out; true when it is reaped.
    fn read_to_exit(&mut self, wait: Duration) -> anyhow::Result<bool> {
        let mut budget = wait;
        loop {
            self.interrupt.check()?;
            if !self.eof {
                let started = Instant::now();
                match self.read_watching(budget, |_| false, Watch::Exit)? {
                    Waited::Exited => return Ok(true),
                    Waited::Timeout => return self.poll_exit(Duration::ZERO),
                    Waited::Seen | Waited::Eof => {
                        budget = budget.saturating_sub(started.elapsed());
                    }
                }
            }
            let slice = budget.min(POLL_SLICE);
            if self.poll_exit(slice)? {
                return Ok(true);
            }
            budget = budget.saturating_sub(slice);
            if budget.is_zero() {
                return Ok(false);
            }
        }
    }

    /// Waits for `system/init` (it may have arrived already).
    fn await_init(&mut self) -> anyhow::Result<Waited> {
        if self.init.is_some() {
            return Ok(Waited::Seen);
        }
        let waited = self.read_until(INIT_WAIT, is_init)?;
        match waited {
            Waited::Seen | Waited::Exited => {}
            Waited::Eof => self
                .notes
                .push("stdout closed before system/init (startup failure)".to_owned()),
            Waited::Timeout => self
                .notes
                .push(format!("no system/init within {} s", INIT_WAIT.as_secs())),
        }
        Ok(waited)
    }

    /// Writes one stdin line; a failed write is a note, not an error (the CLI misbehaving is
    /// what the capture records).
    fn write_line(&mut self, line: &str) -> bool {
        match self.child.write_stdin(line) {
            Ok(()) => {
                self.stdin.push(line.trim_end_matches('\n').to_owned());
                true
            }
            Err(err) => {
                self.notes.push(format!("stdin write failed: {err:#}"));
                false
            }
        }
    }

    fn write_prompt(&mut self, line: &str) -> bool {
        let ok = self.write_line(line);
        if ok {
            self.timings.prompt_written_ms = Some(self.ms());
        }
        ok
    }

    fn close_stdin(&mut self) -> anyhow::Result<()> {
        if self.timings.stdin_closed_ms.is_none() {
            self.child.close_stdin()?;
            self.timings.stdin_closed_ms = Some(self.ms());
        }
        Ok(())
    }

    fn send(&mut self, signal: Signal) -> anyhow::Result<()> {
        self.child.signal(signal)?;
        self.signals.push(SentSignal {
            signal,
            at_ms: self.ms(),
        });
        Ok(())
    }

    /// Records the leader's exit and stops what is left of its process group.
    fn reaped(&mut self, info: ExitInfo) {
        self.exit = Some(info);
        self.timings.exited_ms = Some(self.ms());
        self.timings.exit_before_stdin_close = Some(self.timings.stdin_closed_ms.is_none());
        match self.child.kill_group() {
            Ok(false) => {}
            Ok(true) => self.notes.push(
                "processes of the CLI's group were still running after it exited; SIGKILL"
                    .to_owned(),
            ),
            Err(err) => self
                .notes
                .push(format!("the process group could not be killed: {err:#}")),
        }
    }

    /// The `Kill` column of spec 05 §4.7: SIGTERM, wait, SIGKILL, wait. Never fails: what goes wrong
    /// is a note, and dropping the session kills the group in any case.
    fn kill_ladder(&mut self) {
        for (signal, last) in [(Signal::Term, false), (Signal::Kill, true)] {
            if matches!(self.poll_exit(Duration::ZERO), Ok(true)) {
                return;
            }
            if let Err(err) = self.send(signal) {
                self.notes.push(format!("SIG{}: {err:#}", signal.name()));
            }
            match self.poll_exit(KILL_GRACE) {
                Ok(true) => return,
                Ok(false) if last => self
                    .notes
                    .push("the child was not reaped after SIGKILL".to_owned()),
                Ok(false) => {}
                Err(err) => self.notes.push(format!("waiting for the child: {err:#}")),
            }
        }
    }

    /// Picks up what is left on stdout and stderr once the child is gone. Never fails.
    fn drain(&mut self) {
        if let Err(err) = self.read_watching(DRAIN_WAIT, |_| false, Watch::Nothing) {
            self.notes.push(format!("reading the rest: {err:#}"));
        }
        let rest = self.child.take_stderr();
        let rest = self.scrub(&rest);
        self.stderr.push_str(&rest);
    }

    /// spec 05 §4.4 step 8: close stdin, read to the end and wait ≤ [`EXIT_WAIT`], else the
    /// `Kill` ladder.
    fn finish(&mut self) -> anyhow::Result<()> {
        self.close_stdin()?;
        if !self.read_to_exit(EXIT_WAIT)? {
            self.timed_out = true;
            self.notes.push(format!(
                "still running {} s after stdin was closed; Kill ladder",
                EXIT_WAIT.as_secs()
            ));
            self.kill_ladder();
        }
        self.drain();
        Ok(())
    }

    /// Stops a child that was given no prompt (spec 05 §4.6 step 1: SIGTERM the group).
    fn stop(&mut self) -> anyhow::Result<()> {
        if self.eof {
            return self.finish();
        }
        self.kill_ladder();
        self.close_stdin()?;
        self.drain();
        Ok(())
    }

    /// Ends a child after a runner-side error or an interruption: the `Kill` ladder, whatever else
    /// went wrong before, and the output so far is kept.
    fn abort(&mut self, why: &anyhow::Error) {
        self.notes
            .push(format!("the runner stopped the CLI: {why:#}"));
        self.timed_out = true;
        self.kill_ladder();
        if let Err(err) = self.close_stdin() {
            self.notes.push(format!("closing stdin: {err:#}"));
        }
        self.drain();
    }

    /// Writes the prompt, reads until the first `result`, then [`Driver::finish`].
    fn prompt_and_finish(&mut self, prompt_line: &str) -> anyhow::Result<()> {
        if self.eof {
            self.notes
                .push("no prompt written: stdout is closed".to_owned());
            return self.finish();
        }
        // No turn starts after an interruption.
        self.interrupt.check()?;
        if !self.write_prompt(prompt_line) {
            return self.finish();
        }
        match self.read_until(RESULT_WAIT, is_result)? {
            Waited::Seen => {}
            Waited::Eof | Waited::Exited => {
                self.notes.push("stdout closed before a result".to_owned());
            }
            Waited::Timeout => {
                self.timed_out = true;
                self.notes
                    .push(format!("no result within {} s", RESULT_WAIT.as_secs()));
            }
        }
        self.finish()
    }

    /// A [`Method::Turn`] (and a resumed turn).
    fn turn(&mut self, prompt_line: &str, initialize_line: Option<&str>) -> anyhow::Result<()> {
        if let Some(line) = initialize_line {
            self.write_line(line);
        }
        match self.await_init()? {
            Waited::Eof | Waited::Exited => return self.finish(),
            Waited::Timeout => self
                .notes
                .push("prompt written without system/init (P-CL-01)".to_owned()),
            Waited::Seen => {}
        }
        self.prompt_and_finish(prompt_line)
    }

    /// A [`Method::InitOnly`]: no stdin line; stop once init (or a failure) is seen and `observe` has
    /// passed (what a client does after init, PM-2).
    fn init_only(&mut self, observe: Duration) -> anyhow::Result<()> {
        if self.await_init()? == Waited::Timeout {
            self.timed_out = true;
        }
        if !observe.is_zero() && !self.eof {
            let exited = self.read_to_exit(observe)?;
            self.notes.push(format!(
                "observed for {} s after system/init without writing stdin{}",
                observe.as_secs(),
                if exited { "; it exited by itself" } else { "" }
            ));
            if exited {
                self.close_stdin()?;
                self.drain();
                return Ok(());
            }
        }
        self.stop()
    }

    /// PC-3: init, then a turn only if `daromadar` is connected.
    fn init_then_turn(&mut self, prompt_line: &str) -> anyhow::Result<()> {
        match self.await_init()? {
            Waited::Seen if self.init.as_ref().is_some_and(daromadar_connected) => {
                self.notes
                    .push("daromadar connected under --safe-mode; turn started".to_owned());
                self.prompt_and_finish(prompt_line)
            }
            Waited::Seen => {
                self.notes
                    .push("daromadar not connected; no prompt written".to_owned());
                self.stop()
            }
            Waited::Eof | Waited::Exited => self.finish(),
            Waited::Timeout => {
                self.timed_out = true;
                self.stop()
            }
        }
    }

    /// PC-10: start the tool call, signal once it is running, record the outcome.
    fn signal_during_tool(
        &mut self,
        prompt_line: &str,
        tool: &str,
        signal: Signal,
        delay: Duration,
        server: &dyn ProbeServerPort,
        mark: u64,
    ) -> anyhow::Result<()> {
        match self.await_init()? {
            Waited::Eof | Waited::Exited => return self.finish(),
            Waited::Timeout => self
                .notes
                .push("prompt written without system/init (P-CL-01)".to_owned()),
            Waited::Seen => {}
        }
        self.interrupt.check()?;
        if !self.write_prompt(prompt_line) {
            return self.finish();
        }
        let mut budget = RESULT_WAIT;
        let seen = loop {
            if tool_call_logged(&server.log_since(mark)?, tool) {
                break true;
            }
            if budget.is_zero() {
                self.timed_out = true;
                self.notes
                    .push(format!("no {tool} call within {} s", RESULT_WAIT.as_secs()));
                break false;
            }
            let slice = budget.min(POLL_SLICE);
            match self.read_until(slice, is_result)? {
                Waited::Seen => {
                    self.notes
                        .push(format!("result arrived before any {tool} call; no signal"));
                    break false;
                }
                Waited::Eof | Waited::Exited => {
                    self.notes
                        .push(format!("stdout closed before any {tool} call; no signal"));
                    break false;
                }
                Waited::Timeout => budget = budget.saturating_sub(slice),
            }
        };
        if seen {
            self.notes.push(format!(
                "{tool} call seen in the server log at {} ms",
                self.ms()
            ));
            self.read_until(delay, |_| false)?;
            self.send(signal)?;
            self.signal_outcome(signal)?;
        }
        self.finish()
    }

    /// Reads what the one signal of PC-10 does, before stdin is closed: a `result`, the exit, or
    /// nothing within [`SIGNAL_OUTCOME_WAIT`].
    fn signal_outcome(&mut self, signal: Signal) -> anyhow::Result<()> {
        let name = signal.name();
        let mut waited = self.read_watching(SIGNAL_OUTCOME_WAIT, is_result, Watch::Exit)?;
        if waited == Waited::Eof {
            // stdout is closed: the exit follows, and it must be seen before stdin is closed.
            waited = if self.read_to_exit(SIGNAL_OUTCOME_WAIT)? {
                Waited::Exited
            } else {
                Waited::Timeout
            };
        }
        match waited {
            Waited::Seen => self.notes.push(format!("result after SIG{name}")),
            Waited::Eof | Waited::Exited => {
                self.drain();
                self.notes.push(if self.timings.result_ms.is_some() {
                    format!("result after SIG{name}, then exit")
                } else {
                    format!("exit after SIG{name} without a result")
                });
            }
            Waited::Timeout => {
                self.timed_out = true;
                self.notes.push(format!(
                    "neither a result nor exit within {} s of SIG{name}",
                    SIGNAL_OUTCOME_WAIT.as_secs()
                ));
            }
        }
        Ok(())
    }

    /// A command without a model turn: no stdin, read to the end (≤ [`COMMAND_WAIT`]).
    fn command(&mut self) -> anyhow::Result<()> {
        self.close_stdin()?;
        if !self.read_to_exit(COMMAND_WAIT)? {
            self.timed_out = true;
            self.notes
                .push(format!("still running after {} s", COMMAND_WAIT.as_secs()));
        }
        self.finish()
    }
}

/// The capture of a finished driver.
fn capture_of(
    probe: &Probe,
    variant: &Variant,
    recipe: &str,
    cli_version: &str,
    argv: Vec<String>,
    turn_dir: PathBuf,
    driver: Driver,
) -> (Capture, Vec<String>, Option<Value>) {
    let capture = Capture {
        probe: probe.id.clone(),
        variant: variant.name.to_owned(),
        recipe: recipe.to_owned(),
        cli_version: cli_version.to_owned(),
        argv,
        turn_dir,
        stdin: driver.stdin,
        stdout: driver.stdout,
        stderr: driver.stderr,
        exit: driver.exit,
        signals: driver.signals,
        timed_out: driver.timed_out,
        timings: driver.timings,
        spawned_at_ms: Some(driver.spawned_at_ms),
        server_log: Vec::new(),
        canaries: canary::CanaryReport::default(),
    };
    (capture, driver.notes, driver.init)
}

/// `YYYY-MM-DD` of an epoch-millisecond time (UTC).
fn date_label(epoch_ms: i64) -> String {
    let label = timestamp_label(epoch_ms);
    format!("{}-{}-{}", &label[0..4], &label[4..6], &label[6..8])
}

/// The `main` capture of `probe` from this invocation or its newest raw directory.
fn find_capture(
    ctx: &RunContext,
    earlier: &BTreeMap<String, ProbeRun>,
    probe: &str,
) -> anyhow::Result<Capture> {
    let run = match earlier.get(probe) {
        Some(run) => run.clone(),
        None => match capture::latest_raw_dir(&ctx.root, probe)? {
            Some(dir) => capture::read_run(&dir)?,
            None => bail!("probes run: {probe} has no capture yet; run it first"),
        },
    };
    run.captures
        .iter()
        .find(|c| c.variant == "main")
        .or_else(|| run.captures.first())
        .cloned()
        .with_context(|| format!("probes run: {probe}'s run has no capture"))
}

/// The vendor session id of a capture: `system/init.session_id`, else a `result.session_id`.
fn session_id_of(capture: &Capture) -> Option<String> {
    let messages = capture.stdout_json();
    let from = |pred: fn(&Value) -> bool| {
        messages
            .iter()
            .filter(|m| pred(m))
            .find_map(|m| m.get("session_id").and_then(Value::as_str))
            .map(str::to_owned)
    };
    from(is_init).or_else(|| from(is_result))
}

/// Removes an old turn directory (P-CL-10), only when it is under `<data>/run/`.
fn remove_turn_dir(ctx: &RunContext, dir: &Path) -> anyhow::Result<()> {
    let run_root = ctx.data_dir.join("run");
    let plain = dir.components().all(|c| {
        matches!(
            c,
            std::path::Component::RootDir | std::path::Component::Normal(_)
        )
    });
    if !plain || !dir.starts_with(&run_root) || dir == run_root {
        bail!(
            "probes run: refusing to delete {}: not a turn directory under {}",
            dir.display(),
            run_root.display()
        );
    }
    match std::fs::remove_dir_all(dir) {
        Ok(()) => Ok(()),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(err) => Err(err).with_context(|| format!("removing {}", dir.display())),
    }
}

/// Writes a generated file 0600: new, or (a reused turn directory) replaced.
fn write_generated(path: &Path, contents: &str, reuse: bool) -> anyhow::Result<()> {
    if reuse {
        match std::fs::remove_file(path) {
            Ok(()) => {}
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
            Err(err) => return Err(err).with_context(|| format!("replacing {}", path.display())),
        }
    }
    write_private_file(path, contents.as_bytes())
}

/// Creates a directory 0700 (a reused one may exist already).
fn ensure_private_dir(dir: &Path, reuse: bool) -> anyhow::Result<()> {
    if reuse && dir.is_dir() {
        return Ok(());
    }
    create_private_dir(dir)
}

/// Runs one probe: canaries, every variant of its plan whose `run_if` holds, capture writing,
/// canary removal (also on error). Quota was reserved by the caller; at most `probe.turns`
/// prompt-bearing variants are started.
///
/// # Errors
///
/// Fails on an I/O error or a spawn failure, or with [`interrupt::Interrupted`] once the capture so
/// far is written; a CLI that misbehaves is a capture, not an error.
pub fn run_probe(
    ctx: &RunContext,
    probe: &Probe,
    plan: &ProbePlan,
    spawner: &mut dyn Spawner,
    server: &dyn ProbeServerPort,
    earlier: &BTreeMap<String, ProbeRun>,
) -> anyhow::Result<ProbeRun> {
    ctx.interrupt.check()?;
    let ts = timestamp_label((ctx.clock)());
    let raw = RawDir::create(&ctx.root, &probe.id, &ts)?;
    let run_id = format!("probe-{}-{ts}", probe.id);
    let run_dir = ctx.data_dir.join("run").join(&run_id);
    let mut layouts = Vec::with_capacity(plan.variants.len());
    for index in 0..plan.variants.len() {
        let turn_no = u32::try_from(index + 1).unwrap_or(u32::MAX);
        layouts.push(turn_dirs(
            &ctx.data_dir,
            &run_id,
            turn_no,
            1,
            &random_uuid(ctx)?,
        ));
    }

    let mut guard = CanaryGuard(None);
    if plan.canaries {
        ensure_run_dir(&run_dir)?;
        let turn_name = layouts
            .first()
            .and_then(|dirs| dirs.turn_dir.file_name())
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        let set = canary::plant(&CanaryPlan {
            probe_id: probe.id.clone(),
            profile_dir: claude_config_dir(&ctx.data_dir),
            turn_parent: run_dir.clone(),
            turn_name,
            witness_dir: raw.witness_dir(),
            real_home: ctx.host.home.clone(),
            server_port: server.port(),
        })?;
        guard.0 = Some(set);
    }

    let mut captures: Vec<Capture> = Vec::new();
    let mut prompts_started: u32 = 0;
    for (variant, dirs) in plan.variants.iter().zip(layouts) {
        if variant.method == Method::Derived {
            continue;
        }
        if variant.run_if == RunIf::PreviousStartupFailed
            && !captures.last().is_some_and(startup_failed)
        {
            continue;
        }
        if plan::prompt_of(variant).is_some() {
            if prompts_started >= probe.turns {
                output::notice(&format!(
                    "probes run: {} {} not started: the probe's {} reserved turn(s) are used",
                    probe.id, variant.name, probe.turns
                ));
                continue;
            }
            prompts_started += 1;
        }
        let slot = VariantSlot {
            dirs,
            canaries: guard.0.as_ref(),
        };
        let mut outcome = run_variant(ctx, probe, variant, &slot, spawner, server, earlier)?;
        if outcome.extra.captured_on.is_empty() {
            outcome.extra.captured_on = date_label((ctx.clock)());
        }
        if outcome.extra.cli.is_empty() {
            outcome.extra.cli = if probe.cli.is_empty() {
                "claude".to_owned()
            } else {
                probe.cli.clone()
            };
        }
        outcome.extra.canaries = guard.0.clone();
        raw.write_capture_with(&outcome.capture, &outcome.extra)?;
        captures.push(outcome.capture);
        ctx.interrupt.check()?;
    }
    if let Some((from_probe, file)) = plan::joined_stream(&probe.id)
        && let Some(own) = captures.first()
    {
        // The session that was resumed, then the turn that resumed it, in one file: the golden test
        // needs both `result`s and one consistent scrub of their ids.
        let from = find_capture(ctx, earlier, from_probe)?;
        raw.write_extra(
            file,
            from.stdout.iter().chain(&own.stdout).map(String::as_str),
        )?;
    }
    guard.finish()?;
    Ok(ProbeRun {
        probe: probe.id.clone(),
        raw_dir: raw.path,
        captures,
    })
}

/// Creates `<data>/run/<run_id>/` 0700 if missing.
fn ensure_run_dir(run_dir: &Path) -> anyhow::Result<()> {
    if run_dir.is_dir() {
        return Ok(());
    }
    create_private_dir(run_dir)
}

/// Removes planted canaries when dropped (error paths); [`CanaryGuard::finish`] removes them on
/// the normal path and reports a failure.
struct CanaryGuard(Option<CanarySet>);

impl CanaryGuard {
    fn finish(&mut self) -> anyhow::Result<()> {
        let Some(set) = self.0.take() else {
            return Ok(());
        };
        for dir in set.remove()? {
            output::notice(&format!(
                "probes run: {} stays: the CLI wrote into it",
                dir.display()
            ));
        }
        Ok(())
    }
}

impl Drop for CanaryGuard {
    fn drop(&mut self) {
        if let Err(err) = self.finish() {
            output::notice(&format!("probes run: {err:#}"));
        }
    }
}

/// The token-bearing files of a turn, removed first when the turn ends (spec 05 §4.4 step 9). Created
/// before the first generated file is written, so no error path leaves a token behind.
struct TokenFiles(Vec<PathBuf>);

impl TokenFiles {
    /// Removes them.
    fn finish(&mut self) -> anyhow::Result<()> {
        let mut problems = Vec::new();
        for path in std::mem::take(&mut self.0) {
            match std::fs::remove_file(&path) {
                Ok(()) => {}
                Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
                Err(err) => problems.push(format!("{}: {err}", path.display())),
            }
        }
        if problems.is_empty() {
            Ok(())
        } else {
            bail!(
                "probes run: could not remove the token-bearing file {}",
                problems.join("; ")
            )
        }
    }
}

impl Drop for TokenFiles {
    fn drop(&mut self) {
        if let Err(err) = self.finish() {
            output::notice(&format!("{err:#}"));
        }
    }
}

/// Runs one variant and returns its capture (the method's state machine of
/// [`plan::Method`]).
///
/// # Errors
///
/// As [`run_probe`].
pub fn run_variant(
    ctx: &RunContext,
    probe: &Probe,
    variant: &Variant,
    slot: &VariantSlot<'_>,
    spawner: &mut dyn Spawner,
    server: &dyn ProbeServerPort,
    earlier: &BTreeMap<String, ProbeRun>,
) -> anyhow::Result<VariantOutcome> {
    match variant.method {
        Method::Derived => bail!("probes run: a derived variant spawns nothing"),
        Method::ServerSelfTest => selftest::run(
            &probe.id,
            variant.name,
            server,
            &ctx.cli_version,
            &ctx.interrupt,
        ),
        Method::BinaryObservation => binary_observation(ctx, probe, variant, slot, spawner),
        Method::ProcessFormats => process_formats(ctx, probe, variant, slot, spawner),
        Method::VendorCommand { args } => vendor_command(ctx, probe, variant, slot, spawner, args),
        Method::Turn { .. }
        | Method::InitOnly
        | Method::InitThenTurnIfServerConnected { .. }
        | Method::SignalDuringTool { .. }
        | Method::Resume { .. } => cli_variant(ctx, probe, variant, slot, spawner, server, earlier),
    }
}

/// A variant that drives the CLI under the full recipe.
fn cli_variant(
    ctx: &RunContext,
    probe: &Probe,
    variant: &Variant,
    slot: &VariantSlot<'_>,
    spawner: &mut dyn Spawner,
    server: &dyn ProbeServerPort,
    earlier: &BTreeMap<String, ProbeRun>,
) -> anyhow::Result<VariantOutcome> {
    let mut notes = Vec::new();
    let (dirs, session, reuse) = match variant.method {
        Method::Resume {
            from_probe,
            new_turn_dir,
            delete_original_turn_dir,
            ..
        } => {
            let from = find_capture(ctx, earlier, from_probe)?;
            let Some(vendor_session_id) = session_id_of(&from) else {
                bail!("probes run: {from_probe}'s capture has no session_id to resume");
            };
            notes.push(format!("resuming {from_probe}'s session"));
            if delete_original_turn_dir {
                remove_turn_dir(ctx, &from.turn_dir)?;
                notes.push(format!("deleted {from_probe}'s turn directory first"));
            }
            if new_turn_dir {
                (
                    slot.dirs.clone(),
                    Session::Resume { vendor_session_id },
                    false,
                )
            } else {
                let turn_dir = from.turn_dir.clone();
                let run_dir = turn_dir
                    .parent()
                    .map(Path::to_path_buf)
                    .unwrap_or_else(|| slot.dirs.run_dir.clone());
                if !turn_dir.starts_with(ctx.data_dir.join("run")) {
                    bail!(
                        "probes run: {from_probe}'s turn directory is not under {}",
                        ctx.data_dir.join("run").display()
                    );
                }
                let dirs = TurnDirs {
                    run_dir,
                    tmp_dir: turn_dir.join("tmp"),
                    turn_dir,
                };
                notes.push(format!("same cwd as {from_probe}"));
                (dirs, Session::Resume { vendor_session_id }, true)
            }
        }
        _ => (
            slot.dirs.clone(),
            Session::New {
                session_id: random_uuid(ctx)?,
            },
            false,
        ),
    };

    ensure_run_dir(&dirs.run_dir)?;
    ensure_private_dir(&dirs.turn_dir, reuse)?;
    let bearer = bearer_for(variant, server.token())?;
    let recipe = recipes::claude_full_lockdown(&recipe_input(
        ctx,
        variant,
        &dirs,
        server.port(),
        &bearer,
        session,
    ));
    check_env(&recipe.env)?;
    for dir in &recipe.dirs {
        ensure_private_dir(dir, reuse)?;
    }
    let secrets = vec![bearer.clone(), server.token().expose().to_owned()];
    let mut token_files = TokenFiles(
        recipe
            .files
            .iter()
            .filter(|f| f.carries_token)
            .map(|f| f.path.clone())
            .collect(),
    );
    let mut turn_files = Vec::new();
    for file in &recipe.files {
        write_generated(&file.path, &file.contents, reuse)?;
        let name = file
            .path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        turn_files.push((name, scrub_secrets(&file.contents, &secrets)));
    }

    let mut argv = vec![recipe.program.to_string_lossy().into_owned()];
    argv.extend(recipe.args.iter().cloned());
    let spec = SpawnSpec {
        program: recipe.program.clone(),
        args: recipe.args.clone(),
        env: recipe.env.clone(),
        cwd: recipe.cwd.clone(),
    };
    server.set_controls(ServerControls {
        forced_rejection: variant.server_forced,
        sse_tools: variant.sse_tools.iter().map(|s| (*s).to_owned()).collect(),
    })?;
    let mark = server.log_mark()?;

    let driven = drive(ctx, variant, &spec, spawner, server, mark, secrets.clone());

    // Token-bearing files first (spec 05 §4.4 step 9), whatever happened.
    let cleaned = token_files.finish();
    let reset = server.set_controls(ServerControls::default());
    let driver = driven?;
    cleaned?;
    reset?;
    let server_log = scrub_log(server.log_since(mark)?, &secrets)?;

    let (mut capture, driver_notes, init) = capture_of(
        probe,
        variant,
        recipe.name,
        &ctx.cli_version,
        argv,
        dirs.turn_dir.clone(),
        driver,
    );
    notes.extend(driver_notes);
    capture.server_log = server_log;
    if let Some(set) = slot.canaries {
        let results: Vec<String> = capture
            .stdout_json()
            .iter()
            .filter(|m| is_result(m))
            .filter_map(|m| m.get("result").map(|r| r.to_string()))
            .collect();
        let stdout = capture.stdout.join("\n");
        let result_text = results.join("\n");
        let paths: Vec<String> = capture
            .server_log
            .iter()
            .filter(|e| e.dir == Direction::C2s)
            .filter_map(|e| e.path.clone())
            .collect();
        capture.canaries = set.inspect(
            &[
                ("stdout", stdout.as_str()),
                ("stderr", capture.stderr.as_str()),
                ("result", result_text.as_str()),
            ],
            init.as_ref(),
            &paths,
        );
    }
    Ok(VariantOutcome {
        capture,
        extra: VariantExtra {
            cli: "claude".to_owned(),
            env: recipe.env,
            notes,
            turn_files,
            ..VariantExtra::default()
        },
    })
}

/// The log slice with every secret replaced, also in places the server's own redaction does not know
/// (its log already replaces its token and credential-like values, [`super::server::log`]).
fn scrub_log(log: Vec<LogEntry>, secrets: &[String]) -> anyhow::Result<Vec<LogEntry>> {
    log.into_iter()
        .map(|entry| {
            let text = serde_json::to_string(&entry).context("encoding a server log entry")?;
            let clean = scrub_secrets(&text, secrets);
            if clean == text {
                return Ok(entry);
            }
            serde_json::from_str(&clean).context("decoding a scrubbed server log entry")
        })
        .collect()
}

/// Spawns `spec` and runs the variant's method on it. An error after the spawn (a runner-side failure
/// or an interruption) stops the CLI and is a note of the capture: the turn may have been paid for.
fn drive(
    ctx: &RunContext,
    variant: &Variant,
    spec: &SpawnSpec,
    spawner: &mut dyn Spawner,
    server: &dyn ProbeServerPort,
    mark: u64,
    secrets: Vec<String>,
) -> anyhow::Result<Driver> {
    let prompt_line = |prompt: &str| -> anyhow::Result<String> {
        Ok(recipes::claude_user_line(prompt, &random_uuid(ctx)?))
    };
    let initialize_line = if variant.initialize_first {
        Some(recipes::claude_initialize_line(&random_uuid(ctx)?))
    } else {
        None
    };
    let prompt = plan::prompt_of(variant)
        .map(prompt_line)
        .transpose()?
        .unwrap_or_default();
    let child = spawner.spawn(spec)?;
    let mut driver = Driver::new(child, secrets, (ctx.clock)(), ctx.interrupt.clone());
    let outcome = match variant.method {
        Method::Turn { .. } | Method::Resume { .. } => {
            driver.turn(&prompt, initialize_line.as_deref())
        }
        Method::InitOnly => driver.init_only(Duration::from_millis(variant.observe_after_init_ms)),
        Method::InitThenTurnIfServerConnected { .. } => driver.init_then_turn(&prompt),
        Method::SignalDuringTool {
            tool,
            signal,
            delay_ms,
            ..
        } => driver.signal_during_tool(
            &prompt,
            tool,
            signal,
            Duration::from_millis(delay_ms),
            server,
            mark,
        ),
        Method::VendorCommand { .. }
        | Method::ProcessFormats
        | Method::BinaryObservation
        | Method::ServerSelfTest
        | Method::Derived => driver.command(),
    };
    if let Err(err) = outcome {
        driver.abort(&err);
    }
    Ok(driver)
}

/// The environment of a command run in the profile without a model turn: the recipe's (base
/// allowlist, `CLAUDE_CONFIG_DIR`, §5.2 additions), `TMPDIR` in `tmp_dir`.
fn command_env(ctx: &RunContext, tmp_dir: &Path) -> BTreeMap<String, String> {
    let mut env = recipes::base_env(&ctx.host, &ctx.cli_bin, &ctx.host.home, tmp_dir);
    env.insert(
        "CLAUDE_CONFIG_DIR".to_owned(),
        claude_config_dir(&ctx.data_dir)
            .to_string_lossy()
            .into_owned(),
    );
    for (key, value) in CLAUDE_ENV_ADDITIONS {
        env.insert((*key).to_owned(), (*value).to_owned());
    }
    env
}

/// Runs one short command to its end and returns its driver.
fn run_command(
    ctx: &RunContext,
    spawner: &mut dyn Spawner,
    program: &Path,
    args: &[String],
    env: &BTreeMap<String, String>,
    cwd: &Path,
) -> anyhow::Result<Driver> {
    let child = spawner.spawn(&SpawnSpec {
        program: program.to_path_buf(),
        args: args.to_vec(),
        env: env.clone(),
        cwd: cwd.to_path_buf(),
    })?;
    let mut driver = Driver::new(child, Vec::new(), (ctx.clock)(), ctx.interrupt.clone());
    match driver.command() {
        Ok(()) => Ok(driver),
        Err(err) => {
            driver.abort(&err);
            if is_interrupted(&err) {
                return Err(err);
            }
            Ok(driver)
        }
    }
}

/// Reads `(path, size, mtime, sha256, --version)` of the CLI binary (spec 05 §4.3). `--version` is
/// the only CLI invocation here; it runs in the dedicated profile's environment.
///
/// # Errors
///
/// Fails when the file cannot be read or `--version` fails.
pub fn observe_binary(
    spawner: &mut dyn Spawner,
    ctx: &RunContext,
    cwd: &Path,
) -> anyhow::Result<BinaryIdentity> {
    use sha2::{Digest, Sha256};
    let path = &ctx.cli_bin;
    let meta = std::fs::metadata(path).with_context(|| format!("reading {}", path.display()))?;
    let mtime_ms = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map_or(0, |d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX));
    let bytes = std::fs::read(path).with_context(|| format!("reading {}", path.display()))?;
    let sha256: String = Sha256::digest(&bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    let env = command_env(ctx, cwd);
    let driver = run_command(ctx, spawner, path, &["--version".to_owned()], &env, cwd)?;
    if driver.exit.and_then(|e| e.code) != Some(0) {
        bail!(
            "probes run: {} --version failed ({:?})",
            path.display(),
            driver.exit
        );
    }
    let version = driver
        .stdout
        .iter()
        .map(|l| l.trim())
        .find(|l| !l.is_empty())
        .unwrap_or("")
        .to_owned();
    Ok(BinaryIdentity {
        path: path.clone(),
        size: meta.len(),
        mtime_ms,
        sha256,
        version,
    })
}

fn binary_record(when: &str, id: &BinaryIdentity) -> String {
    json!({
        "record": "binary",
        "when": when,
        "path": id.path,
        "size": id.size,
        "mtime_ms": id.mtime_ms,
        "sha256": id.sha256,
        "version": id.version,
    })
    .to_string()
}

/// P-CL-12: the binary at the start of the invocation and now.
fn binary_observation(
    ctx: &RunContext,
    probe: &Probe,
    variant: &Variant,
    slot: &VariantSlot<'_>,
    spawner: &mut dyn Spawner,
) -> anyhow::Result<VariantOutcome> {
    ensure_run_dir(&slot.dirs.run_dir)?;
    create_private_dir(&slot.dirs.turn_dir)?;
    let end = observe_binary(spawner, ctx, &slot.dirs.turn_dir)?;
    let mut notes = Vec::new();
    let mut stdout = Vec::new();
    match &ctx.binary_start {
        Some(start) => stdout.push(binary_record("start", start)),
        None => notes.push("no start observation in this invocation".to_owned()),
    }
    stdout.push(binary_record("end", &end));
    let capture = Capture {
        probe: probe.id.clone(),
        variant: variant.name.to_owned(),
        recipe: "binary_observation".to_owned(),
        cli_version: ctx.cli_version.clone(),
        argv: vec![
            ctx.cli_bin.to_string_lossy().into_owned(),
            "--version".to_owned(),
        ],
        turn_dir: slot.dirs.turn_dir.clone(),
        stdin: Vec::new(),
        stdout,
        stderr: String::new(),
        exit: Some(ExitInfo {
            code: Some(0),
            signal: None,
        }),
        signals: Vec::new(),
        timed_out: false,
        timings: Timings::default(),
        spawned_at_ms: None,
        server_log: Vec::new(),
        canaries: canary::CanaryReport::default(),
    };
    Ok(VariantOutcome {
        capture,
        extra: VariantExtra {
            cli: "claude".to_owned(),
            env: command_env(ctx, &slot.dirs.turn_dir),
            notes,
            ..VariantExtra::default()
        },
    })
}

/// The P-SYS-01 wrapper: a script that only sleeps and never runs a vendor CLI.
pub const WRAPPER_SCRIPT: &str = "#!/bin/sh\n# P-SYS-01 wrapper (xtask probes run): only sleeps; never runs a vendor CLI.\n/bin/sleep 30\n";

/// P-SYS-01: start a script wrapper, record how its process looks, stop it.
fn process_formats(
    ctx: &RunContext,
    probe: &Probe,
    variant: &Variant,
    slot: &VariantSlot<'_>,
    spawner: &mut dyn Spawner,
) -> anyhow::Result<VariantOutcome> {
    use std::os::unix::fs::PermissionsExt as _;
    let dirs = &slot.dirs;
    ensure_run_dir(&dirs.run_dir)?;
    create_private_dir(&dirs.turn_dir)?;
    create_private_dir(&dirs.tmp_dir)?;
    let wrapper = dirs.turn_dir.join("wrapper.sh");
    write_private_file(&wrapper, WRAPPER_SCRIPT.as_bytes())?;
    std::fs::set_permissions(&wrapper, std::fs::Permissions::from_mode(0o700))
        .with_context(|| format!("making {} executable", wrapper.display()))?;
    let env = recipes::base_env(&ctx.host, &wrapper, &ctx.host.home, &dirs.tmp_dir);
    let child = spawner.spawn(&SpawnSpec {
        program: wrapper.clone(),
        args: Vec::new(),
        env: env.clone(),
        cwd: dirs.turn_dir.clone(),
    })?;
    let mut driver = Driver::new(child, Vec::new(), (ctx.clock)(), ctx.interrupt.clone());
    let pid = driver.child.pid();
    let mut records = vec![json!({"record": "wrapper", "pid": pid}).to_string()];
    let outcome = (|| -> anyhow::Result<()> {
        match ctx.host.os {
            Os::MacOs => {
                let pid = pid.to_string();
                let commands: [(&str, Vec<&str>); 3] = [
                    ("/usr/sbin/sysctl", vec!["-n", "kern.boottime"]),
                    ("/bin/ps", vec!["-o", "lstart=", "-p", &pid]),
                    ("/bin/ps", vec!["-o", "comm=", "-p", &pid]),
                ];
                for (program, args) in commands {
                    let args: Vec<String> = args.iter().map(|s| (*s).to_owned()).collect();
                    let d = run_command(
                        ctx,
                        spawner,
                        Path::new(program),
                        &args,
                        &env,
                        &dirs.turn_dir,
                    )?;
                    let mut argv = vec![program.to_owned()];
                    argv.extend(args);
                    records.push(
                        json!({
                            "record": "command",
                            "argv": argv,
                            "exit": d.exit,
                            "stdout": d.stdout.join("\n"),
                            "stderr": d.stderr,
                        })
                        .to_string(),
                    );
                }
            }
            Os::Linux => {
                for path in [
                    format!("/proc/{pid}/stat"),
                    "/proc/sys/kernel/random/boot_id".to_owned(),
                ] {
                    let content = std::fs::read_to_string(&path)
                        .unwrap_or_else(|err| format!("error: {err}"));
                    records.push(
                        json!({"record": "file", "path": path, "content": content}).to_string(),
                    );
                }
                let link = format!("/proc/{pid}/exe");
                let target = std::fs::read_link(&link).map_or_else(
                    |err| format!("error: {err}"),
                    |t| t.to_string_lossy().into_owned(),
                );
                records.push(json!({"record": "link", "path": link, "target": target}).to_string());
            }
        }
        Ok(())
    })();
    if let Err(err) = driver.stop() {
        driver.abort(&err);
    }
    outcome?;
    let mut stdout = records;
    stdout.append(&mut driver.stdout);
    driver.stdout = stdout;
    let (capture, notes, _) = capture_of(
        probe,
        variant,
        "process_formats",
        &ctx.cli_version,
        vec![wrapper.to_string_lossy().into_owned()],
        dirs.turn_dir.clone(),
        driver,
    );
    Ok(VariantOutcome {
        capture,
        extra: VariantExtra {
            cli: if probe.cli.is_empty() {
                "ps".to_owned()
            } else {
                probe.cli.clone()
            },
            env,
            notes,
            ..VariantExtra::default()
        },
    })
}

/// PC-11: a vendor command in the dedicated profile, without a model turn.
fn vendor_command(
    ctx: &RunContext,
    probe: &Probe,
    variant: &Variant,
    slot: &VariantSlot<'_>,
    spawner: &mut dyn Spawner,
    args: &[&str],
) -> anyhow::Result<VariantOutcome> {
    let dirs = &slot.dirs;
    ensure_run_dir(&dirs.run_dir)?;
    create_private_dir(&dirs.turn_dir)?;
    create_private_dir(&dirs.tmp_dir)?;
    let env = command_env(ctx, &dirs.tmp_dir);
    check_env(&env)?;
    let args: Vec<String> = args.iter().map(|s| (*s).to_owned()).collect();
    let driver = run_command(ctx, spawner, &ctx.cli_bin, &args, &env, &dirs.turn_dir)?;
    let mut argv = vec![ctx.cli_bin.to_string_lossy().into_owned()];
    argv.extend(args);
    let (capture, notes, _) = capture_of(
        probe,
        variant,
        "vendor_command",
        &ctx.cli_version,
        argv,
        dirs.turn_dir.clone(),
        driver,
    );
    Ok(VariantOutcome {
        capture,
        extra: VariantExtra {
            cli: "claude".to_owned(),
            env,
            notes,
            ..VariantExtra::default()
        },
    })
}

/// The runs an evaluator may read: this invocation's, plus the newest raw capture of each
/// dependency that did not run now (unreadable ones are skipped).
fn available_runs(
    ctx: &RunContext,
    plan: &ProbePlan,
    runs: &BTreeMap<String, ProbeRun>,
) -> BTreeMap<String, ProbeRun> {
    let mut out = runs.clone();
    for dep in plan.depends_on {
        if out.contains_key(*dep) {
            continue;
        }
        if let Ok(Some(dir)) = capture::latest_raw_dir(&ctx.root, dep)
            && let Ok(run) = capture::read_run(&dir)
        {
            out.insert((*dep).to_owned(), run);
        }
    }
    out
}

/// `<id> <pass|fail|needs-human> <summary>`.
pub fn result_line(verdict: &Verdict) -> String {
    let status = match verdict.status {
        Status::Pass => "pass",
        Status::Fail => "fail",
        Status::NeedsHuman => "needs-human",
    };
    format!("{} {status} {}", verdict.probe, verdict.summary)
}

/// Runs a selection end to end (steps 2 and 5–6 of the module docs) and returns each probe's run and
/// verdict, in run order.
///
/// # Errors
///
/// Fails on the quota refusal (nothing spawned), or on the first probe that fails with an error.
pub fn run_selection(
    ctx: &RunContext,
    selection: &[&Probe],
    spawner: &mut dyn Spawner,
    server: &dyn ProbeServerPort,
    ledger_path: &Path,
) -> anyhow::Result<Vec<(ProbeRun, Verdict)>> {
    let ledger = QuotaLedger::load(ledger_path)?;
    let ordered = run_order(selection);
    precheck_quota(&ledger, &ordered, &ctx.milestone, ctx.max_turns)?;
    let mut plans = Vec::with_capacity(ordered.len());
    for probe in &ordered {
        let Some(plan) = plan::plan(&probe.id) else {
            bail!("probes run: {} has no run plan", probe.id);
        };
        plans.push(plan);
    }
    let expected_tools = super::server::tools::expected_tools();
    let mut runs: BTreeMap<String, ProbeRun> = BTreeMap::new();
    let mut out = Vec::with_capacity(ordered.len());
    for (probe, plan) in ordered.iter().zip(plans) {
        QuotaLedger::reserve_on_disk(
            ledger_path,
            &probe.id,
            &ctx.milestone,
            probe.turns,
            ctx.max_turns,
            (ctx.clock)(),
        )?;
        let earlier = available_runs(ctx, plan, &runs);
        let run = run_probe(ctx, probe, plan, spawner, server, &earlier)?;
        let mut inputs_runs = available_runs(ctx, plan, &runs);
        inputs_runs.remove(&probe.id);
        let verdict = checks::evaluate(
            &run,
            &CheckInputs {
                runs: &inputs_runs,
                expected_tools: &expected_tools,
                certified_version: checks::CERTIFIED_CLAUDE_VERSION,
            },
        );
        RawDir {
            path: run.raw_dir.clone(),
        }
        .write_verdict(&verdict)?;
        output::line(&result_line(&verdict));
        runs.insert(probe.id.clone(), run.clone());
        out.push((run, verdict));
    }
    Ok(out)
}

/// `text` quoted for display in a POSIX shell (only when needed).
fn shell_word(text: &str) -> String {
    let plain = !text.is_empty()
        && text
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "-_./=:,+@%".contains(c));
    if plain {
        text.to_owned()
    } else {
        format!("'{}'", text.replace('\'', r"'\''"))
    }
}

/// The last line of a dry run: how many turns the selection reserves and whether the cap allows it.
pub fn dry_run_summary(ordered: &[&Probe], milestone: &str, used: u32, max_turns: u32) -> String {
    let total: u32 = ordered.iter().map(|p| p.turns).sum();
    let verdict = if used.saturating_add(total) > max_turns {
        "would be refused"
    } else {
        "would fit"
    };
    format!(
        "dry run: {} probe(s), {total} turn(s) to reserve under milestone {milestone}, {used} of {max_turns} used: {verdict}; nothing was spawned",
        ordered.len()
    )
}

/// The dry-run lines of one command: argv, working directory, environment.
fn dry_run_command(
    lines: &mut Vec<String>,
    program: &Path,
    args: &[String],
    cwd: &Path,
    env: &BTreeMap<String, String>,
) {
    let mut argv = vec![shell_word(&program.to_string_lossy())];
    argv.extend(args.iter().map(|a| shell_word(a)));
    lines.push(format!("    argv: {}", argv.join(" ")));
    lines.push(format!("    cwd: {}", cwd.display()));
    for (key, value) in env {
        lines.push(format!("    env: {key}={value}"));
    }
}

/// What `--dry-run` prints for a selection (no I/O).
pub fn dry_run_lines(ctx: &RunContext, ordered: &[&Probe]) -> Vec<String> {
    let token = ProbeToken::from_bytes(&DRY_RUN_TOKEN);
    let ts = timestamp_label((ctx.clock)());
    let mut lines = Vec::new();
    for probe in ordered {
        lines.push(format!("{} ({} turn(s) reserved)", probe.id, probe.turns));
        let Some(plan) = plan::plan(&probe.id) else {
            lines.push("  no run plan".to_owned());
            continue;
        };
        if plan.canaries {
            lines.push(
                "  canaries (created only if the path is free, removed afterwards):".to_owned(),
            );
            let turn_parent = ctx
                .data_dir
                .join("run")
                .join(format!("probe-{}-{ts}", probe.id));
            let planned = CanaryPlan {
                probe_id: probe.id.clone(),
                profile_dir: claude_config_dir(&ctx.data_dir),
                turn_parent,
                turn_name: "1-1-<turn-id>".to_owned(),
                witness_dir: ctx
                    .root
                    .join(capture::RAW_ROOT)
                    .join(&probe.id)
                    .join(&ts)
                    .join(capture::files::WITNESS),
                real_home: ctx.host.home.clone(),
                server_port: 0,
            };
            for path in canary::planned_paths(&planned) {
                lines.push(format!("    file {} (0600)", path.display()));
            }
            for slot in canary::unplantable(&planned) {
                lines.push(format!(
                    "    not planted: {}/{}: {}",
                    slot.location.as_str(),
                    slot.kind.as_str(),
                    slot.reason
                ));
            }
        }
        for (index, variant) in plan.variants.iter().enumerate() {
            let turn_no = u32::try_from(index + 1).unwrap_or(u32::MAX);
            let run_id = format!("probe-{}-{ts}", probe.id);
            let dirs = turn_dirs(&ctx.data_dir, &run_id, turn_no, 1, "<turn-id>");
            let condition = match variant.run_if {
                RunIf::Always => "",
                RunIf::PreviousStartupFailed => " (only if the previous variant failed at startup)",
            };
            let session = match variant.method {
                Method::Derived => {
                    lines.push(format!(
                        "  {}: derived from {}; nothing spawned",
                        variant.name,
                        if plan.depends_on.is_empty() {
                            "nothing".to_owned()
                        } else {
                            plan.depends_on.join(", ")
                        }
                    ));
                    continue;
                }
                Method::ServerSelfTest => {
                    lines.push(format!(
                        "  {}: server self-test over 127.0.0.1 ({} HTTP exchanges); no CLI",
                        variant.name,
                        selftest::steps().len()
                    ));
                    continue;
                }
                Method::BinaryObservation => {
                    lines.push(format!(
                        "  {}: --version and SHA-256 of the CLI at the start and the end",
                        variant.name
                    ));
                    dry_run_command(
                        &mut lines,
                        &ctx.cli_bin,
                        &["--version".to_owned()],
                        &dirs.turn_dir,
                        &command_env(ctx, &dirs.turn_dir),
                    );
                    continue;
                }
                Method::ProcessFormats => {
                    lines.push(format!(
                        "  {}: a sleeping wrapper script, then sysctl/ps (or /proc) on it",
                        variant.name
                    ));
                    let wrapper = dirs.turn_dir.join("wrapper.sh");
                    dry_run_command(
                        &mut lines,
                        &wrapper,
                        &[],
                        &dirs.turn_dir,
                        &recipes::base_env(&ctx.host, &wrapper, &ctx.host.home, &dirs.tmp_dir),
                    );
                    lines.push(format!(
                        "    file {} (0700): {WRAPPER_SCRIPT:?}",
                        wrapper.display()
                    ));
                    continue;
                }
                Method::VendorCommand { args } => {
                    lines.push(format!(
                        "  {}: a vendor command in the dedicated profile; no model turn",
                        variant.name
                    ));
                    let args: Vec<String> = args.iter().map(|a| (*a).to_owned()).collect();
                    dry_run_command(
                        &mut lines,
                        &ctx.cli_bin,
                        &args,
                        &dirs.turn_dir,
                        &command_env(ctx, &dirs.tmp_dir),
                    );
                    continue;
                }
                Method::Resume { from_probe, .. } => Session::Resume {
                    vendor_session_id: format!("<session of {from_probe}>"),
                },
                _ => Session::New {
                    session_id: "<session-uuid>".to_owned(),
                },
            };
            let bearer = token.expose().to_owned();
            let recipe = recipes::claude_full_lockdown(&recipe_input(
                ctx, variant, &dirs, 0, &bearer, session,
            ));
            let prompt = plan::prompt_of(variant).map_or_else(
                || "no prompt".to_owned(),
                |p| format!("prompt {}", shell_word(p)),
            );
            lines.push(format!(
                "  {}: {:?}{condition}; {prompt}",
                variant.name, variant.method
            ));
            dry_run_command(
                &mut lines,
                &recipe.program,
                &recipe.args,
                &recipe.cwd,
                &recipe.env,
            );
            for file in &recipe.files {
                lines.push(format!(
                    "    file {} (0{:o}): {}",
                    file.path.display(),
                    file.mode,
                    file.contents.replace(token.expose(), REDACTED)
                ));
            }
            if check_env(&recipe.env).is_err() {
                lines.push("    REFUSED: the environment fails the spec 05 §4.2 check".to_owned());
            }
        }
    }
    lines
}

/// Where one `probes run` invocation reads and writes, and what it knows about its host.
/// [`run_cli`] builds it from the process; the end-to-end tests inject a scratch tree.
#[derive(Debug, Clone)]
pub struct Invocation {
    /// The repository root: `xtask/probes.toml` is read from here.
    pub repo_root: PathBuf,
    /// Where `target/probes/` goes (raw captures, the server log, the turn ledger); the repository
    /// root in production.
    pub out_root: PathBuf,
    /// Host values for the recipe environment (spec 05 §4.2).
    pub host: HostEnv,
    /// The directory a relative `--data-dir` or `--cli-bin` is resolved against.
    pub cwd: PathBuf,
    /// The environment variables of [`INVOCATION_ENV`] that are set.
    pub env: BTreeMap<String, OsString>,
    /// Set when the run must stop early.
    pub interrupt: Interrupt,
}

/// The variables an invocation reads: the data-directory default (spec 00 §11.6) and `PATH` (only
/// when there is no `--cli-bin`).
pub const INVOCATION_ENV: &[&str] = &[
    "DAROMADAR_DATA_DIR",
    "DAROMADAR_HOME",
    "HOME",
    "PATH",
    "XDG_DATA_HOME",
];

impl Invocation {
    /// The production invocation: this repository, this process's environment and directory.
    ///
    /// # Errors
    ///
    /// Fails when `HOME` is unset or the working directory cannot be read.
    pub fn from_process() -> anyhow::Result<Self> {
        let root = crate::verify::exec::workspace_root();
        Ok(Self {
            repo_root: root.clone(),
            out_root: root,
            host: host_env_from_process()?,
            cwd: std::env::current_dir().context("reading the working directory")?,
            env: INVOCATION_ENV
                .iter()
                .filter_map(|k| std::env::var_os(k).map(|v| ((*k).to_owned(), v)))
                .collect(),
            interrupt: Interrupt::default(),
        })
    }
}

/// Refuses a milestone label that is not one: `P`, `M0`–`M8`, or a branch name that some registry
/// entry lists under `consumers`. Every label has a count of its own, so a mistyped or made-up label
/// would start again at 0 and bypass the cap (spec 11 §3.2: only the owner raises it, with
/// `--max-turns`).
///
/// # Errors
///
/// Fails with the label.
pub fn check_milestone(registry: &Registry, label: &str) -> anyhow::Result<()> {
    let known_branch = || {
        registry
            .probes
            .iter()
            .any(|p| p.consumers.iter().any(|c| c == label))
    };
    if !is_milestone_label(label) || (label.starts_with('m') && !known_branch()) {
        bail!(
            "probes run: --milestone {label:?} is not a milestone label (P, M0 to M8, or a branch a registry entry names under `consumers`)"
        );
    }
    Ok(())
}

/// `cargo xtask probes run`.
///
/// # Errors
///
/// Fails on a selection error, the quota refusal (exit 1, nothing spawned), or any run error; an
/// interrupted run ends with [`interrupt::Interrupted`] (exit 130).
pub fn run_cli(args: RunArgs) -> anyhow::Result<()> {
    let inv = Invocation::from_process()?;
    let _listener = if args.dry_run {
        None
    } else {
        Some(interrupt::listen(&inv.interrupt)?)
    };
    run_in(&inv, args).map(|_| ())
}

/// `probes run` for an [`Invocation`]: the selection, the path checks, the locks, the quota pre-check,
/// the dry run or the real run with [`spawn::SystemSpawner`] and an in-process probe server. Returns
/// each probe's run and verdict (empty for a dry run).
///
/// # Errors
///
/// As [`run_cli`].
pub fn run_in(inv: &Invocation, args: RunArgs) -> anyhow::Result<Vec<(ProbeRun, Verdict)>> {
    let root = inv.out_root.clone();
    let registry = super::load_registry(&inv.repo_root.join(super::REGISTRY_PATH))?;
    let selection = select(&registry, args.group.as_deref(), &args.only)?;
    check_milestone(&registry, &args.milestone)?;
    let ordered = run_order(&selection);
    let ledger_path = root.join(super::quota::TURNS_FILE);
    let total: u32 = ordered.iter().map(|p| p.turns).sum();
    let host = inv.host.clone();
    let absolute = |p: PathBuf| if p.is_absolute() { p } else { inv.cwd.join(p) };
    let data_dir = match args.data_dir {
        Some(dir) => absolute(dir),
        None => resolve_data_dir(host.os, &|k| inv.env.get(k).cloned())?,
    };
    // Before anything is spawned, written or locked: stat calls only.
    guard::check_data_dir(&data_dir, &host.home).context("probes run")?;
    let cli_bin = match args.cli_bin {
        Some(bin) => absolute(bin),
        None => resolve_cli("claude", inv.env.get("PATH").map(OsString::as_os_str))?,
    };
    check_cli_bin(&cli_bin)?;
    let config_dir = claude_config_dir(&data_dir);
    let mut ctx = RunContext {
        root: root.clone(),
        data_dir: data_dir.clone(),
        cli_bin,
        cli_version: String::new(),
        host,
        milestone: args.milestone.clone(),
        max_turns: args.max_turns,
        dry_run: args.dry_run,
        clock: wall_clock_ms,
        entropy: os_entropy,
        binary_start: None,
        interrupt: inv.interrupt.clone(),
    };
    if args.dry_run {
        let ledger = QuotaLedger::load(&ledger_path)?;
        for line in dry_run_lines(&ctx, &ordered) {
            output::line(&line);
        }
        output::line(&dry_run_summary(
            &ordered,
            &args.milestone,
            ledger.used(&args.milestone),
            args.max_turns,
        ));
        return Ok(Vec::new());
    }
    if !config_dir.is_dir() {
        bail!(
            "probes run: the dedicated profile {} does not exist; the owner logs it in first (spec 11 §3.2 Entry)",
            config_dir.display()
        );
    }
    let _run_lock = RunLock::ledger(&root)?;
    precheck_quota(
        &QuotaLedger::load(&ledger_path)?,
        &ordered,
        &args.milestone,
        args.max_turns,
    )?;
    let mut spawner = spawn::SystemSpawner;
    let run_root = data_dir.join("run");
    if !run_root.is_dir() {
        create_private_dir(&run_root)?;
    }
    let _profile_lock = RunLock::profile(&run_root, "claude")?;
    let start = observe_binary(&mut spawner, &ctx, &run_root)?;
    ctx.cli_version.clone_from(&start.version);
    ctx.binary_start = Some(start);

    let ts = timestamp_label(wall_clock_ms());
    let server_dir = root.join(super::server::DEFAULT_LOG_DIR);
    std::fs::create_dir_all(&server_dir)
        .with_context(|| format!("creating {}", server_dir.display()))?;
    let token = ProbeToken::generate()?;
    let log_path = super::server::default_log_path(&root, &ts);
    let handle = super::server::start(super::server::ServerConfig {
        port: 0,
        token,
        allowed_origins: Vec::new(),
        effect_path: super::server::effect_path_for(&log_path),
        log_path,
        controls: ServerControls::default(),
    })?;
    let port = HandlePort::new(handle);
    output::notice(&format!(
        "probes run: {} probe(s), {total} turn(s) under milestone {} (cap {}), server on 127.0.0.1:{}",
        ordered.len(),
        args.milestone,
        args.max_turns,
        port.port()
    ));
    let result = run_selection(&ctx, &ordered, &mut spawner, &port, &ledger_path);
    let stopped = port.shutdown();
    let results = result?;
    stopped?;
    let after = QuotaLedger::load(&ledger_path)?;
    output::notice(&format!(
        "probes run: {} verdict(s) written under {}; milestone {} has used {} of {} turns",
        results.len(),
        root.join(capture::RAW_ROOT).display(),
        args.milestone,
        after.used(&args.milestone),
        args.max_turns
    ));
    Ok(results)
}

/// `YYYYMMDDTHHMMSSZ` (UTC) for an epoch-millisecond time: the `<timestamp>` of raw capture
/// directories, sortable as text.
pub fn timestamp_label(epoch_ms: i64) -> String {
    let secs = epoch_ms.div_euclid(1000);
    let days = secs.div_euclid(86_400);
    let rem = secs.rem_euclid(86_400);
    let (y, m, d) = civil_from_days(days);
    format!(
        "{y:04}{m:02}{d:02}T{:02}{:02}{:02}Z",
        rem / 3600,
        (rem % 3600) / 60,
        rem % 60
    )
}

/// Days since 1970-01-01 to a proleptic Gregorian `(year, month, day)` (H. Hinnant's algorithm).
fn civil_from_days(days: i64) -> (i64, i64, i64) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    (if m <= 2 { y + 1 } else { y }, m, d)
}

/// A UUID string with version 4 and RFC 4122 variant bits set, for `--session-id` and the
/// stdin `uuid` field.
pub fn format_uuid_v4(mut bytes: [u8; 16]) -> String {
    bytes[6] = (bytes[6] & 0x0f) | 0x40;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    let hex: String = bytes.iter().map(|b| format!("{b:02x}")).collect();
    format!(
        "{}-{}-{}-{}-{}",
        &hex[0..8],
        &hex[8..12],
        &hex[12..16],
        &hex[16..20],
        &hex[20..32]
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::probes::checks::plan::PLANS;

    fn registry() -> Registry {
        let root = crate::verify::exec::workspace_root();
        crate::probes::load_registry(&root.join(crate::probes::REGISTRY_PATH)).unwrap()
    }

    #[test]
    fn turn_dirs_follow_spec_05_section_4_1() {
        let dirs = turn_dirs(Path::new("/data"), "probe-PC-1-x", 1, 1, "t1");
        assert_eq!(dirs.run_dir, PathBuf::from("/data/run/probe-PC-1-x"));
        assert_eq!(
            dirs.turn_dir,
            PathBuf::from("/data/run/probe-PC-1-x/1-1-t1")
        );
        assert_eq!(
            dirs.tmp_dir,
            PathBuf::from("/data/run/probe-PC-1-x/1-1-t1/tmp")
        );
        assert_eq!(
            claude_config_dir(Path::new("/data")),
            PathBuf::from("/data/providers/claude/config")
        );
    }

    #[test]
    fn data_dir_follows_the_spec_00_override_order() {
        let env = |pairs: &'static [(&'static str, &'static str)]| {
            move |k: &str| {
                pairs
                    .iter()
                    .find(|(key, _)| *key == k)
                    .map(|(_, v)| OsString::from(v))
            }
        };
        let get = env(&[
            ("HOME", "/h"),
            ("DAROMADAR_HOME", "/dh"),
            ("DAROMADAR_DATA_DIR", "/dd"),
        ]);
        assert_eq!(
            resolve_data_dir(Os::MacOs, &get).unwrap(),
            PathBuf::from("/dd")
        );
        let get = env(&[("HOME", "/h"), ("DAROMADAR_HOME", "/dh")]);
        assert_eq!(
            resolve_data_dir(Os::Linux, &get).unwrap(),
            PathBuf::from("/dh")
        );
        let get = env(&[("HOME", "/h")]);
        assert_eq!(
            resolve_data_dir(Os::MacOs, &get).unwrap(),
            PathBuf::from("/h/Library/Application Support/daromadar")
        );
        let get = env(&[("HOME", "/h"), ("XDG_DATA_HOME", "rel")]);
        assert_eq!(
            resolve_data_dir(Os::Linux, &get).unwrap(),
            PathBuf::from("/h/.local/share/daromadar")
        );
        let get = env(&[("DAROMADAR_DATA_DIR", "rel")]);
        assert!(resolve_data_dir(Os::MacOs, &get).is_err());
        assert!(resolve_data_dir(Os::MacOs, &env(&[])).is_err());
    }

    #[test]
    fn selection_by_group_alias_and_refusals() {
        let r = registry();
        let c = select(&r, Some("C"), &[]).unwrap();
        assert_eq!(c.len(), 19);
        let only = select(&r, None, &["P-CL-05".to_owned(), "PC-7".to_owned()]).unwrap();
        assert_eq!(
            only.iter().map(|p| p.id.as_str()).collect::<Vec<_>>(),
            ["PC-7"]
        );
        assert!(select(&r, None, &[]).is_err());
        assert!(select(&r, Some("X"), &[]).is_err());
        assert!(select(&r, Some("C"), &["PM-1".to_owned()]).is_err());
        assert!(select(&r, None, &["PX-1".to_owned()]).is_err());
        assert!(select(&r, Some("Q"), &[]).is_err());
    }

    #[test]
    fn dependencies_run_first() {
        let r = registry();
        let mut all = select(&r, Some("C"), &[]).unwrap();
        all.extend(select(&r, Some("M"), &[]).unwrap());
        let ordered = order_by_dependencies(&all);
        assert_eq!(ordered.len(), all.len());
        let pos = |id: &str| ordered.iter().position(|p| p.id == id).unwrap();
        for plan in PLANS {
            for dep in plan.depends_on {
                if ordered.iter().any(|p| p.id == *dep) {
                    assert!(pos(dep) < pos(plan.id), "{dep} before {}", plan.id);
                }
            }
        }
    }

    #[test]
    fn quota_precheck_refuses_a_selection_past_the_cap() {
        let r = registry();
        let c = select(&r, Some("C"), &[]).unwrap();
        let total: u32 = c.iter().map(|p| p.turns).sum();
        let ledger = QuotaLedger::default();
        assert!(precheck_quota(&ledger, &c, "P", total).is_ok());
        let err = precheck_quota(&ledger, &c, "P", total - 1).unwrap_err();
        assert!(err.to_string().contains("nothing was spawned"), "{err}");
    }

    #[test]
    fn only_real_milestone_labels_are_accepted() {
        let r = registry();
        for ok in ["P", "M0", "M2", "M8", "m6-codex"] {
            check_milestone(&r, ok).unwrap();
        }
        for bad in [
            "p",
            "P ",
            "P2",
            "",
            "M9",
            "m2",
            "m6-",
            "m9-made-up",
            "m1-anything",
            "main",
        ] {
            let err = check_milestone(&r, bad).unwrap_err().to_string();
            assert!(err.contains("milestone label"), "{bad}: {err}");
        }
    }

    #[test]
    fn timestamp_and_uuid_formats() {
        assert_eq!(timestamp_label(0), "19700101T000000Z");
        assert_eq!(timestamp_label(1_764_460_800_000), "20251130T000000Z");
        assert_eq!(timestamp_label(951_782_400_000), "20000229T000000Z");
        let uuid = format_uuid_v4([0xff; 16]);
        assert_eq!(uuid, "ffffffff-ffff-4fff-bfff-ffffffffffff");
    }
}
