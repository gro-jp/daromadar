//! What one probe variant produced, in memory ([`Capture`]) and on disk ([`RawDir`]).
//!
//! Raw layout (git-ignored; spec 11 §3.2 "captures stdout, stderr, exit code and the server log into
//! `target/probes/raw/<id>/<timestamp>/`"):
//!
//! ```text
//! target/probes/raw/<id>/<timestamp>/        one `probes run` of one probe
//!   meta.toml          spec 11 §9 keys, for `fixtures scrub` (also in each variant and turn-files/:
//!                      every fixture directory needs one)
//!   <variant>/                               one spawned child (`main`, `sigint`, `sigterm`, …)
//!     argv.json        program + args (never a token: the token lives only in mcp.json)
//!     env.json         the complete child environment (no secret: probes run in subscription mode);
//!                      the values of USER and LOGNAME are written as `user`
//!     stdin.jsonl      every line written to stdin
//!     stdout.jsonl     raw stdout, line for line
//!     stderr.log       raw stderr
//!     exit.toml        exit code / signal, signals sent, timings (ms since spawn)
//!     server.jsonl     the probe server log slice of this variant
//!     turn-files/      copies of the generated files; mcp.json with the token replaced by REDACTED
//!     canaries.toml    planted and skipped canaries and the canary report
//!     meta.toml        spec 11 §9 keys (probe, cli, cli_version, captured_on, recipe_sha256,
//!                      synthetic = false, source = "", scrub_version)
//!   claude_resume_cumulative_usage.jsonl
//!                      PC-7 only: the stdout of PC-6's `main` followed by PC-7's, the fixture of
//!                      spec 11 §3.2 (both results, ids scrubbed consistently)
//!   canary-witness/    where the canary hooks write (empty = no hook ran)
//!   verdict.toml       the check result for the whole probe
//! ```
//!
//! Every directory is 0700 and every file 0600. `exit.toml` also carries the variant name, its run
//! order (`order`), the recipe, the raw `--version` output, the turn directory, `timed_out` and the
//! runner's `notes` (what it decided and why: "no system/init within 60 s; prompt written anyway",
//! a stdin write that failed); [`read_run`] rebuilds a [`Capture`] from these files. The probe
//! server token never reaches a raw file: argv and env never hold it, `turn-files/mcp.json` has it
//! replaced by `REDACTED`, and the runner replaces it in stdout, stderr and the server log slice
//! before writing (the server's own log already replaces it and every credential-like value).
//!
//! Raw files are unscrubbed (paths under the home, account fields of `system/init`); they stay under
//! `target/` and become fixtures only through `cargo xtask fixtures scrub` (spec 11 §9).
//!
//! Variants that do not drive the CLI through a turn write their observations as JSON lines into
//! `stdout.jsonl`, one object per line with a `record` key (the checks read them from
//! [`Capture::stdout`]):
//! - `BinaryObservation` (P-CL-12): `{"record":"binary","when":"start"|"end","path",
//!   "size","mtime_ms","sha256","version"}`;
//! - `ProcessFormats` (P-SYS-01): `{"record":"wrapper","pid"}`, then one
//!   `{"record":"command","argv":[…],"exit":{"code","signal"},"stdout","stderr"}` per command
//!   (`sysctl -n kern.boottime`, `ps -o lstart= -p <pid>`, `ps -o comm= -p <pid>` on macOS) or one
//!   `{"record":"file","path","content"}` / `{"record":"link","path","target"}` per `/proc` read
//!   (Linux);
//! - `ServerSelfTest` (PR-16-06): one `{"record":"exchange","step","request":{"headers","body"},
//!   "status","headers","stream","body","head_ms","elapsed_ms"}` per HTTP exchange (`head_ms` = time
//!   to the first response byte; `body` of an SSE
//!   response = the array of its parsed `data:` payloads), or `{"record":"exchange","step",
//!   "error"}` when the exchange failed;
//! - `VendorCommand` (PC-11): the command's own stdout, line for line.
//!
//! This file's types are the interface between the runner and `probes/checks*`.

