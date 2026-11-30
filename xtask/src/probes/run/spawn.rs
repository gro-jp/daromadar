//! Process spawning for probe runs: the [`Spawner`] seam, its real implementation
//! ([`SystemSpawner`]) and, for tests, [`fake::FakeSpawner`].
//!
//! The existing `verify::exec::Exec` runs commands to completion; a probe needs an interactive child
//! (write one stdin line after `system/init`, read stdout line by line with timeouts, signal the
//! process group mid-turn, then wait with a deadline), so it has its own seam.
//!
//! Real children (spec 05 §4.4 steps 5–8, probe subset):
//! - `std::process::Command` with `env_clear()` and exactly [`SpawnSpec::env`] (nothing inherited),
//!   `current_dir(cwd)`, `process_group(0)` (a new process group, so signals reach the CLI's own
//!   children), stdin/stdout/stderr piped;
//! - one reader thread per output stream: stdout is split on `\n` as bytes and decoded only when a
//!   line is complete (spec 05 §4.5; max line 16 MiB), stderr is kept as bytes and handed out as
//!   text up to the last complete UTF-8 character;
//! - signals go to the process group with `/bin/kill -<INT|TERM|KILL> -- -<pgid>` (xtask may spawn
//!   processes; no `libc`/`rustix` dependency is needed), run with an empty environment and
//!   `LC_ALL=C`. `kill` can fail because the leader exited a moment before: then the leader is
//!   reaped, the group is signalled once more, and a vanished group is not an error. Only a failure
//!   while the leader still runs is one;
//! - a CLI can exit and leave helper processes in its group, so [`ChildSession::kill_group`] sends
//!   SIGKILL to whatever is left once the leader is reaped;
//! - dropping a session kills its whole group and reaps the leader (with a plain `Child::kill` first
//!   if it still runs, so the reaping cannot block when `/bin/kill` could not run): a runner error
//!   never leaves a vendor process behind;
//! - no vendor credential, token or profile file is read by this module.
//!
//! A [`StdoutRead::Timeout`] always means "the whole timeout passed without a line": callers treat
//! it as their deadline, never as a reason to poll again with the same timeout.

use std::collections::BTreeMap;
use std::fmt;
use std::io::{BufRead, BufReader, Read, Write};
use std::path::PathBuf;
use std::process::{Child, ChildStdin, Command, ExitStatus, Stdio};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::{Context as _, bail};

/// Longest stdout line accepted (spec 05 §4.5).
pub const MAX_LINE_BYTES: usize = 16 * 1024 * 1024;

/// One child to start.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SpawnSpec {
    /// Absolute program path.
    pub program: PathBuf,
    /// Arguments after the program name.
    pub args: Vec<String>,
    /// The complete environment (the child inherits nothing).
    pub env: BTreeMap<String, String>,
    /// Working directory.
    pub cwd: PathBuf,
}

/// A signal sent to the child's process group.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum Signal {
    /// SIGINT (2): Claude's graceful interrupt (spec 05 §4.7).
    Int,
    /// SIGTERM (15).
    Term,
    /// SIGKILL (9).
    Kill,
}

impl Signal {
    /// The POSIX signal number.
    pub const fn number(self) -> i32 {
        match self {
            Self::Int => 2,
            Self::Term => 15,
            Self::Kill => 9,
        }
    }

    /// The name `kill` takes (`INT`, `TERM`, `KILL`).
    pub const fn name(self) -> &'static str {
        match self {
            Self::Int => "INT",
            Self::Term => "TERM",
            Self::Kill => "KILL",
        }
    }
}

/// One read from the child's stdout.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StdoutRead {
    /// A complete line, without its `\n`.
    Line(String),
    /// stdout closed.
    Eof,
    /// Nothing within the timeout.
    Timeout,
}

/// How the child ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct ExitInfo {
    /// Exit code, when it exited normally.
    pub code: Option<i32>,
    /// The terminating signal number, when a signal ended it.
    pub signal: Option<i32>,
}

impl ExitInfo {
    /// From a reaped child's status.
    pub fn from_status(status: ExitStatus) -> Self {
        use std::os::unix::process::ExitStatusExt as _;
        Self {
            code: status.code(),
            signal: status.signal(),
        }
    }
}

/// A running child.
pub trait ChildSession {
    /// The child's pid (= its process-group id, because of `process_group(0)`).
    fn pid(&self) -> u32;

    /// Writes `line` (which ends in `\n`) to stdin and flushes.
    ///
    /// # Errors
    ///
    /// Fails when stdin is closed or the write fails.
    fn write_stdin(&mut self, line: &str) -> anyhow::Result<()>;

