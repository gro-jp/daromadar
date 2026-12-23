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
//! Every directory is 0700 and every file 0600. Nothing below `raw/` is written to or read from through a symlink.
//! `exit.toml` also carries what the run was made with ([`RunSource`]: other probes read only runs of their own CLI
//! binary and data directory), the variant name, its run
//! order (`order`), the recipe, the raw `--version` output, the turn directory, `timed_out` and the
//! runner's `notes` (what it decided and why: "no system/init within 60 s; prompt written anyway",
//! a stdin write that failed); [`read_run`] rebuilds a [`Capture`] from these files.
//!
//! A turn has been paid for when its capture is written, so one file that cannot be written does not keep the
//! others from being written ([`RawDir::write_capture_with`]), and when stdout, stderr or `exit.toml` is among
//! them, the runner writes the whole capture to `<data>/run/<run_id>/capture/` instead ([`RawDir::holds`]).
//! `exit.toml` is the last one: a variant directory without it is not a capture. Its key `incomplete` lists
//! what is missing from the record (a file, the server-log slice, the end of a turn that the runner had to
//! stop); other probes do not read such a capture ([`raw_dirs`] and the runner's choice of a run).
//!
//! The probe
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
//!   (`sysctl -n kern.boottime`, `ps -o lstart= -p <pid>`, `ps -o comm= -p <pid>` on macOS), or on Linux
//!   one `{"record":"file","path","content"}` / `{"record":"link","path","target"}` per `/proc` read and then
//!   the two `ps` commands with `"env":{"LC_ALL":"C","TZ":"UTC"}` (spec 11 decision 59);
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
use crate::probes::guard::{self, Access};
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
    /// First `control_response` line: an answer to the `initialize` request (PC-2's rerun, P-CL-20).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub control_response_ms: Option<u64>,
    /// Whether the first `control_response` came before the prompt was written (P-CL-20). Recorded as it
    /// happens, like `init_before_prompt`. `None` = no `control_response`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub control_response_before_prompt: Option<bool>,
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
    /// Whether a turn that had to be watched after `system/init` was (PM-2): for the whole time, with stdin and
    /// stdout open and the child running. `None` = no watch was due, or none began (no prompt).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub watch_complete: Option<bool>,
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
    /// What is missing from this record and why: the runner had to stop the CLI, or could not read or
    /// write a part. Empty = the record is whole, whatever the CLI did.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub incomplete: Vec<String>,
    /// What the run was made with. Another probe reads only the runs of its own binary and data directory.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<RunSource>,
}

