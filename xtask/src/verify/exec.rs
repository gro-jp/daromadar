//! Running external programs, shared by every xtask module this file's owner wrote (`verify`,
//! `coverage`, `test_budget`, `it`, `tools`, `ci_images`).
//!
//! Commands are plain data ([`Cmd`]) handed to an [`Exec`] implementation. Production code uses
//! [`SystemExec`], which spawns real processes; unit tests use a fake that records the commands and
//! returns scripted results, so the command plans are tested without running cargo, psql or rustup.
//!
//! The environment is handled the same way. Rust 2024 makes `std::env::set_var` unsafe and the
//! workspace forbids unsafe code, so a value loaded at run time (for example from `.config/it.env`
//! by `verify --full`) can never be put into this process's environment. Instead it travels as an
//! [`EnvView`] overlay: [`SystemExec`] adds it to every child process, and in-process steps read their
//! variables through the same view.

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::fmt;
use std::io;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use anyhow::Context as _;

/// The repository root: the parent of the `xtask/` directory this crate was compiled from.
///
/// Every path xtask reads or writes (`target/coverage/`, `.config/it.env`,
/// `xtask/coverage-ratchet.toml`, …) is resolved against it, so `cargo xtask` behaves the same from
/// any working directory inside the repository.
pub fn workspace_root() -> PathBuf {
    let manifest_dir = Path::new(env!("CARGO_MANIFEST_DIR"));
    manifest_dir
        .parent()
        .map_or_else(|| manifest_dir.to_path_buf(), Path::to_path_buf)
}

/// One external command: program, arguments, extra environment and working directory.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Cmd {
    /// The program to run, looked up on `PATH` (for example `cargo` or `psql`).
    pub program: String,
    /// The arguments, without the program name.
    pub args: Vec<String>,
    /// Extra environment variables for this command only, added after the [`EnvView`] overlay.
    pub env: Vec<(String, String)>,
    /// Names of environment variables whose values must never be printed (passwords). They are
    /// shown as `NAME=***` by [`Cmd::display`].
    pub secret_env: Vec<String>,
    /// Environment variables removed from the child (after the [`EnvView`] overlay and before
    /// [`Cmd::env`]), for example a crash-point switch the parent may carry.
    pub env_remove: Vec<String>,
    /// Working directory; `None` runs in the workspace root.
    pub cwd: Option<PathBuf>,
}

impl Cmd {
    /// A command running `program` with no arguments in the workspace root.
    pub fn new(program: impl Into<String>) -> Self {
        Self {
            program: program.into(),
            args: Vec::new(),
            env: Vec::new(),
            secret_env: Vec::new(),
            env_remove: Vec::new(),
            cwd: None,
        }
    }

    /// A `cargo` command with the given arguments.
    pub fn cargo<I, S>(args: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        Self::new("cargo").args(args)
    }

    /// Appends one argument.
    #[must_use]
    pub fn arg(mut self, arg: impl Into<String>) -> Self {
        self.args.push(arg.into());
        self
    }

    /// Appends several arguments.
    #[must_use]
    pub fn args<I, S>(mut self, args: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        self.args.extend(args.into_iter().map(Into::into));
        self
    }

    /// Sets one environment variable for this command.
    #[must_use]
    pub fn env(mut self, key: impl Into<String>, value: impl Into<String>) -> Self {
        self.env.push((key.into(), value.into()));
        self
    }

    /// Sets one environment variable whose value is a secret: it reaches the child process but is
    /// never printed.
    #[must_use]
    pub fn secret_env(mut self, key: impl Into<String>, value: impl Into<String>) -> Self {
        let key = key.into();
        self.secret_env.push(key.clone());
        self.env.push((key, value.into()));
        self
    }

    /// Removes one environment variable from the child's environment, whatever the parent or the
    /// [`EnvView`] overlay holds.
    #[must_use]
    pub fn env_remove(mut self, key: impl Into<String>) -> Self {
        self.env_remove.push(key.into());
        self
    }

    /// Runs the command in `dir` instead of the workspace root.
    #[must_use]
    pub fn current_dir(mut self, dir: impl Into<PathBuf>) -> Self {
        self.cwd = Some(dir.into());
        self
    }