    /// Closes stdin (idempotent).
    ///
    /// # Errors
    ///
    /// Fails only on an unexpected I/O error.
    fn close_stdin(&mut self) -> anyhow::Result<()>;

    /// Waits up to `timeout` for the next complete stdout line.
    ///
    /// # Errors
    ///
    /// Fails when a line exceeds 16 MiB or the reader thread died.
    fn read_stdout(&mut self, timeout: Duration) -> anyhow::Result<StdoutRead>;

    /// The stderr text received so far, removed from the buffer.
    fn take_stderr(&mut self) -> String;

    /// Sends `signal` to the child's process group.
    ///
    /// # Errors
    ///
    /// Fails when the signal cannot be sent (the group is already gone is not an error).
    fn signal(&mut self, signal: Signal) -> anyhow::Result<()>;

    /// Waits up to `timeout` for the child to exit; `None` when it is still running.
    ///
    /// # Errors
    ///
    /// Fails on an OS error while waiting.
    fn wait(&mut self, timeout: Duration) -> anyhow::Result<Option<ExitInfo>>;

    /// SIGKILLs what is left of the process group after the leader was reaped; true when members
    /// were still there. Called once per child, right after [`ChildSession::wait`] returned its exit.
    ///
    /// # Errors
    ///
    /// Fails when `/bin/kill` cannot be run.
    fn kill_group(&mut self) -> anyhow::Result<bool>;
}

/// Starts children. One implementation spawns real processes; the fake returns scripted ones.
pub trait Spawner {
    /// Starts `spec`.
    ///
    /// # Errors
    ///
    /// Fails when the program cannot be started.
    fn spawn(&mut self, spec: &SpawnSpec) -> anyhow::Result<Box<dyn ChildSession>>;
}

/// Spawns real processes (module docs).
#[derive(Debug, Clone, Copy, Default)]
pub struct SystemSpawner;

impl Spawner for SystemSpawner {
    fn spawn(&mut self, spec: &SpawnSpec) -> anyhow::Result<Box<dyn ChildSession>> {
        Ok(Box::new(start(spec)?))
    }
}

/// Starts a real child and its reader threads. The session exists before the threads do, so a thread
/// that cannot be started drops the session, which stops the child.
fn start(spec: &SpawnSpec) -> anyhow::Result<SystemChild> {
    use std::os::unix::process::CommandExt as _;
    if !spec.program.is_absolute() {
        bail!(
            "probes: refusing to spawn {}: not an absolute path",
            spec.program.display()
        );
    }
    let mut command = Command::new(&spec.program);
    command
        .args(&spec.args)
        .env_clear()
        .envs(&spec.env)
        .current_dir(&spec.cwd)
        .process_group(0)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = command
        .spawn()
        .with_context(|| format!("starting {}", spec.program.display()))?;
    let pid = child.id();
    let stdin = child.stdin.take();
    let (tx, rx) = mpsc::channel();
    let mut session = SystemChild {
        child,
        pid,
        stdin,
        stdout: rx,
        stdout_done: false,
        stderr: Arc::new(Mutex::new(Vec::new())),
        exited: None,
        group_gone: false,
    };
    let stdout = session
        .child
        .stdout
        .take()
        .context("child stdout was not piped")?;
    let stderr = session
        .child
        .stderr
        .take()
        .context("child stderr was not piped")?;
    std::thread::Builder::new()
        .name(format!("probe-stdout-{pid}"))
        .spawn(move || read_lines(stdout, &tx))
        .context("starting the stdout reader thread")?;
    let sink = Arc::clone(&session.stderr);
    std::thread::Builder::new()
        .name(format!("probe-stderr-{pid}"))
        .spawn(move || read_bytes(stderr, &sink))
        .context("starting the stderr reader thread")?;
    Ok(session)
}

/// What the stdout reader thread sends.
#[derive(Debug)]
enum StdoutMsg {
    Line(String),
    Eof,
    TooLong,
    Error(String),
}