/// What a run was made with.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RunSource {
    /// The data directory, symlinks resolved: it holds the profile and the turn directories.
    pub data_dir: PathBuf,
    /// SHA-256 of the CLI binary (lowercase hex); `None` when it could not be read.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cli_sha256: Option<String>,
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

    /// The variant `main`, else the first capture: the one that holds the session of a probe.
    pub fn main(&self) -> Option<&Capture> {
        self.variant("main").or_else(|| self.captures.first())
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
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    incomplete: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    spawned_at_ms: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    exit: Option<ExitInfo>,
    #[serde(default)]
    timings: Timings,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    source: Option<RunSource>,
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

/// Refuses a variant name that is not the name of one directory inside the raw directory.
///
/// # Errors
///
/// Fails with the name.
pub fn check_variant_name(name: &str) -> anyhow::Result<()> {
    if name.is_empty() || name.contains('/') || name.starts_with('.') || name == files::WITNESS {
        bail!("raw capture: bad variant name {name:?}");
    }
    Ok(())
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

/// Refuses a symlink in `rel` below the raw root.
fn refuse_symlinks(raw: &Path, rel: &Path) -> anyhow::Result<()> {
    guard::refuse_symlinks_below(raw, rel).context("raw capture")
}

/// The text of a file of a capture, which is never read through a symlink.
fn read_own(path: &Path) -> std::io::Result<String> {
    use std::io::Read as _;
    let mut text = String::new();
    guard::open_own(path, Access::Read)?.read_to_string(&mut text)?;
    Ok(text)
}

/// One probe run's raw directory.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RawDir {
    /// `target/probes/raw/<id>/<timestamp>/`.
    pub path: PathBuf,
}

impl RawDir {
    /// Creates `<root>/target/probes/raw/<id>/<timestamp>/` (must not exist). `target/` may be on another disk,
    /// but nothing below `target/probes/raw/` may be a symlink: it would lead the captures, and the files that the
    /// canary hooks touch, somewhere else.
    ///
    /// # Errors
    ///
    /// Fails when it exists, cannot be created, or is behind a symlink.
    pub fn create(root: &Path, probe: &str, timestamp: &str) -> anyhow::Result<Self> {
        if probe.is_empty() || !probe.chars().all(|c| c.is_ascii_alphanumeric() || c == '-') {
            bail!("raw capture: bad probe id {probe:?}");
        }
        let raw = root.join(RAW_ROOT);
        let rel = Path::new(probe).join(timestamp);
        refuse_symlinks(&raw, &rel)?;
        let path = raw.join(&rel);
        create_private_dir(&path)?;
        refuse_symlinks(&raw, &rel)?;
        Ok(Self { path })
    }

    /// The canary witness directory of this run.
    pub fn witness_dir(&self) -> PathBuf {
        self.path.join(files::WITNESS)
    }

    /// Whether `<variant>/` holds what only that run knows, whole: stdout, stderr and `exit.toml`.
    pub fn holds(&self, capture: &Capture) -> bool {
        let dir = self.path.join(&capture.variant);
        let has = |name: &str, size: usize| {
            fs::symlink_metadata(dir.join(name))
                .is_ok_and(|m| m.is_file() && m.len() == size as u64)
        };
        // `exit.toml` is written last, and in one piece with a size that is not known here.
        let exit = read_own(&dir.join(files::EXIT))
            .ok()
            .and_then(|text| toml::from_str::<ExitFile>(&text).ok())
            .is_some_and(|exit| exit.variant == capture.variant);
        exit && has(files::STDOUT, jsonl(&capture.stdout).len())
            && has(files::STDERR, capture.stderr.len())
    }

    /// Creates `<variant>/` before the CLI is started: a place that cannot be written is found out
    /// before a turn is paid for.
    ///
    /// # Errors
    ///
    /// Fails when the name is bad, or when the directory exists or cannot be created.
    pub fn create_variant(&self, variant: &str) -> anyhow::Result<()> {
        check_variant_name(variant)?;
        create_private_dir(&self.path.join(variant))
    }

    /// Writes one capture into `<variant>/` (module layout).
    ///
    /// # Errors
    ///
    /// As [`RawDir::write_capture_with`].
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
    /// `meta.toml` values). The directory is created if it is missing (again: `cargo clean` may have
    /// removed it while the CLI ran).
    ///
    /// # Errors
    ///
    /// Fails when the name is bad or the directory cannot be created. Fails, after every other file was
    /// written, when a file exists or cannot be written; `exit.toml` then says which under `incomplete`.
    pub fn write_capture_with(
        &self,
        capture: &Capture,
        extra: &VariantExtra,
    ) -> anyhow::Result<()> {
        check_variant_name(&capture.variant)?;
        let dir = self.path.join(&capture.variant);
        // `symlink_metadata`: a symlink in its place is not the directory that was created.
        if !fs::symlink_metadata(&dir).is_ok_and(|meta| meta.is_dir()) {
            create_private_dir(&dir)?;
        }
        let order = match variant_dirs(&self.path) {
            Ok(dirs) => u32::try_from(dirs.len()).unwrap_or(u32::MAX),
            Err(_) => u32::MAX,
        };
        let mut lost: Vec<String> = Vec::new();
        let mut write = |path: PathBuf, text: anyhow::Result<String>| {
            let written = text
                .with_context(|| format!("encoding {}", path.display()))
                .and_then(|text| write_private_file(&path, text.as_bytes()));
            if let Err(err) = written {
                lost.push(format!("{err:#}"));
            }
        };
        // What only this run knows comes first.
        write(dir.join(files::STDOUT), Ok(jsonl(&capture.stdout)));
        write(dir.join(files::STDERR), Ok(capture.stderr.clone()));
        write(dir.join(files::STDIN), Ok(jsonl(&capture.stdin)));
        write(dir.join(files::SERVER), server_lines(&capture.server_log));
        write(dir.join(files::ARGV), json_text(&capture.argv));
        write(dir.join(files::ENV), json_text(&recorded_env(&extra.env)));
        write(dir.join(files::CANARIES), canaries_text(capture, extra));
        let meta = || meta_text(capture, extra);
        write(dir.join(files::META), meta());
        if !extra.turn_files.is_empty() {
            let turn = dir.join(files::TURN_FILES);
            if let Err(err) = create_private_dir(&turn) {
                // The copies cannot be written either, and each of them is missing.
                write(turn.clone(), Err(err));
            } else {
                for (name, contents) in &extra.turn_files {
                    let bad = name.contains('/') || name.starts_with('.') || name.is_empty();
                    let text = if bad {
                        Err(anyhow::anyhow!("bad turn-file name {name:?}"))
                    } else {
                        Ok(contents.clone())
                    };
                    write(turn.join(name), text);
                }
                write(turn.join(files::META), meta());
            }
        }
        let run_meta = self.path.join(files::META);
        if !run_meta.exists() {
            write(run_meta, meta());
        }
        let exit = ExitFile {
            order,
            variant: capture.variant.clone(),
            recipe: capture.recipe.clone(),
            cli_version: capture.cli_version.clone(),
            turn_dir: capture.turn_dir.clone(),
            timed_out: capture.timed_out,
            notes: extra.notes.clone(),
            incomplete: capture.incomplete.iter().chain(&lost).cloned().collect(),
            spawned_at_ms: capture.spawned_at_ms,
            exit: capture.exit,
            timings: capture.timings,
            source: capture.source.clone(),
            signals: capture.signals.clone(),
        };
        let exit = toml::to_string(&exit)
            .context("exit.toml")
            .and_then(|text| write_private_file(&dir.join(files::EXIT), text.as_bytes()));
        if let Err(err) = exit {
            lost.push(format!("{err:#}"));
        }
        if lost.is_empty() {
            Ok(())
        } else {
            bail!("raw capture: {}", lost.join("; "))
        }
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

fn json_text(value: &impl Serialize) -> anyhow::Result<String> {
    Ok(serde_json::to_string_pretty(value)?)
}

/// `server.jsonl`.
fn server_lines(entries: &[LogEntry]) -> anyhow::Result<String> {
    let lines: Result<Vec<String>, _> = entries.iter().map(serde_json::to_string).collect();
    Ok(jsonl(lines?))
}

/// `canaries.toml`.
fn canaries_text(capture: &Capture, extra: &VariantExtra) -> anyhow::Result<String> {
    let file = CanariesFile {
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
    Ok(toml::to_string(&file)?)
}

/// `meta.toml`.
fn meta_text(capture: &Capture, extra: &VariantExtra) -> anyhow::Result<String> {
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
    Ok(toml::to_string(&meta)?)
}

/// The variant directories of a raw directory (those holding an `exit.toml`).
fn variant_dirs(raw_dir: &Path) -> anyhow::Result<Vec<PathBuf>> {
    let mut out = Vec::new();
    let entries =
        fs::read_dir(raw_dir).with_context(|| format!("listing {}", raw_dir.display()))?;
    for entry in entries {
        let entry = entry.with_context(|| format!("listing {}", raw_dir.display()))?;
        let path = entry.path();
        // Neither follows a symlink.
        let is_dir = entry.file_type().is_ok_and(|kind| kind.is_dir());
        let exit = fs::symlink_metadata(path.join(files::EXIT));
        if is_dir && exit.is_ok_and(|meta| meta.is_file()) {
            out.push(path);
        }
    }
    Ok(out)
}

/// Reads one variant directory back.
fn read_capture(dir: &Path) -> anyhow::Result<(u32, Capture)> {
    let read = |name: &str| -> anyhow::Result<String> {
        let path = dir.join(name);
        read_own(&path).with_context(|| format!("reading {}", path.display()))
    };
    let read_or_empty = |name: &str| -> anyhow::Result<String> {
        match read_own(&dir.join(name)) {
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
            incomplete: exit.incomplete,
            source: exit.source,
        },
    ))
}

/// Reads a probe run back from its raw directory (for the derived probes, which evaluate captures
/// of earlier runs: PM-1 reads PC-1's server log). Nothing is read through a symlink.
///
/// # Errors
///
/// Fails when the directory does not hold a readable run, or is a symlink or below one.
pub fn read_run(raw_dir: &Path) -> anyhow::Result<ProbeRun> {
    let above = raw_dir.parent().unwrap_or(raw_dir);
    let real = |dir: &Path| fs::symlink_metadata(dir).is_ok_and(|meta| meta.is_dir());
    if !real(raw_dir) || !real(above) {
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

/// Every `target/probes/raw/<id>/<timestamp>/` of a probe, newest first (timestamps sort lexically),
/// whatever is in it: a run that failed may have left an empty one.
///
/// # Errors
///
/// Fails when the directory cannot be listed or is a symlink; a probe that never ran has none.
pub fn raw_dirs(root: &Path, probe: &str) -> anyhow::Result<Vec<PathBuf>> {
    let raw = root.join(RAW_ROOT);
    refuse_symlinks(&raw, Path::new(probe))?;
    let dir = raw.join(probe);
    let entries = match fs::read_dir(&dir) {
        Ok(entries) => entries,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(err) => return Err(err).with_context(|| format!("listing {}", dir.display())),
    };
    let mut names: Vec<String> = Vec::new();
    for entry in entries {
        let entry = entry.with_context(|| format!("listing {}", dir.display()))?;
        let name = entry.file_name().to_string_lossy().into_owned();
        let looks_like_label = !name.is_empty()
            && name
                .chars()
                .all(|c| c.is_ascii_digit() || c == 'T' || c == 'Z' || c == '-');
        if looks_like_label && entry.file_type().is_ok_and(|kind| kind.is_dir()) {
            names.push(name);
        }
    }
    names.sort_unstable_by(|a, b| b.cmp(a));
    Ok(names.into_iter().map(|name| dir.join(name)).collect())
}

/// The newest of [`raw_dirs`].
///
/// # Errors
///
/// As [`raw_dirs`]; `Ok(None)` when the probe never ran.
pub fn latest_raw_dir(root: &Path, probe: &str) -> anyhow::Result<Option<PathBuf>> {
    Ok(raw_dirs(root, probe)?.into_iter().next())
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
            incomplete: Vec::new(),
            source: None,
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
        ] {
            assert!(meta.contains(key), "{key} in {meta}");
        }
        let version = format!("scrub_version = {}", crate::fixtures::scrub::SCRUB_VERSION);
        assert!(meta.contains(&version), "{version} in {meta}");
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
    fn raw_dirs_are_listed_newest_first_and_only_timestamps_count() {
        let root = scratch("order");
        assert!(raw_dirs(&root, "PC-1").unwrap().is_empty());
        for label in ["20261201T000000Z", "20261130T120000Z", "20261202T000000Z"] {
            RawDir::create(&root, "PC-1", label).unwrap();
        }
        let dir = root.join(RAW_ROOT).join("PC-1");
        fs::create_dir(dir.join("notes")).unwrap();
        fs::write(dir.join("20261231T000000Z"), "a file").unwrap();
        let names: Vec<String> = raw_dirs(&root, "PC-1")
            .unwrap()
            .iter()
            .map(|p| p.file_name().unwrap().to_string_lossy().into_owned())
            .collect();
        assert_eq!(
            names,
            ["20261202T000000Z", "20261201T000000Z", "20261130T120000Z"]
        );
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn a_file_in_the_way_costs_only_itself_and_the_capture_says_so() {
        let root = scratch("in-the-way");
        let raw = RawDir::create(&root, "PC-10", "20261130T120000Z").unwrap();
        raw.create_variant("sigint").unwrap();
        assert!(raw.create_variant("sigint").is_err(), "it is new");
        assert!(raw.create_variant("../x").is_err());
        let dir = raw.path.join("sigint");
        fs::write(dir.join(files::SERVER), "").unwrap();
        let err = raw.write_capture(&capture("sigint")).unwrap_err();
        assert!(format!("{err:#}").contains(files::SERVER), "{err:#}");
        let run = read_run(&raw.path).unwrap();
        let read = &run.captures[0];
        assert_eq!(read.stdout, capture("sigint").stdout);
        assert_eq!(read.exit, capture("sigint").exit);
        assert_eq!(read.incomplete.len(), 1);
        assert!(read.incomplete[0].contains(files::SERVER));
        // What was missing from the record before it was written is in it too.
        let mut cut = capture("sigterm");
        cut.incomplete = vec!["the end of the turn".into()];
        raw.write_capture(&cut).unwrap();
        assert_eq!(read_run(&raw.path).unwrap().captures[1], cut);
        // A symlink in the place of the directory is not followed.
        let elsewhere = root.join("elsewhere");
        fs::create_dir(&elsewhere).unwrap();
        std::os::unix::fs::symlink(&elsewhere, raw.path.join("main")).unwrap();
        assert!(raw.write_capture(&capture("main")).is_err());
        assert_eq!(fs::read_dir(&elsewhere).unwrap().count(), 0);
        // Without `exit.toml` a directory is no capture.
        fs::remove_file(dir.join(files::EXIT)).unwrap();
        let left = read_run(&raw.path).unwrap();
        assert_eq!(left.captures.len(), 1);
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