    /// The command as a person would type it, with secret variables masked, for logs and summaries.
    pub fn display(&self) -> String {
        let mut parts: Vec<String> = self
            .env
            .iter()
            .map(|(key, value)| {
                if self.secret_env.contains(key) {
                    format!("{key}=***")
                } else {
                    format!("{key}={}", shell_word(value))
                }
            })
            .collect();
        parts.push(shell_word(&self.program));
        parts.extend(self.args.iter().map(|arg| shell_word(arg)));
        parts.join(" ")
    }
}

impl fmt::Display for Cmd {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.display())
    }
}

/// Quotes a word for display when it contains characters a shell would treat specially.
fn shell_word(word: &str) -> String {
    let plain = !word.is_empty()
        && word.chars().all(|c| {
            c.is_ascii_alphanumeric()
                || matches!(c, '-' | '_' | '.' | '/' | ':' | '=' | '+' | ',' | '@')
        });
    if plain {
        word.to_owned()
    } else {
        format!("'{}'", word.replace('\'', r"'\''"))
    }
}

/// How a finished command ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Status {
    /// The exit code; `None` when the process was killed by a signal.
    pub code: Option<i32>,
}

impl Status {
    /// A status with the given exit code.
    pub const fn code(code: i32) -> Self {
        Self { code: Some(code) }
    }

    /// True for exit code 0.
    pub const fn success(self) -> bool {
        matches!(self.code, Some(0))
    }
}

impl fmt::Display for Status {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.code {
            Some(code) => write!(f, "exit status {code}"),
            None => f.write_str("terminated by a signal"),
        }
    }
}

/// The captured result of [`Exec::output`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Output {
    /// How the command ended.
    pub status: Status,
    /// Standard output, decoded lossily as UTF-8.
    pub stdout: String,
    /// Standard error, decoded lossily as UTF-8.
    pub stderr: String,
}

/// Why a command could not be started.
#[derive(Debug)]
pub enum SpawnError {
    /// The program is not on `PATH`.
    NotFound {
        /// The program that was looked up.
        program: String,
    },
    /// Any other start failure (permissions, bad working directory, …).
    Io {
        /// The program that failed to start.
        program: String,
        /// The underlying error.
        source: io::Error,
    },
}

impl fmt::Display for SpawnError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotFound { program } => write!(f, "`{program}` was not found on PATH"),
            Self::Io { program, source } => write!(f, "could not start `{program}`: {source}"),
        }
    }
}

impl std::error::Error for SpawnError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::NotFound { .. } => None,
            Self::Io { source, .. } => Some(source),
        }
    }
}

/// Runs [`Cmd`]s. Implemented by [`SystemExec`] and by test fakes.
pub trait Exec {
    /// Runs the command with inherited standard streams (the user sees its output live) and
    /// returns how it ended.
    ///
    /// # Errors
    ///
    /// [`SpawnError`] when the command cannot be started.
    fn status(&mut self, cmd: &Cmd) -> Result<Status, SpawnError>;

    /// Runs the command with captured standard output and error.
    ///
    /// # Errors
    ///
    /// [`SpawnError`] when the command cannot be started.
    fn output(&mut self, cmd: &Cmd) -> Result<Output, SpawnError>;
}

/// Runs `cmd` and fails unless it exits 0, naming the command in the error.
///
/// # Errors
///
/// When the command cannot be started or exits non-zero.
pub fn run_checked(exec: &mut dyn Exec, cmd: &Cmd) -> anyhow::Result<()> {
    let status = exec
        .status(cmd)
        .with_context(|| format!("running `{}`", cmd.display()))?;
    if status.success() {
        Ok(())
    } else {
        anyhow::bail!("`{}` failed ({status})", cmd.display())
    }
}

/// The environment as xtask sees it: the process environment plus an overlay of values loaded at
/// run time (see the module documentation for why the overlay is not written into the process).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct EnvView {
    overlay: BTreeMap<String, String>,
    /// When true, the process environment is not consulted (unit tests).
    isolated: bool,
}