/// Splits `stream` on `\n` (bytes), decoding only complete lines; a line over [`MAX_LINE_BYTES`] is
/// reported once and the rest of the stream is drained, so the child never blocks on a full pipe.
fn read_lines(stream: impl Read, tx: &mpsc::Sender<StdoutMsg>) {
    let mut reader = BufReader::new(stream);
    let mut line: Vec<u8> = Vec::new();
    let mut too_long = false;
    loop {
        let (consumed, found_newline) = match reader.fill_buf() {
            Ok([]) => {
                if !line.is_empty() && !too_long {
                    let _ = tx.send(StdoutMsg::Line(String::from_utf8_lossy(&line).into_owned()));
                }
                let _ = tx.send(StdoutMsg::Eof);
                return;
            }
            Ok(buf) => match buf.iter().position(|b| *b == b'\n') {
                Some(i) => {
                    if !too_long {
                        line.extend_from_slice(&buf[..i]);
                    }
                    (i + 1, true)
                }
                None => {
                    if !too_long {
                        line.extend_from_slice(buf);
                    }
                    (buf.len(), false)
                }
            },
            Err(err) if err.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(err) => {
                let _ = tx.send(StdoutMsg::Error(err.to_string()));
                return;
            }
        };
        reader.consume(consumed);
        if !too_long && line.len() > MAX_LINE_BYTES {
            too_long = true;
            line = Vec::new();
            let _ = tx.send(StdoutMsg::TooLong);
        }
        if found_newline {
            if !too_long {
                let text = String::from_utf8_lossy(&line).into_owned();
                if tx.send(StdoutMsg::Line(text)).is_err() {
                    return;
                }
            }
            line.clear();
        }
    }
}

/// Appends everything from `stream` to `sink`.
fn read_bytes(mut stream: impl Read, sink: &Mutex<Vec<u8>>) {
    let mut buf = [0u8; 8192];
    loop {
        match stream.read(&mut buf) {
            Ok(0) => return,
            Ok(n) => {
                if let Ok(mut guard) = sink.lock() {
                    guard.extend_from_slice(&buf[..n]);
                }
            }
            Err(err) if err.kind() == std::io::ErrorKind::Interrupted => {}
            Err(_) => return,
        }
    }
}

/// Removes and returns the longest prefix of `bytes` that ends on a complete UTF-8 character
/// (invalid sequences are replaced; an incomplete character at the end waits for more bytes).
pub(crate) fn take_utf8_prefix(bytes: &mut Vec<u8>) -> String {
    let cut = match std::str::from_utf8(bytes) {
        Ok(_) => bytes.len(),
        Err(err) if err.error_len().is_none() => err.valid_up_to(),
        Err(_) => bytes.len(),
    };
    let rest = bytes.split_off(cut);
    let text = String::from_utf8_lossy(bytes).into_owned();
    *bytes = rest;
    text
}

/// A real child process.
struct SystemChild {
    child: Child,
    pid: u32,
    stdin: Option<ChildStdin>,
    stdout: Receiver<StdoutMsg>,
    stdout_done: bool,
    stderr: Arc<Mutex<Vec<u8>>>,
    exited: Option<ExitInfo>,
    /// The group was killed after the leader was reaped: its id may be reused from then on, so
    /// nothing signals it again.
    group_gone: bool,
}

/// How long a failed signal waits for the leader's exit to show before it counts as an error.
const EXIT_RACE_WAIT: Duration = Duration::from_secs(1);

impl SystemChild {
    fn poll_exit(&mut self) -> anyhow::Result<Option<ExitInfo>> {
        if self.exited.is_none()
            && let Some(status) = self.child.try_wait().context("waiting for the child")?
        {
            self.exited = Some(ExitInfo::from_status(status));
        }
        Ok(self.exited)
    }

    /// Runs `/bin/kill` on the group; `Err` holds its message when it failed.
    fn send_to_group(&self, signal: Signal) -> anyhow::Result<Result<(), String>> {
        let out = Command::new("/bin/kill")
            .arg(format!("-{}", signal.name()))
            .arg("--")
            .arg(format!("-{}", self.pid))
            .env_clear()
            .env("LC_ALL", "C")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .output()
            .context("running /bin/kill")?;
        Ok(if out.status.success() {
            Ok(())
        } else {
            Err(String::from_utf8_lossy(&out.stderr).trim().to_owned())
        })
    }

    /// Signals the group of a leader that was running a moment ago. When `kill` fails, the leader may
    /// have exited in between (a group holding only a zombie answers EPERM on macOS and ESRCH on
    /// Linux): that is decided by reaping it, not by the text of the message.
    fn signal_running(&mut self, signal: Signal) -> anyhow::Result<()> {
        let Err(message) = self.send_to_group(signal)? else {
            return Ok(());
        };
        if self.wait(EXIT_RACE_WAIT)?.is_some() {
            // Members may have outlived the leader.
            let _gone = self.send_to_group(signal)?;
            return Ok(());
        }
        bail!(
            "/bin/kill -{} -- -{} failed: {message}",
            signal.name(),
            self.pid
        )
    }
}