use std::fs;
use std::io::Write as _;
use std::path::{Path, PathBuf};

use anyhow::{Context as _, bail};
use serde::{Deserialize, Serialize};

use super::spawn::{ExitInfo, Signal};
use crate::probes::canary::{CanaryReport, CanarySet};
use crate::probes::server::log::LogEntry;

/// Raw capture root, relative to the repository root.
pub const RAW_ROOT: &str = "target/probes/raw";

/// File names inside a variant directory.
pub mod files {
    /// argv.
    pub const ARGV: &str = "argv.json";
    /// Environment.
    pub const ENV: &str = "env.json";
    /// stdin lines.
    pub const STDIN: &str = "stdin.jsonl";
    /// stdout lines.
    pub const STDOUT: &str = "stdout.jsonl";
    /// stderr.
    pub const STDERR: &str = "stderr.log";
    /// Exit and timing.
    pub const EXIT: &str = "exit.toml";
    /// Probe server log slice.
    pub const SERVER: &str = "server.jsonl";
    /// Generated-file copies.
    pub const TURN_FILES: &str = "turn-files";
    /// Canaries.
    pub const CANARIES: &str = "canaries.toml";
    /// Fixture metadata draft.
    pub const META: &str = "meta.toml";
    /// The probe's verdict (in the timestamp directory, next to the variants).
    pub const VERDICT: &str = "verdict.toml";
    /// The canary hooks' witness directory (in the timestamp directory).
    pub const WITNESS: &str = "canary-witness";
}

/// A signal the runner sent, with when (ms since spawn).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct SentSignal {
    /// The signal.
    pub signal: Signal,
    /// Milliseconds after spawn.
    pub at_ms: u64,
}

/// Timings of one child, in ms since spawn.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Timings {
    /// First stdout line.
    pub first_stdout_ms: Option<u64>,
    /// `system/init` line.
    pub init_ms: Option<u64>,
    /// Whether `system/init` came before the prompt was written (P-CL-01). Recorded as it happens,
    /// because both can fall into the same millisecond. `None` = no init.
    pub init_before_prompt: Option<bool>,
    /// Prompt line written (None = never written: an init-only variant, or a startup failure).
    pub prompt_written_ms: Option<u64>,
    /// First `result` line.
    pub result_ms: Option<u64>,
    /// Whether the first `result` came before stdin was closed. Recorded as it happens (one
    /// millisecond can hold both). `None` = no result.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub result_before_stdin_close: Option<bool>,
    /// stdin closed.
    pub stdin_closed_ms: Option<u64>,
    /// Child reaped.
    pub exited_ms: Option<u64>,
    /// Whether the child was reaped before stdin was closed (so nothing the runner did on the way out
    /// can have caused the exit). `None` = not reaped.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exit_before_stdin_close: Option<bool>,
}

/// One spawned child's complete record.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Capture {
    /// Registry id.
    pub probe: String,
    /// Variant name from the plan (`main`, `sigint`, …).
    pub variant: String,
    /// The recipe used (`claude_full_lockdown`).
    pub recipe: String,
    /// `claude --version` output at run start (`2.1.332 (Claude Code)`).
    pub cli_version: String,
    /// Program + args.
    pub argv: Vec<String>,
    /// The per-turn directory (the child's cwd).
    pub turn_dir: PathBuf,
    /// Lines written to stdin.
    pub stdin: Vec<String>,
    /// stdout, line for line.
    pub stdout: Vec<String>,
    /// stderr text.
    pub stderr: String,
    /// How the child ended; `None` if it had to be killed and was never reaped (never expected).
    pub exit: Option<ExitInfo>,
    /// Signals sent.
    pub signals: Vec<SentSignal>,
    /// Whether the runner gave up waiting at some step (init, result or exit).
    pub timed_out: bool,
    /// Timings.
    pub timings: Timings,
    /// Wall clock at spawn (epoch milliseconds), so `signals` and `timings` (ms since spawn) can be
    /// compared with the server log's `t_ms`. `None` when no child was driven.
    pub spawned_at_ms: Option<i64>,
    /// The probe server log slice of this variant.
    pub server_log: Vec<LogEntry>,
    /// Canary report (empty when the plan plants none).
    pub canaries: CanaryReport,
}