impl EnvView {
    /// The process environment with no overlay.
    pub fn process() -> Self {
        Self::default()
    }

    /// The process environment with `overlay` on top (an overlay value wins).
    pub fn with_overlay(overlay: BTreeMap<String, String>) -> Self {
        Self {
            overlay,
            isolated: false,
        }
    }

    /// Only the given values; the process environment is ignored. For unit tests.
    pub fn isolated<I, K, V>(values: I) -> Self
    where
        I: IntoIterator<Item = (K, V)>,
        K: Into<String>,
        V: Into<String>,
    {
        Self {
            overlay: values
                .into_iter()
                .map(|(k, v)| (k.into(), v.into()))
                .collect(),
            isolated: true,
        }
    }

    /// The value of `key`, treating an empty value as unset.
    pub fn get(&self, key: &str) -> Option<String> {
        let value = match self.overlay.get(key) {
            Some(value) => Some(value.clone()),
            None if self.isolated => None,
            None => std::env::var(key).ok(),
        };
        value.filter(|v| !v.is_empty())
    }

    /// True when `key` is set to exactly `1` (the convention of `DAROMADAR_IT_REQUIRED` and friends).
    pub fn flag(&self, key: &str) -> bool {
        self.get(key).as_deref() == Some("1")
    }

    /// The overlay values, which [`SystemExec`] adds to every child process.
    pub fn overlay(&self) -> &BTreeMap<String, String> {
        &self.overlay
    }
}

/// The real [`Exec`]: spawns processes, adding the [`EnvView`] overlay to each child's environment.
#[derive(Debug, Clone, Default)]
pub struct SystemExec {
    overlay: BTreeMap<String, String>,
}

impl SystemExec {
    /// An executor whose children get exactly the process environment.
    pub fn new() -> Self {
        Self::default()
    }

    /// An executor whose children also get the overlay of `env`.
    pub fn with_env(env: &EnvView) -> Self {
        Self {
            overlay: env.overlay().clone(),
        }
    }

    fn command(&self, cmd: &Cmd) -> Command {
        let mut command = Command::new(&cmd.program);
        command.args(&cmd.args);
        command.envs(&self.overlay);
        for key in &cmd.env_remove {
            command.env_remove(key);
        }
        command.envs(cmd.env.iter().map(|(k, v)| (k, v)));
        let dir = cmd.cwd.clone().unwrap_or_else(workspace_root);
        command.current_dir(dir);
        command
    }
}

fn spawn_error(program: &str, err: io::Error) -> SpawnError {
    if err.kind() == io::ErrorKind::NotFound {
        SpawnError::NotFound {
            program: program.to_owned(),
        }
    } else {
        SpawnError::Io {
            program: program.to_owned(),
            source: err,
        }
    }
}

impl Exec for SystemExec {
    fn status(&mut self, cmd: &Cmd) -> Result<Status, SpawnError> {
        let status = self
            .command(cmd)
            .stdin(Stdio::inherit())
            .status()
            .map_err(|e| spawn_error(&cmd.program, e))?;
        Ok(Status {
            code: status.code(),
        })
    }

    fn output(&mut self, cmd: &Cmd) -> Result<Output, SpawnError> {
        let output = self
            .command(cmd)
            .stdin(Stdio::null())
            .output()
            .map_err(|e| spawn_error(&cmd.program, e))?;
        Ok(Output {
            status: Status {
                code: output.status.code(),
            },
            stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
            stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
        })
    }
}

/// Parses a dotenv-style file (`.config/it.env`): `KEY=VALUE` lines, `#` comments, blank lines, an
/// optional `export ` prefix, and values optionally wrapped in single or double quotes.
///
/// # Errors
///
/// A line that is not blank, not a comment and has no `=` or an invalid key, naming the line.
pub fn parse_env_file(text: &str) -> anyhow::Result<BTreeMap<String, String>> {
    let mut values = BTreeMap::new();
    for (index, raw) in text.lines().enumerate() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let line = line.strip_prefix("export ").map_or(line, str::trim_start);
        let Some((key, value)) = line.split_once('=') else {
            anyhow::bail!("line {}: expected KEY=VALUE", index + 1);
        };
        let key = key.trim();
        let key_ok = !key.is_empty()
            && key.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
            && !key.starts_with(|c: char| c.is_ascii_digit());
        if !key_ok {
            anyhow::bail!("line {}: `{key}` is not a valid variable name", index + 1);
        }
        let value = value.trim();
        let value = ['"', '\'']
            .iter()
            .find_map(|q| {
                value
                    .strip_prefix(*q)
                    .and_then(|rest| rest.strip_suffix(*q))
            })
            .unwrap_or(value);
        values.insert(key.to_owned(), value.to_owned());
    }
    Ok(values)
}