impl ChildSession for SystemChild {
    fn pid(&self) -> u32 {
        self.pid
    }

    fn write_stdin(&mut self, line: &str) -> anyhow::Result<()> {
        let Some(stdin) = self.stdin.as_mut() else {
            bail!("stdin is closed");
        };
        stdin
            .write_all(line.as_bytes())
            .and_then(|()| stdin.flush())
            .context("writing to the child's stdin")
    }

    fn close_stdin(&mut self) -> anyhow::Result<()> {
        drop(self.stdin.take());
        Ok(())
    }

    fn read_stdout(&mut self, timeout: Duration) -> anyhow::Result<StdoutRead> {
        if self.stdout_done {
            return Ok(StdoutRead::Eof);
        }
        match self.stdout.recv_timeout(timeout) {
            Ok(StdoutMsg::Line(line)) => Ok(StdoutRead::Line(line)),
            Ok(StdoutMsg::Eof) | Err(RecvTimeoutError::Disconnected) => {
                self.stdout_done = true;
                Ok(StdoutRead::Eof)
            }
            Ok(StdoutMsg::TooLong) => {
                bail!("a stdout line is longer than {MAX_LINE_BYTES} bytes (spec 05 §4.5)")
            }
            Ok(StdoutMsg::Error(err)) => {
                self.stdout_done = true;
                bail!("reading the child's stdout: {err}")
            }
            Err(RecvTimeoutError::Timeout) => Ok(StdoutRead::Timeout),
        }
    }

    fn take_stderr(&mut self) -> String {
        match self.stderr.lock() {
            Ok(mut guard) => take_utf8_prefix(&mut guard),
            Err(_) => String::new(),
        }
    }

    fn signal(&mut self, signal: Signal) -> anyhow::Result<()> {
        if self.group_gone {
            return Ok(());
        }
        if self.poll_exit()?.is_some() {
            // The leader is reaped; its group may still have members, so signal it anyway, but a
            // vanished group is fine.
            let _gone = self.send_to_group(signal)?;
            return Ok(());
        }
        self.signal_running(signal)
    }

    fn wait(&mut self, timeout: Duration) -> anyhow::Result<Option<ExitInfo>> {
        let deadline = Instant::now() + timeout;
        loop {
            if let Some(info) = self.poll_exit()? {
                return Ok(Some(info));
            }
            let now = Instant::now();
            if now >= deadline {
                return Ok(None);
            }
            std::thread::sleep((deadline - now).min(Duration::from_millis(20)));
        }
    }

    fn kill_group(&mut self) -> anyhow::Result<bool> {
        if self.group_gone {
            return Ok(false);
        }
        // A failure means there is nothing left to signal: no such group, or only zombies.
        let alive = self.send_to_group(Signal::Kill)?.is_ok();
        self.group_gone = self.exited.is_some();
        Ok(alive)
    }
}

impl Drop for SystemChild {
    fn drop(&mut self) {
        drop(self.stdin.take());
        if !self.group_gone {
            let _ = self.send_to_group(Signal::Kill);
        }
        if matches!(self.poll_exit(), Ok(None) | Err(_)) {
            // In case `/bin/kill` could not run: without this the wait could block forever.
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
    }
}

impl fmt::Debug for dyn ChildSession {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "ChildSession(pid {})", self.pid())
    }
}

/// A scripted spawner for unit tests: no process is started.
#[cfg(test)]
pub mod fake {
    use std::collections::VecDeque;
    use std::sync::{Arc, Mutex};

    use super::*;

    /// What one scripted child does.
    #[derive(Debug, Clone, Default, PartialEq, Eq)]
    pub struct FakeChild {
        /// stdout lines, in order; the child reports `Eof` after the last one.
        pub stdout: Vec<String>,
        /// Index into `stdout` before which the child waits for a stdin line (models "init first,
        /// then wait for the prompt"); `None` = never waits.
        pub wait_for_stdin_before: Option<usize>,
        /// Index into `stdout` before which the child waits for a signal (models "a tool call is
        /// running"); after SIGINT it continues with the remaining lines, after SIGTERM or SIGKILL
        /// it drops them. `None` = never waits.
        pub wait_for_signal_before: Option<usize>,
        /// stderr text.
        pub stderr: String,
        /// How it exits once its stdout is exhausted; `None` = it keeps running until SIGTERM or
        /// SIGKILL.
        pub exit: Option<ExitInfo>,
        /// Spawning this child fails (the program cannot be started).
        pub fail_spawn: bool,
        /// Reading stdout past this index is an error (a runner-side failure mid-turn).
        pub read_error_before: Option<usize>,
        /// SIGINT is ignored: it neither continues the script nor ends the child.
        pub ignores_int: bool,
        /// SIGTERM is ignored.
        pub ignores_term: bool,
        /// Lines the child prints only after its stdin was closed (then it exits).
        pub after_stdin_close: Vec<String>,
        /// Processes of the group outlive the leader.
        pub survivors: bool,
    }