impl Capture {
    /// stdout lines that parse as JSON objects, in order (non-JSON lines skipped).
    pub fn stdout_json(&self) -> Vec<serde_json::Value> {
        self.stdout
            .iter()
            .filter_map(|l| serde_json::from_str::<serde_json::Value>(l).ok())
            .filter(serde_json::Value::is_object)
            .collect()
    }
}

/// Every capture of one probe run (one per variant that ran), plus where it is on disk.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ProbeRun {
    /// Registry id.
    pub probe: String,
    /// `target/probes/raw/<id>/<timestamp>/`.
    pub raw_dir: PathBuf,
    /// The captures, in run order.
    pub captures: Vec<Capture>,
}

impl ProbeRun {
    /// The capture of `variant`, if that variant ran.
    pub fn variant(&self, variant: &str) -> Option<&Capture> {
        self.captures.iter().find(|c| c.variant == variant)
    }
}

/// What a variant directory holds besides the [`Capture`] itself.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct VariantExtra {
    /// The `cli` of `meta.toml` (`claude`; the registry `cli` for other probes).
    pub cli: String,
    /// `captured_on` of `meta.toml` (`YYYY-MM-DD`, UTC).
    pub captured_on: String,
    /// The complete child environment (`env.json`; never a secret: probes run in subscription
    /// mode and the token lives only in `mcp.json`).
    pub env: std::collections::BTreeMap<String, String>,
    /// The runner's notes (what it decided and why).
    pub notes: Vec<String>,
    /// Copies of the generated files, `(file name, contents)`, the token already replaced.
    pub turn_files: Vec<(String, String)>,
    /// The planted canaries, if any (names and markers only; contents are in the module table).
    pub canaries: Option<CanarySet>,
}

/// `exit.toml`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
struct ExitFile {
    order: u32,
    variant: String,
    recipe: String,
    cli_version: String,
    turn_dir: PathBuf,
    timed_out: bool,
    #[serde(default)]
    notes: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    spawned_at_ms: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    exit: Option<ExitInfo>,
    #[serde(default)]
    timings: Timings,
    #[serde(default)]
    signals: Vec<SentSignal>,
}

/// `meta.toml` (spec 11 §9 keys).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct MetaFile {
    probe: String,
    cli: String,
    cli_version: String,
    captured_on: String,
    recipe_sha256: String,
    synthetic: bool,
    source: String,
    scrub_version: i64,
}

/// One planted canary in `canaries.toml`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct PlantedRow {
    location: String,
    kind: String,
    path: PathBuf,
    marker: String,
}

/// One skipped canary in `canaries.toml`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct SkippedRow {
    location: String,
    kind: String,
    path: PathBuf,
    reason: String,
}

/// `canaries.toml`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
struct CanariesFile {
    #[serde(default)]
    report: CanaryReport,
    #[serde(default)]
    planted: Vec<PlantedRow>,
    #[serde(default)]
    skipped: Vec<SkippedRow>,
}

/// Creates `dir` 0700 (it must not exist; parents are created 0700 as needed).
///
/// # Errors
///
/// Fails when it exists or cannot be created.
pub fn create_private_dir(dir: &Path) -> anyhow::Result<()> {
    use std::os::unix::fs::DirBuilderExt as _;
    if let Some(parent) = dir.parent() {
        fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(parent)
            .with_context(|| format!("creating {}", parent.display()))?;
    }
    fs::DirBuilder::new()
        .mode(0o700)
        .create(dir)
        .with_context(|| format!("creating {} (it must not exist)", dir.display()))
}