/// Converts a list of strings to `OsString`s (for `clap` parsing of in-process xtask steps).
pub(crate) fn os_args(args: &[String]) -> Vec<OsString> {
    std::iter::once(OsString::from("xtask"))
        .chain(args.iter().map(OsString::from))
        .collect()
}

/// A fresh, empty directory under the system temp dir for one unit test, unique per process and
/// call. The caller removes it when done.
#[cfg(test)]
pub(crate) fn scratch_dir(name: &str) -> PathBuf {
    use std::sync::atomic::{AtomicUsize, Ordering};
    static COUNTER: AtomicUsize = AtomicUsize::new(0);
    let n = COUNTER.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!("xtask-{name}-{}-{n}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("create scratch dir");
    dir
}

#[cfg(test)]
pub(crate) mod fake {
    //! A scripted [`Exec`] for unit tests.

    use std::collections::VecDeque;

    use super::*;

    /// One scripted reply.
    #[derive(Debug, Clone)]
    pub(crate) enum Reply {
        /// The command ran and produced this output.
        Ran(Output),
        /// The program was not found.
        NotFound,
    }

    /// Records every command and answers from a queue of replies; when the queue is empty, every
    /// command succeeds with empty output.
    #[derive(Debug, Default)]
    pub(crate) struct FakeExec {
        pub(crate) seen: Vec<Cmd>,
        pub(crate) replies: VecDeque<Reply>,
    }

    impl FakeExec {
        pub(crate) fn new() -> Self {
            Self::default()
        }

        /// Queues a reply with the given exit code and output.
        pub(crate) fn reply(&mut self, code: i32, stdout: &str, stderr: &str) -> &mut Self {
            self.replies.push_back(Reply::Ran(Output {
                status: Status::code(code),
                stdout: stdout.to_owned(),
                stderr: stderr.to_owned(),
            }));
            self
        }

        /// Queues a "program not found" reply.
        pub(crate) fn not_found(&mut self) -> &mut Self {
            self.replies.push_back(Reply::NotFound);
            self
        }

        /// The commands seen so far, as display strings.
        pub(crate) fn lines(&self) -> Vec<String> {
            self.seen.iter().map(Cmd::display).collect()
        }

        fn next(&mut self, cmd: &Cmd) -> Result<Output, SpawnError> {
            self.seen.push(cmd.clone());
            match self.replies.pop_front() {
                None => Ok(Output {
                    status: Status::code(0),
                    stdout: String::new(),
                    stderr: String::new(),
                }),
                Some(Reply::Ran(output)) => Ok(output),
                Some(Reply::NotFound) => Err(SpawnError::NotFound {
                    program: cmd.program.clone(),
                }),
            }
        }
    }

    impl Exec for FakeExec {
        fn status(&mut self, cmd: &Cmd) -> Result<Status, SpawnError> {
            self.next(cmd).map(|o| o.status)
        }

        fn output(&mut self, cmd: &Cmd) -> Result<Output, SpawnError> {
            self.next(cmd)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::fake::FakeExec;
    use super::*;

    #[test]
    fn display_quotes_special_words_and_masks_secrets() {
        let cmd = Cmd::new("psql")
            .args(["-c", "SELECT 1"])
            .env("PGCONNECT_TIMEOUT", "10")
            .secret_env("PGPASSWORD", "hunter2");
        let shown = cmd.display();
        assert_eq!(
            shown,
            "PGCONNECT_TIMEOUT=10 PGPASSWORD=*** psql -c 'SELECT 1'"
        );
        assert!(!shown.contains("hunter2"));
        assert_eq!(cmd.to_string(), shown);
    }

    #[test]
    fn display_escapes_single_quotes() {
        let cmd = Cmd::new("echo").arg("it's");
        assert_eq!(cmd.display(), r"echo 'it'\''s'");
        assert_eq!(Cmd::new("echo").arg("").display(), "echo ''");
    }

    #[test]
    fn status_success_only_for_zero() {
        assert!(Status::code(0).success());
        assert!(!Status::code(1).success());
        assert!(!Status { code: None }.success());
        assert_eq!(Status::code(4).to_string(), "exit status 4");
        assert_eq!(Status { code: None }.to_string(), "terminated by a signal");
    }

    #[test]
    fn run_checked_reports_the_failing_command() {
        let mut exec = FakeExec::new();
        exec.reply(3, "", "");
        let err = run_checked(&mut exec, &Cmd::cargo(["deny", "check"])).unwrap_err();
        assert_eq!(err.to_string(), "`cargo deny check` failed (exit status 3)");
        let mut exec = FakeExec::new();
        exec.not_found();
        let err = run_checked(&mut exec, &Cmd::new("nope")).unwrap_err();
        assert!(format!("{err:#}").contains("`nope` was not found on PATH"));
        assert!(run_checked(&mut FakeExec::new(), &Cmd::new("true")).is_ok());
    }

    #[test]
    fn env_view_overlay_wins_and_empty_is_unset() {
        let env = EnvView::isolated([("A", "1"), ("B", ""), ("C", "x")]);
        assert!(env.flag("A"));
        assert_eq!(env.get("B"), None);
        assert_eq!(env.get("C").as_deref(), Some("x"));
        assert!(!env.flag("C"));
        assert_eq!(env.get("MISSING"), None);
        assert_eq!(env.overlay().len(), 3);
    }

    #[test]
    fn env_file_parsing() {
        let text = "# local services\n\nDAROMADAR_IT_PG_URL=postgres://u@127.0.0.1/postgres\n\
                    export DAROMADAR_IT_KEEP = 1\nQUOTED=\"a b\"\nSINGLE='c'\n";
        let values = parse_env_file(text).unwrap();
        assert_eq!(
            values["DAROMADAR_IT_PG_URL"],
            "postgres://u@127.0.0.1/postgres"
        );
        assert_eq!(values["DAROMADAR_IT_KEEP"], "1");
        assert_eq!(values["QUOTED"], "a b");
        assert_eq!(values["SINGLE"], "c");
        assert!(parse_env_file("NO_EQUALS\n").is_err());
        assert!(parse_env_file("1BAD=x\n").is_err());
        assert!(parse_env_file("BAD-KEY=x\n").is_err());
    }

    #[test]
    fn workspace_root_holds_the_workspace_manifest() {
        assert!(workspace_root().join("Cargo.toml").is_file());
        assert!(workspace_root().join("xtask").is_dir());
    }

    #[test]
    fn os_args_prefix_the_program_name() {
        let args = os_args(&["dag".to_owned()]);
        assert_eq!(args, vec![OsString::from("xtask"), OsString::from("dag")]);
    }

    #[test]
    fn system_exec_runs_and_captures() {
        let mut exec = SystemExec::with_env(&EnvView::isolated([("XTASK_EXEC_TEST", "42")]));
        let out = exec
            .output(&Cmd::new("sh").args(["-c", "printf \"$XTASK_EXEC_TEST\""]))
            .unwrap();
        assert!(out.status.success());
        assert_eq!(out.stdout, "42");
        let err = exec
            .output(&Cmd::new("xtask-definitely-not-a-program"))
            .unwrap_err();
        assert!(matches!(err, SpawnError::NotFound { .. }));
        // A removed variable reaches the child neither from the overlay nor from the parent.
        let out = exec
            .output(
                &Cmd::new("sh")
                    .args(["-c", "printf \"${XTASK_EXEC_TEST-unset}\""])
                    .env_remove("XTASK_EXEC_TEST"),
            )
            .unwrap();
        assert_eq!(out.stdout, "unset");
    }
}