    impl FakeChild {
        /// A child that prints `stdout` and exits 0.
        pub fn lines(stdout: &[&str]) -> Self {
            Self {
                stdout: stdout.iter().map(|s| (*s).to_owned()).collect(),
                exit: Some(ExitInfo {
                    code: Some(0),
                    signal: None,
                }),
                ..Self::default()
            }
        }
    }

    /// Everything the code under test did to the fake children (shared with the test).
    #[derive(Debug, Clone, Default, PartialEq, Eq)]
    pub struct FakeRecord {
        /// Every spawn, in order.
        pub spawned: Vec<SpawnSpec>,
        /// Every stdin write, per child index.
        pub stdin: Vec<(usize, String)>,
        /// Every signal, per child index.
        pub signals: Vec<(usize, Signal)>,
        /// Children whose stdin was closed.
        pub stdin_closed: Vec<usize>,
        /// Children whose group was killed after the leader was reaped.
        pub group_kills: Vec<usize>,
    }

    /// The fake spawner.
    #[derive(Debug, Default)]
    pub struct FakeSpawner {
        /// Children handed out in order; spawning past the end is an error.
        pub children: VecDeque<FakeChild>,
        /// The shared record.
        pub record: Arc<Mutex<FakeRecord>>,
    }

    impl FakeSpawner {
        /// A spawner handing out `children` in order.
        pub fn new(children: Vec<FakeChild>) -> Self {
            Self {
                children: children.into(),
                record: Arc::default(),
            }
        }

        /// A copy of the record.
        pub fn snapshot(&self) -> FakeRecord {
            self.record.lock().map(|r| r.clone()).unwrap_or_default()
        }
    }

    impl Spawner for FakeSpawner {
        fn spawn(&mut self, spec: &SpawnSpec) -> anyhow::Result<Box<dyn ChildSession>> {
            let index = {
                let mut record = self
                    .record
                    .lock()
                    .map_err(|_| anyhow::anyhow!("fake record poisoned"))?;
                record.spawned.push(spec.clone());
                record.spawned.len() - 1
            };
            let Some(child) = self.children.pop_front() else {
                bail!(
                    "fake spawner: no scripted child left for {}",
                    spec.program.display()
                );
            };
            if child.fail_spawn {
                bail!("fake spawner: {} cannot be started", spec.program.display());
            }
            Ok(Box::new(FakeSession {
                index,
                stderr: child.stderr.clone(),
                child,
                pos: 0,
                stdin_lines: 0,
                stdin_closed: false,
                signalled: None,
                record: Arc::clone(&self.record),
            }))
        }
    }

    /// One scripted child.
    #[derive(Debug)]
    struct FakeSession {
        index: usize,
        child: FakeChild,
        stderr: String,
        pos: usize,
        stdin_lines: usize,
        stdin_closed: bool,
        signalled: Option<Signal>,
        record: Arc<Mutex<FakeRecord>>,
    }

    impl FakeSession {
        fn terminated(&self) -> bool {
            matches!(self.signalled, Some(Signal::Term | Signal::Kill))
        }
    }

    impl ChildSession for FakeSession {
        fn pid(&self) -> u32 {
            4242 + u32::try_from(self.index).unwrap_or(0)
        }

        fn write_stdin(&mut self, line: &str) -> anyhow::Result<()> {
            if self.stdin_closed {
                bail!("stdin is closed");
            }
            self.stdin_lines += 1;
            if let Ok(mut r) = self.record.lock() {
                r.stdin.push((self.index, line.to_owned()));
            }
            Ok(())
        }

        fn close_stdin(&mut self) -> anyhow::Result<()> {
            if !self.stdin_closed {
                self.stdin_closed = true;
                let late = std::mem::take(&mut self.child.after_stdin_close);
                if !late.is_empty() {
                    self.child.stdout.extend(late);
                    self.child.wait_for_signal_before = None;
                }
                if let Ok(mut r) = self.record.lock() {
                    r.stdin_closed.push(self.index);
                }
            }
            Ok(())
        }