/// Writes a new file 0600 (it must not exist).
///
/// # Errors
///
/// Fails when it exists or cannot be written.
pub fn write_private_file(path: &Path, contents: &[u8]) -> anyhow::Result<()> {
    use std::os::unix::fs::OpenOptionsExt as _;
    let mut file = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)
        .with_context(|| format!("creating {}", path.display()))?;
    file.write_all(contents)
        .with_context(|| format!("writing {}", path.display()))
}

/// The environment as `env.json` records it: the owner's login name (`USER`, `LOGNAME`) becomes
/// `user`. `fixtures check` rejects the login name, and no probe asks about it.
fn recorded_env(
    env: &std::collections::BTreeMap<String, String>,
) -> std::collections::BTreeMap<String, String> {
    env.iter()
        .map(|(key, value)| match key.as_str() {
            "USER" | "LOGNAME" => (key.clone(), "user".to_owned()),
            _ => (key.clone(), value.clone()),
        })
        .collect()
}

/// `lines` joined, each followed by `\n`.
fn jsonl(lines: impl IntoIterator<Item = impl AsRef<str>>) -> String {
    let mut out = String::new();
    for line in lines {
        out.push_str(line.as_ref());
        out.push('\n');
    }
    out
}

/// One probe run's raw directory.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RawDir {
    /// `target/probes/raw/<id>/<timestamp>/`.
    pub path: PathBuf,
}

impl RawDir {
    /// Creates `<root>/target/probes/raw/<id>/<timestamp>/` (must not exist).
    ///
    /// # Errors
    ///
    /// Fails when it exists or cannot be created.
    pub fn create(root: &Path, probe: &str, timestamp: &str) -> anyhow::Result<Self> {
        if probe.is_empty() || !probe.chars().all(|c| c.is_ascii_alphanumeric() || c == '-') {
            bail!("raw capture: bad probe id {probe:?}");
        }
        let path = root.join(RAW_ROOT).join(probe).join(timestamp);
        create_private_dir(&path)?;
        Ok(Self { path })
    }

    /// The canary witness directory of this run.
    pub fn witness_dir(&self) -> PathBuf {
        self.path.join(files::WITNESS)
    }

    /// Writes one capture into `<variant>/` (module layout).
    ///
    /// # Errors
    ///
    /// Fails when a file cannot be written.
    pub fn write_capture(&self, capture: &Capture) -> anyhow::Result<()> {
        self.write_capture_with(
            capture,
            &VariantExtra {
                cli: "claude".to_owned(),
                ..VariantExtra::default()
            },
        )
    }