        fn read_stdout(&mut self, _timeout: Duration) -> anyhow::Result<StdoutRead> {
            if self.child.read_error_before == Some(self.pos) {
                bail!("fake read error");
            }
            if self.terminated() {
                return Ok(StdoutRead::Eof);
            }
            if self.pos >= self.child.stdout.len() {
                return Ok(if self.child.after_stdin_close.is_empty() {
                    StdoutRead::Eof
                } else {
                    StdoutRead::Timeout
                });
            }
            if self.child.wait_for_stdin_before == Some(self.pos) && self.stdin_lines == 0 {
                return Ok(StdoutRead::Timeout);
            }
            if self.child.wait_for_signal_before == Some(self.pos) && self.signalled.is_none() {
                return Ok(StdoutRead::Timeout);
            }
            let line = self.child.stdout[self.pos].clone();
            self.pos += 1;
            Ok(StdoutRead::Line(line))
        }

        fn take_stderr(&mut self) -> String {
            std::mem::take(&mut self.stderr)
        }

        fn signal(&mut self, signal: Signal) -> anyhow::Result<()> {
            if let Ok(mut r) = self.record.lock() {
                r.signals.push((self.index, signal));
            }
            if (signal == Signal::Int && self.child.ignores_int)
                || (signal == Signal::Term && self.child.ignores_term)
            {
                return Ok(());
            }
            if !self.terminated() {
                self.signalled = Some(signal);
            }
            Ok(())
        }

        fn wait(&mut self, _timeout: Duration) -> anyhow::Result<Option<ExitInfo>> {
            if let Some(signal) = self.signalled.filter(|s| *s != Signal::Int) {
                return Ok(Some(ExitInfo {
                    code: None,
                    signal: Some(signal.number()),
                }));
            }
            let blocked = self.child.wait_for_signal_before.is_some() && self.signalled.is_none();
            let more = !self.child.after_stdin_close.is_empty();
            if self.pos >= self.child.stdout.len() && !blocked && !more {
                return Ok(self.child.exit);
            }
            Ok(None)
        }