    /// [`RawDir::write_capture`] with the runner's extras (notes, turn-file copies, canaries,
    /// `meta.toml` values).
    ///
    /// # Errors
    ///
    /// Fails when the variant directory exists or a file cannot be written.
    pub fn write_capture_with(
        &self,
        capture: &Capture,
        extra: &VariantExtra,
    ) -> anyhow::Result<()> {
        if capture.variant.is_empty()
            || capture.variant.contains('/')
            || capture.variant.starts_with('.')
            || capture.variant == files::WITNESS
        {
            bail!("raw capture: bad variant name {:?}", capture.variant);
        }
        let order = u32::try_from(variant_dirs(&self.path)?.len()).unwrap_or(u32::MAX);
        let dir = self.path.join(&capture.variant);
        create_private_dir(&dir)?;
        let write = |name: &str, text: &str| write_private_file(&dir.join(name), text.as_bytes());
        write(
            files::ARGV,
            &serde_json::to_string_pretty(&capture.argv).context("argv")?,
        )?;
        write(
            files::ENV,
            &serde_json::to_string_pretty(&recorded_env(&extra.env)).context("env")?,
        )?;
        write(files::STDIN, &jsonl(&capture.stdin))?;
        write(files::STDOUT, &jsonl(&capture.stdout))?;
        write(files::STDERR, &capture.stderr)?;
        let exit = ExitFile {
            order,
            variant: capture.variant.clone(),
            recipe: capture.recipe.clone(),
            cli_version: capture.cli_version.clone(),
            turn_dir: capture.turn_dir.clone(),
            timed_out: capture.timed_out,
            notes: extra.notes.clone(),
            spawned_at_ms: capture.spawned_at_ms,
            exit: capture.exit,
            timings: capture.timings,
            signals: capture.signals.clone(),
        };
        write(files::EXIT, &toml::to_string(&exit).context("exit.toml")?)?;
        let mut server = String::new();
        for entry in &capture.server_log {
            server.push_str(&serde_json::to_string(entry).context("server log entry")?);
            server.push('\n');
        }
        write(files::SERVER, &server)?;
        if !extra.turn_files.is_empty() {
            let turn = dir.join(files::TURN_FILES);
            create_private_dir(&turn)?;
            for (name, contents) in &extra.turn_files {
                if name.contains('/') || name.starts_with('.') || name.is_empty() {
                    bail!("raw capture: bad turn-file name {name:?}");
                }
                write_private_file(&turn.join(name), contents.as_bytes())?;
            }
        }
        let canaries = CanariesFile {
            report: capture.canaries.clone(),
            planted: extra
                .canaries
                .iter()
                .flat_map(|set| set.planted.iter())
                .map(|p| PlantedRow {
                    location: p.location.as_str().to_owned(),
                    kind: p.kind.as_str().to_owned(),
                    path: p.path.clone(),
                    marker: p.marker.clone(),
                })
                .collect(),
            skipped: extra
                .canaries
                .iter()
                .flat_map(|set| set.skipped.iter())
                .map(|s| SkippedRow {
                    location: s.location.as_str().to_owned(),
                    kind: s.kind.as_str().to_owned(),
                    path: s.path.clone(),
                    reason: s.reason.clone(),
                })
                .collect(),
        };
        write(
            files::CANARIES,
            &toml::to_string(&canaries).context("canaries.toml")?,
        )?;
        let meta = MetaFile {
            probe: capture.probe.clone(),
            cli: if extra.cli.is_empty() {
                "claude".to_owned()
            } else {
                extra.cli.clone()
            },
            cli_version: capture
                .cli_version
                .split_whitespace()
                .next()
                .unwrap_or("")
                .to_owned(),
            captured_on: extra.captured_on.clone(),
            recipe_sha256: crate::probes::recipes::recipe_sha256(),
            synthetic: false,
            source: String::new(),
            scrub_version: crate::fixtures::scrub::SCRUB_VERSION,
        };
        let meta = toml::to_string(&meta).context("meta.toml")?;
        write(files::META, &meta)?;
        if !extra.turn_files.is_empty() {
            write_private_file(
                &dir.join(files::TURN_FILES).join(files::META),
                meta.as_bytes(),
            )?;
        }
        let run_meta = self.path.join(files::META);
        if !run_meta.exists() {
            write_private_file(&run_meta, meta.as_bytes())?;
        }
        Ok(())
    }

    /// Writes an extra file of lines next to the variants.
    ///
    /// # Errors
    ///
    /// Fails when the file exists or cannot be written.
    pub fn write_extra<'l>(
        &self,
        name: &str,
        lines: impl IntoIterator<Item = &'l str>,
    ) -> anyhow::Result<()> {
        if name.contains('/') || name.starts_with('.') || name.is_empty() {
            bail!("raw capture: bad file name {name:?}");
        }
        write_private_file(&self.path.join(name), jsonl(lines).as_bytes())
    }

    /// Writes `verdict.toml`.
    ///
    /// # Errors
    ///
    /// Fails when the file cannot be written.
    pub fn write_verdict(&self, verdict: &crate::probes::checks::Verdict) -> anyhow::Result<()> {
        let text = toml::to_string(verdict).context("serialising the verdict")?;
        write_private_file(&self.path.join(files::VERDICT), text.as_bytes())
    }
}

/// The variant directories of a raw directory (those holding an `exit.toml`).
fn variant_dirs(raw_dir: &Path) -> anyhow::Result<Vec<PathBuf>> {
    let mut out = Vec::new();
    let entries =
        fs::read_dir(raw_dir).with_context(|| format!("listing {}", raw_dir.display()))?;
    for entry in entries {
        let entry = entry.with_context(|| format!("listing {}", raw_dir.display()))?;
        let path = entry.path();
        if path.is_dir() && path.join(files::EXIT).is_file() {
            out.push(path);
        }
    }
    Ok(out)
}

/// Reads one variant directory back.
fn read_capture(dir: &Path) -> anyhow::Result<(u32, Capture)> {
    let read = |name: &str| -> anyhow::Result<String> {
        let path = dir.join(name);
        fs::read_to_string(&path).with_context(|| format!("reading {}", path.display()))
    };
    let read_or_empty = |name: &str| -> anyhow::Result<String> {
        match fs::read_to_string(dir.join(name)) {
            Ok(text) => Ok(text),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(String::new()),
            Err(err) => Err(err).with_context(|| format!("reading {}", dir.join(name).display())),
        }
    };
    let exit: ExitFile = toml::from_str(&read(files::EXIT)?)
        .with_context(|| format!("parsing {}", dir.join(files::EXIT).display()))?;
    let meta: MetaFile = toml::from_str(&read(files::META)?)
        .with_context(|| format!("parsing {}", dir.join(files::META).display()))?;
    let argv: Vec<String> = serde_json::from_str(&read(files::ARGV)?)
        .with_context(|| format!("parsing {}", dir.join(files::ARGV).display()))?;
    let lines = |text: String| -> Vec<String> { text.lines().map(str::to_owned).collect() };
    let mut server_log = Vec::new();
    for (i, line) in read_or_empty(files::SERVER)?.lines().enumerate() {
        if line.trim().is_empty() {
            continue;
        }
        server_log.push(
            serde_json::from_str::<LogEntry>(line).with_context(|| {
                format!("parsing {}:{}", dir.join(files::SERVER).display(), i + 1)
            })?,
        );
    }
    let canaries: CanariesFile = match read_or_empty(files::CANARIES)? {
        text if text.is_empty() => CanariesFile::default(),
        text => toml::from_str(&text)
            .with_context(|| format!("parsing {}", dir.join(files::CANARIES).display()))?,
    };
    Ok((
        exit.order,
        Capture {
            probe: meta.probe,
            variant: exit.variant,
            recipe: exit.recipe,
            cli_version: exit.cli_version,
            argv,
            turn_dir: exit.turn_dir,
            stdin: lines(read_or_empty(files::STDIN)?),
            stdout: lines(read_or_empty(files::STDOUT)?),
            stderr: read_or_empty(files::STDERR)?,
            exit: exit.exit,
            signals: exit.signals,
            timed_out: exit.timed_out,
            timings: exit.timings,
            spawned_at_ms: exit.spawned_at_ms,
            server_log,
            canaries: canaries.report,
        },
    ))
}

/// Reads a probe run back from its raw directory (for the derived probes, which evaluate captures
/// of earlier runs: PM-1 reads PC-1's server log).
///
/// # Errors
///
/// Fails when the directory does not hold a readable run.
pub fn read_run(raw_dir: &Path) -> anyhow::Result<ProbeRun> {
    if !raw_dir.is_dir() {
        bail!("{} is not a raw capture directory", raw_dir.display());
    }
    let mut captures = Vec::new();
    for dir in variant_dirs(raw_dir)? {
        captures.push(read_capture(&dir)?);
    }
    captures.sort_by_key(|(order, _)| *order);
    let captures: Vec<Capture> = captures.into_iter().map(|(_, c)| c).collect();
    let probe = match captures.first() {
        Some(c) => c.probe.clone(),
        None => raw_dir
            .parent()
            .and_then(Path::file_name)
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default(),
    };
    Ok(ProbeRun {
        probe,
        raw_dir: raw_dir.to_path_buf(),
        captures,
    })
}