        fn kill_group(&mut self) -> anyhow::Result<bool> {
            if let Ok(mut r) = self.record.lock() {
                r.group_kills.push(self.index);
            }
            Ok(self.child.survivors)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::fake::{FakeChild, FakeSpawner};
    use super::*;

    fn spec(program: PathBuf, args: &[&str], env: &[(&str, &str)]) -> SpawnSpec {
        SpawnSpec {
            program,
            args: args.iter().map(|s| (*s).to_owned()).collect(),
            env: env
                .iter()
                .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
                .collect(),
            cwd: std::env::temp_dir(),
        }
    }

    #[test]
    fn only_absolute_programs_are_spawned() {
        let err = SystemSpawner
            .spawn(&spec(PathBuf::from("env"), &[], &[]))
            .unwrap_err();
        assert!(err.to_string().contains("absolute"), "{err}");
    }

    #[test]
    fn stdout_is_split_on_newlines_as_bytes() {
        let (tx, rx) = mpsc::channel();
        // "é" is split across the two halves of a read only if decoding happened per chunk.
        read_lines(&b"a\xc3\xa9b\n\nlast"[..], &tx);
        let got: Vec<String> = rx
            .try_iter()
            .filter_map(|m| match m {
                StdoutMsg::Line(l) => Some(l),
                _ => None,
            })
            .collect();
        assert_eq!(got, ["aéb", "", "last"]);
    }

    #[test]
    fn stderr_keeps_an_incomplete_character_for_later() {
        let mut bytes = b"ok \xc3".to_vec();
        assert_eq!(take_utf8_prefix(&mut bytes), "ok ");
        bytes.push(0xa9);
        assert_eq!(take_utf8_prefix(&mut bytes), "é");
        assert!(bytes.is_empty());
    }

    #[test]
    fn the_fake_waits_for_stdin_and_for_signals() {
        let mut spawner = FakeSpawner::new(vec![FakeChild {
            stdout: vec!["init".into(), "call".into(), "after".into()],
            wait_for_stdin_before: Some(1),
            wait_for_signal_before: Some(2),
            exit: Some(ExitInfo {
                code: Some(130),
                signal: None,
            }),
            ..FakeChild::default()
        }]);
        let mut child = spawner.spawn(&spec(PathBuf::from("/x"), &[], &[])).unwrap();
        let t = Duration::from_millis(1);
        assert_eq!(
            child.read_stdout(t).unwrap(),
            StdoutRead::Line("init".into())
        );
        assert_eq!(child.read_stdout(t).unwrap(), StdoutRead::Timeout);
        child.write_stdin("p\n").unwrap();
        assert_eq!(
            child.read_stdout(t).unwrap(),
            StdoutRead::Line("call".into())
        );
        assert_eq!(child.read_stdout(t).unwrap(), StdoutRead::Timeout);
        assert_eq!(child.wait(t).unwrap(), None);
        child.signal(Signal::Int).unwrap();
        assert_eq!(
            child.read_stdout(t).unwrap(),
            StdoutRead::Line("after".into())
        );
        assert_eq!(child.read_stdout(t).unwrap(), StdoutRead::Eof);
        assert_eq!(child.wait(t).unwrap().unwrap().code, Some(130));
        let record = spawner.snapshot();
        assert_eq!(record.signals, [(0, Signal::Int)]);
        assert_eq!(record.stdin, [(0, "p\n".to_owned())]);
        assert!(spawner.spawn(&spec(PathBuf::from("/x"), &[], &[])).is_err());
    }

    /// Real children: `/usr/bin/env` and the fake CLI script (never a vendor CLI). Slow tier, because
    /// starting processes does not fit the fast tier's 100 ms per test.
    mod slow {
        use super::*;

        fn fake_claude() -> PathBuf {
            crate::verify::exec::workspace_root().join("xtask/testdata/probes-fake-cli/claude")
        }

        fn read_all(child: &mut dyn ChildSession) -> Vec<String> {
            let mut out = Vec::new();
            loop {
                match child.read_stdout(Duration::from_secs(5)).unwrap() {
                    StdoutRead::Line(l) => out.push(l),
                    StdoutRead::Eof | StdoutRead::Timeout => return out,
                }
            }
        }

        #[test]
        fn the_child_environment_is_exactly_the_spec() {
            // `/usr/bin/env` prints its environment: the test process's own variables (CARGO_*, HOME,
            // anything ANTHROPIC_*) must not appear.
            let mut child = SystemSpawner
                .spawn(&spec(
                    PathBuf::from("/usr/bin/env"),
                    &[],
                    &[("PATH", "/usr/bin:/bin"), ("PROBE_ONLY", "1")],
                ))
                .unwrap();
            let mut lines = read_all(child.as_mut());
            lines.sort();
            assert_eq!(lines, ["PATH=/usr/bin:/bin", "PROBE_ONLY=1"]);
            let exit = child.wait(Duration::from_secs(5)).unwrap().unwrap();
            assert_eq!(exit.code, Some(0));
        }

        #[test]
        fn the_fake_cli_runs_a_turn_through_stdin() {
            let mut child = SystemSpawner
                .spawn(&spec(
                    fake_claude(),
                    &["-p", "--session-id", "s-1"],
                    &[("PATH", "/usr/bin:/bin")],
                ))
                .unwrap();
            let StdoutRead::Line(init) = child.read_stdout(Duration::from_secs(5)).unwrap() else {
                panic!("no init line");
            };
            assert!(init.contains(r#""subtype":"init""#), "{init}");
            assert!(init.contains(r#""session_id":"s-1""#), "{init}");
            child.write_stdin("{\"type\":\"user\"}\n").unwrap();
            let rest = {
                let mut out = Vec::new();
                while out.len() < 3 {
                    match child.read_stdout(Duration::from_secs(5)).unwrap() {
                        StdoutRead::Line(l) => out.push(l),
                        other => panic!("{other:?}"),
                    }
                }
                out
            };
            assert!(rest[2].contains(r#""type":"result""#), "{}", rest[2]);
            child.close_stdin().unwrap();
            assert_eq!(
                child.read_stdout(Duration::from_secs(5)).unwrap(),
                StdoutRead::Eof
            );
            let exit = child.wait(Duration::from_secs(5)).unwrap().unwrap();
            assert_eq!(
                exit,
                ExitInfo {
                    code: Some(0),
                    signal: None
                }
            );
            assert_eq!(child.take_stderr(), "");
        }

        #[test]
        fn a_startup_failure_shows_on_stderr_and_in_the_exit_code() {
            let mut child = SystemSpawner
                .spawn(&spec(
                    fake_claude(),
                    &["-p"],
                    &[
                        ("PATH", "/usr/bin:/bin"),
                        ("FAKE_CLAUDE_MODE", "startup-fail"),
                    ],
                ))
                .unwrap();
            assert_eq!(
                child.read_stdout(Duration::from_secs(5)).unwrap(),
                StdoutRead::Eof
            );
            let exit = child.wait(Duration::from_secs(5)).unwrap().unwrap();
            assert_eq!(exit.code, Some(1));
            assert!(child.take_stderr().contains("startup failure"));
        }

        /// A leader that starts a child ignoring TERM, INT and HUP, prints that child's pid and then
        /// runs `rest` (a shell fragment).
        fn leader_with_stubborn_child(rest: &str) -> SpawnSpec {
            let script = format!(
                "(trap '' TERM INT HUP; exec /bin/sleep 300) > /dev/null 2>&1 < /dev/null & echo $!; {rest}"
            );
            spec(
                PathBuf::from("/bin/sh"),
                &["-c", &script],
                &[("PATH", "/usr/bin:/bin")],
            )
        }

        /// Whether a process with this pid runs (zombies do not count).
        fn running(pid: &str) -> bool {
            let out = Command::new("/bin/ps")
                .args(["-o", "stat=", "-p", pid])
                .output()
                .unwrap();
            let stat = String::from_utf8_lossy(&out.stdout).trim().to_owned();
            !stat.is_empty() && !stat.starts_with('Z')
        }

        /// Waits up to 5 s for the process to go away.
        fn gone(pid: &str) -> bool {
            let deadline = Instant::now() + Duration::from_secs(5);
            while running(pid) {
                if Instant::now() >= deadline {
                    return false;
                }
                std::thread::sleep(Duration::from_millis(20));
            }
            true
        }

        fn first_line(child: &mut SystemChild) -> String {
            match child.read_stdout(Duration::from_secs(10)).unwrap() {
                StdoutRead::Line(l) => l,
                other => panic!("{other:?}"),
            }
        }

        const TRAP_AND_WAIT: &str =
            "trap 'exit 143' TERM; echo ready; while :; do /bin/sleep 0.1; done";

        #[test]
        fn members_that_outlive_the_leader_are_killed_with_the_group() {
            // The leader exits on TERM, its child ignores TERM: after SIGTERM only the child is left.
            let mut child = start(&leader_with_stubborn_child(TRAP_AND_WAIT)).unwrap();
            let pid = first_line(&mut child);
            assert_eq!(first_line(&mut child), "ready");
            child.signal(Signal::Term).unwrap();
            let exit = child.wait(Duration::from_secs(10)).unwrap().unwrap();
            assert_eq!(exit.code, Some(143), "{exit:?}");
            assert!(running(&pid), "the test needs a survivor");
            assert!(child.kill_group().unwrap(), "members were still there");
            assert!(gone(&pid));
            assert!(!child.kill_group().unwrap(), "only once");
            child.signal(Signal::Kill).unwrap();
        }

        #[test]
        fn a_leader_that_exits_by_itself_leaves_no_group_member_behind_either() {
            let mut child = start(&leader_with_stubborn_child("exit 0")).unwrap();
            let pid = first_line(&mut child);
            let exit = child.wait(Duration::from_secs(10)).unwrap().unwrap();
            assert_eq!(exit.code, Some(0));
            assert!(running(&pid), "the test needs a survivor");
            assert!(child.kill_group().unwrap());
            assert!(gone(&pid));
        }

        #[test]
        fn dropping_a_session_kills_the_whole_group() {
            // Still running.
            let mut child = start(&leader_with_stubborn_child(TRAP_AND_WAIT)).unwrap();
            let (pid, leader) = (first_line(&mut child), child.pid.to_string());
            drop(child);
            assert!(gone(&pid) && gone(&leader));
            // Reaped, with a survivor.
            let mut child = start(&leader_with_stubborn_child("exit 0")).unwrap();
            let pid = first_line(&mut child);
            child.wait(Duration::from_secs(10)).unwrap().unwrap();
            drop(child);
            assert!(gone(&pid));
        }

        #[test]
        fn signalling_a_leader_that_just_exited_is_not_an_error() {
            // The leader is a zombie (exited, not reaped) when `kill` runs: on macOS that is EPERM.
            let mut child = start(&spec(PathBuf::from("/usr/bin/true"), &[], &[])).unwrap();
            let pid = child.pid.to_string();
            assert!(gone(&pid));
            assert!(child.exited.is_none(), "not reaped yet");
            child.signal_running(Signal::Term).unwrap();
            // macOS refuses the signal (so the leader was reaped), Linux accepts it for a zombie.
            let exit = child.wait(Duration::from_secs(10)).unwrap().unwrap();
            assert_eq!(exit.code, Some(0));
            assert!(!child.kill_group().unwrap());
        }
    }
}