/// The newest `target/probes/raw/<id>/<timestamp>/` of a probe (timestamps sort lexically).
///
/// # Errors
///
/// Fails when the directory cannot be listed; `Ok(None)` when the probe never ran.
pub fn latest_raw_dir(root: &Path, probe: &str) -> anyhow::Result<Option<PathBuf>> {
    let dir = root.join(RAW_ROOT).join(probe);
    let entries = match fs::read_dir(&dir) {
        Ok(entries) => entries,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(err) => return Err(err).with_context(|| format!("listing {}", dir.display())),
    };
    let mut best: Option<String> = None;
    for entry in entries {
        let entry = entry.with_context(|| format!("listing {}", dir.display()))?;
        let name = entry.file_name().to_string_lossy().into_owned();
        let looks_like_label = !name.is_empty()
            && name
                .chars()
                .all(|c| c.is_ascii_digit() || c == 'T' || c == 'Z' || c == '-');
        if looks_like_label && entry.path().is_dir() && best.as_ref().is_none_or(|b| name > *b) {
            best = Some(name);
        }
    }
    Ok(best.map(|name| dir.join(name)))
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::os::unix::fs::PermissionsExt as _;

    use super::*;
    use crate::probes::canary::{Kind, Location, Skipped};
    use crate::probes::checks::{Status, Verdict};

    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("xtask-capture-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        dir
    }

    fn capture(variant: &str) -> Capture {
        Capture {
            probe: "PC-10".into(),
            variant: variant.into(),
            recipe: "claude_full_lockdown".into(),
            cli_version: "2.1.332 (Claude Code)".into(),
            argv: vec!["/bin/claude".into(), "-p".into(), String::new()],
            turn_dir: PathBuf::from("/data/run/r/1-1-t"),
            stdin: vec![r#"{"type":"user"}"#.into()],
            stdout: vec![
                r#"{"type":"system","subtype":"init"}"#.into(),
                "not json".into(),
            ],
            stderr: "warn: x\n".into(),
            exit: Some(ExitInfo {
                code: Some(143),
                signal: None,
            }),
            signals: vec![SentSignal {
                signal: Signal::Term,
                at_ms: 2100,
            }],
            timed_out: false,
            timings: Timings {
                first_stdout_ms: Some(5),
                init_ms: Some(5),
                prompt_written_ms: Some(6),
                ..Timings::default()
            },
            spawned_at_ms: Some(1_764_460_800_000),
            server_log: vec![
                serde_json::from_value(serde_json::json!({
                    "dir": "c2s", "seq": 3, "t_ms": 1, "method": "POST", "path": "/mcp",
                    "headers": {}, "auth": "valid", "body": {"method": "tools/call"},
                }))
                .unwrap(),
            ],
            canaries: CanaryReport {
                planted: vec!["profile/claude-md".into()],
                skipped: vec!["profile/settings-hook".into()],
                markers_seen: vec![("CANARY-PC-1-P-MD".into(), "stdout".into())],
                ..CanaryReport::default()
            },
        }
    }

    #[test]
    fn a_run_round_trips_through_the_raw_layout_with_private_modes() {
        let root = scratch("roundtrip");
        let raw = RawDir::create(&root, "PC-10", "20261130T120000Z").unwrap();
        assert_eq!(
            raw.path,
            root.join("target/probes/raw/PC-10/20261130T120000Z")
        );
        let extra = VariantExtra {
            cli: "claude".into(),
            captured_on: "2026-11-30".into(),
            env: BTreeMap::from([
                ("TERM".to_owned(), "dumb".to_owned()),
                ("USER".to_owned(), "someone".to_owned()),
                ("LOGNAME".to_owned(), "someone".to_owned()),
            ]),
            notes: vec!["n1".into()],
            turn_files: vec![("mcp.json".into(), "{\"Bearer REDACTED\"}".into())],
            canaries: Some(CanarySet {
                skipped: vec![Skipped {
                    location: Location::Profile,
                    kind: Kind::SettingsHook,
                    path: "/data/p/settings.json".into(),
                    reason: "already exists".into(),
                }],
                ..CanarySet::default()
            }),
        };
        raw.write_capture_with(&capture("sigint"), &extra).unwrap();
        raw.write_capture(&capture("sigterm")).unwrap();
        raw.write_verdict(&Verdict {
            probe: "PC-10".into(),
            status: Status::NeedsHuman,
            summary: "s".into(),
            evidence: Vec::new(),
        })
        .unwrap();
        assert!(
            raw.write_capture(&capture("sigint")).is_err(),
            "variant dirs are new"
        );

        let run = read_run(&raw.path).unwrap();
        assert_eq!(run.probe, "PC-10");
        assert_eq!(
            run.captures
                .iter()
                .map(|c| c.variant.as_str())
                .collect::<Vec<_>>(),
            ["sigint", "sigterm"]
        );
        assert_eq!(run.captures[0], capture("sigint"));
        assert_eq!(run.variant("sigterm"), Some(&capture("sigterm")));

        for entry in walkdir::WalkDir::new(&raw.path).into_iter().flatten() {
            let mode = entry.metadata().unwrap().permissions().mode() & 0o777;
            let want = if entry.file_type().is_dir() {
                0o700
            } else {
                0o600
            };
            assert_eq!(mode, want, "{}", entry.path().display());
        }
        let sigint = raw.path.join("sigint");
        for name in [
            files::ARGV,
            files::ENV,
            files::STDIN,
            files::STDOUT,
            files::STDERR,
            files::EXIT,
            files::SERVER,
            files::CANARIES,
            files::META,
        ] {
            assert!(sigint.join(name).is_file(), "{name}");
        }
        assert!(sigint.join("turn-files/mcp.json").is_file());
        let env = fs::read_to_string(sigint.join(files::ENV)).unwrap();
        assert!(
            !env.contains("someone"),
            "the login name is not kept: {env}"
        );
        let canaries = fs::read_to_string(sigint.join(files::CANARIES)).unwrap();
        assert!(canaries.contains("[[skipped]]"), "{canaries}");
        for meta in [
            raw.path.join(files::META),
            sigint.join("turn-files/meta.toml"),
        ] {
            assert!(meta.is_file(), "{}", meta.display());
        }
        let meta = fs::read_to_string(sigint.join(files::META)).unwrap();
        for key in [
            "probe = \"PC-10\"",
            "cli = \"claude\"",
            "cli_version = \"2.1.332\"",
            "captured_on = \"2026-11-30\"",
            "recipe_sha256 = ",
            "synthetic = false",
            "source = \"\"",
            "scrub_version = 1",
        ] {
            assert!(meta.contains(key), "{key} in {meta}");
        }
        assert!(
            fs::read_to_string(sigint.join(files::EXIT))
                .unwrap()
                .contains("n1")
        );
        assert!(raw.path.join(files::VERDICT).is_file());

        let latest = latest_raw_dir(&root, "PC-10").unwrap().unwrap();
        assert_eq!(latest, raw.path);
        RawDir::create(&root, "PC-10", "20261201T000000Z").unwrap();
        assert!(
            latest_raw_dir(&root, "PC-10")
                .unwrap()
                .unwrap()
                .ends_with("20261201T000000Z")
        );
        assert_eq!(latest_raw_dir(&root, "PC-1").unwrap(), None);
        let empty = read_run(&latest_raw_dir(&root, "PC-10").unwrap().unwrap()).unwrap();
        assert_eq!((empty.probe.as_str(), empty.captures.len()), ("PC-10", 0));
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn names_that_would_escape_the_raw_dir_are_refused() {
        let root = scratch("names");
        assert!(RawDir::create(&root, "../x", "t").is_err());
        let raw = RawDir::create(&root, "PC-1", "t").unwrap();
        assert!(raw.write_capture(&capture("../x")).is_err());
        assert!(raw.write_capture(&capture(files::WITNESS)).is_err());
        let extra = VariantExtra {
            turn_files: vec![("../mcp.json".into(), String::new())],
            ..VariantExtra::default()
        };
        assert!(raw.write_capture_with(&capture("main"), &extra).is_err());
        let _ = fs::remove_dir_all(&root);
    }
}
