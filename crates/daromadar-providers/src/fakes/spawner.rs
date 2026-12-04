//! `ScriptedSpawner`: a [`ProcessSpawner`] whose children replay a script on tokio's clock (spec 05 §3.2).
//!
//! Each spawn takes the next [`Script`]: stdout and stderr chunks with delays, a wait for the first complete stdin
//! line, an exit, and how the child reacts to SIGINT and SIGTERM (SIGKILL always ends it at once). The spawner
//! records every [`SpawnSpec`], every byte written to each child's stdin, and every `signal_group` call with the
//! time and, when a gate is observed ([`ScriptedSpawner::observe_gate`]), the gate's state at that moment.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use daromadar_types::dispatch::{AttemptGate, GateState};
use tokio::io::{AsyncReadExt, AsyncWriteExt, DuplexStream};
use tokio::sync::{mpsc, watch};
use tokio::time::Instant;

use crate::ports::{ChildControl, ProcessSpawner, Signal, SpawnError, SpawnSpec, SpawnedChild};
use crate::types::ExitInfo;

/// How a scripted child reacts to a signal.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Reaction {
    /// Nothing happens.
    Ignore,
    /// After `after_ms` it writes `stdout` and exits with `exit`.
    Exit {
        /// The delay.
        after_ms: u64,
        /// Written to stdout before the exit.
        stdout: Vec<u8>,
        /// The exit status.
        exit: ExitInfo,
    },
}

impl Reaction {
    /// Exits at once, killed by signal `sig`.
    pub fn killed_by(sig: i32) -> Reaction {
        Reaction::Exit {
            after_ms: 0,
            stdout: Vec::new(),
            exit: ExitInfo {
                code: None,
                signal: Some(sig),
            },
        }
    }

    /// Writes `stdout` after `after_ms` and exits with `code`.
    pub fn exit_with(after_ms: u64, stdout: &[u8], code: i32) -> Reaction {
        Reaction::Exit {
            after_ms,
            stdout: stdout.to_vec(),
            exit: ExitInfo {
                code: Some(code),
                signal: None,
            },
        }
    }
}

#[derive(Clone, Debug)]
enum Step {
    Stdout(u64, Vec<u8>),
    Stderr(u64, Vec<u8>),
    WaitStdinLine,
    Exit(u64, ExitInfo),
}

/// What one scripted child does. Without an exit step it runs until a signal ends it.
#[derive(Clone, Debug)]
pub struct Script {
    steps: Vec<Step>,
    on_int: Reaction,
    on_term: Reaction,
    pid: Option<u32>,
}

impl Default for Script {
    fn default() -> Script {
        Script::new()
    }
}

impl Script {
    /// A child that exits on SIGINT (signal 2) and SIGTERM (signal 15) at once.
    pub fn new() -> Script {
        Script {
            steps: Vec::new(),
            on_int: Reaction::killed_by(2),
            on_term: Reaction::killed_by(15),
            pid: None,
        }
    }

    /// Writes `bytes` to stdout `after_ms` after the previous step.
    pub fn stdout(mut self, after_ms: u64, bytes: &[u8]) -> Script {
        self.steps.push(Step::Stdout(after_ms, bytes.to_vec()));
        self
    }

    /// Writes `bytes` to stderr `after_ms` after the previous step.
    pub fn stderr(mut self, after_ms: u64, bytes: &[u8]) -> Script {
        self.steps.push(Step::Stderr(after_ms, bytes.to_vec()));
        self
    }

    /// Waits until stdin holds a complete line (Claude prints nothing before its prompt, §5.5).
    pub fn wait_stdin_line(mut self) -> Script {
        self.steps.push(Step::WaitStdinLine);
        self
    }

    /// Exits with `code` `after_ms` after the previous step.
    pub fn exit(mut self, after_ms: u64, code: i32) -> Script {
        self.steps.push(Step::Exit(
            after_ms,
            ExitInfo {
                code: Some(code),
                signal: None,
            },
        ));
        self
    }

    /// Runs on after the last step until a signal ends it (the default; for readability).
    pub fn hang(self) -> Script {
        self
    }

    /// The reaction to SIGINT.
    pub fn on_int(mut self, r: Reaction) -> Script {
        self.on_int = r;
        self
    }

    /// The reaction to SIGTERM.
    pub fn on_term(mut self, r: Reaction) -> Script {
        self.on_term = r;
        self
    }

    /// The pid the spawner reports (default: 1000 and up).
    pub fn pid(mut self, pid: u32) -> Script {
        self.pid = Some(pid);
        self
    }
}

/// One recorded `signal_group` call.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SignalRecord {
    /// The child's pid.
    pub pid: Option<u32>,
    /// The signal.
    pub signal: Signal,
    /// When it was sent (tokio's clock).
    pub at: Instant,
    /// The observed gate's state at that moment.
    pub gate: Option<GateState>,
    /// Whether the child had already exited.
    pub after_exit: bool,
}

type Hook = Arc<dyn Fn() + Send + Sync>;

#[derive(Default)]
struct State {
    scripts: VecDeque<Script>,
    fail_next: Option<std::io::ErrorKind>,
    spawns: Vec<SpawnSpec>,
    stdin: Vec<Arc<Mutex<Vec<u8>>>>,
    signals: Vec<SignalRecord>,
    gate: Option<AttemptGate>,
    on_spawn: Option<Hook>,
    next_pid: u32,
}

/// See the module docs.
#[derive(Clone, Default)]
pub struct ScriptedSpawner {
    st: Arc<Mutex<State>>,
}

impl std::fmt::Debug for ScriptedSpawner {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ScriptedSpawner").finish_non_exhaustive()
    }
}

impl ScriptedSpawner {
    /// A spawner with no scripts (a spawn without one gets a child that exits 0 at once).
    pub fn new() -> ScriptedSpawner {
        ScriptedSpawner::default()
    }

    fn st(&self) -> std::sync::MutexGuard<'_, State> {
        self.st.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Queues the script of the next spawn.
    pub fn push(&self, script: Script) {
        self.st().scripts.push_back(script);
    }

    /// The next spawn fails with `kind`.
    pub fn fail_next(&self, kind: std::io::ErrorKind) {
        self.st().fail_next = Some(kind);
    }

    /// Records `gate`'s state with every signal.
    pub fn observe_gate(&self, gate: &AttemptGate) {
        self.st().gate = Some(gate.clone());
    }

    /// Runs `hook` inside every spawn, after the child exists and before `spawn` returns.
    pub fn on_spawn(&self, hook: impl Fn() + Send + Sync + 'static) {
        self.st().on_spawn = Some(Arc::new(hook));
    }

    /// Every spawn so far.
    pub fn spawns(&self) -> Vec<SpawnSpec> {
        self.st().spawns.clone()
    }

    /// Everything written to the stdin of spawn `i` so far.
    pub fn stdin(&self, i: usize) -> Vec<u8> {
        let log = self.st().stdin.get(i).cloned();
        log.map(|l| l.lock().unwrap_or_else(PoisonError::into_inner).clone())
            .unwrap_or_default()
    }

    /// Every signal so far.
    pub fn signals(&self) -> Vec<SignalRecord> {
        self.st().signals.clone()
    }
}

#[async_trait::async_trait]
impl ProcessSpawner for ScriptedSpawner {
    async fn spawn(&self, spec: SpawnSpec) -> Result<SpawnedChild, SpawnError> {
        let (script, pid, stdin_log, hook) = {
            let mut st = self.st();
            if let Some(kind) = st.fail_next.take() {
                return Err(SpawnError { kind });
            }
            let script = st
                .scripts
                .pop_front()
                .unwrap_or_else(|| Script::new().exit(0, 0));
            st.next_pid += 1;
            let pid = script.pid.unwrap_or(999 + st.next_pid);
            st.spawns.push(spec);
            let log = Arc::new(Mutex::new(Vec::new()));
            st.stdin.push(Arc::clone(&log));
            (script, pid, log, st.on_spawn.clone())
        };
        let (stdin_ours, stdin_child) = tokio::io::duplex(64 * 1024);
        let (stdout_ours, stdout_child) = tokio::io::duplex(64 * 1024);
        let (stderr_ours, stderr_child) = tokio::io::duplex(64 * 1024);
        let (sig_tx, sig_rx) = mpsc::unbounded_channel();
        let (exit_tx, exit_rx) = watch::channel(None);
        let child = Child {
            out: Some(stdout_child),
            err: Some(stderr_child),
            sig_rx,
            exit_tx,
            stdin_lines: spawn_stdin_reader(stdin_child, stdin_log),
        };
        tokio::spawn(child.run(script));
        if let Some(hook) = hook {
            hook();
        }
        Ok(SpawnedChild {
            pid: Some(pid),
            stdin: Some(Box::new(stdin_ours)),
            stdout: Some(Box::new(stdout_ours)),
            stderr: Some(Box::new(stderr_ours)),
            control: Box::new(Control {
                pid,
                sig_tx,
                exit_rx,
                st: Arc::clone(&self.st),
            }),
        })
    }
}

fn spawn_stdin_reader(mut r: DuplexStream, log: Arc<Mutex<Vec<u8>>>) -> watch::Receiver<usize> {
    let (tx, rx) = watch::channel(0usize);
    tokio::spawn(async move {
        let mut buf = vec![0u8; 8192];
        while let Ok(n) = r.read(&mut buf).await {
            if n == 0 {
                break;
            }
            let lines = {
                let mut l = log.lock().unwrap_or_else(PoisonError::into_inner);
                l.extend_from_slice(&buf[..n]);
                l.iter().filter(|b| **b == b'\n').count()
            };
            tx.send_replace(lines);
        }
    });
    rx
}

struct Child {
    out: Option<DuplexStream>,
    err: Option<DuplexStream>,
    sig_rx: mpsc::UnboundedReceiver<Signal>,
    exit_tx: watch::Sender<Option<ExitInfo>>,
    stdin_lines: watch::Receiver<usize>,
}

enum Flow {
    Continue,
    Exited,
}

impl Child {
    async fn write(stream: &mut Option<DuplexStream>, bytes: &[u8]) {
        if let Some(s) = stream.as_mut()
            && s.write_all(bytes).await.is_err()
        {
            *stream = None;
        }
    }

    fn exit(&mut self, exit: ExitInfo) -> Flow {
        self.out = None;
        self.err = None;
        self.exit_tx.send_replace(Some(exit));
        Flow::Exited
    }

    async fn react(&mut self, sig: Signal, script: &Script) -> Flow {
        let reaction = match sig {
            Signal::Int => script.on_int.clone(),
            Signal::Term => script.on_term.clone(),
            Signal::Kill => Reaction::killed_by(9),
        };
        let Reaction::Exit {
            after_ms,
            stdout,
            exit,
        } = reaction
        else {
            return Flow::Continue;
        };
        if after_ms > 0 {
            tokio::select! {
                biased;
                Some(Signal::Kill) = self.sig_rx.recv() => return self.exit(ExitInfo { code: None, signal: Some(9) }),
                () = tokio::time::sleep(Duration::from_millis(after_ms)) => {}
            }
        }
        Self::write(&mut self.out, &stdout).await;
        self.exit(exit)
    }

    async fn step(&mut self, step: &Step) -> Option<ExitInfo> {
        match step {
            Step::Stdout(ms, bytes) => {
                tokio::time::sleep(Duration::from_millis(*ms)).await;
                Self::write(&mut self.out, bytes).await;
            }
            Step::Stderr(ms, bytes) => {
                tokio::time::sleep(Duration::from_millis(*ms)).await;
                Self::write(&mut self.err, bytes).await;
            }
            Step::WaitStdinLine => {
                let _ = self.stdin_lines.wait_for(|n| *n > 0).await;
            }
            Step::Exit(ms, exit) => {
                tokio::time::sleep(Duration::from_millis(*ms)).await;
                return Some(*exit);
            }
        }
        None
    }

    async fn run(mut self, script: Script) {
        let ignored = |sig: Signal| match sig {
            Signal::Int => script.on_int == Reaction::Ignore,
            Signal::Term => script.on_term == Reaction::Ignore,
            Signal::Kill => false,
        };
        for step in &script.steps {
            let mut sig_rx = std::mem::replace(&mut self.sig_rx, mpsc::unbounded_channel().1);
            let outcome = {
                let fut = self.step(step);
                tokio::pin!(fut);
                loop {
                    tokio::select! {
                        biased;
                        Some(sig) = sig_rx.recv() => {
                            if !ignored(sig) {
                                break Err(sig);
                            }
                        }
                        exit = &mut fut => break Ok(exit),
                    }
                }
            };
            self.sig_rx = sig_rx;
            match outcome {
                Ok(Some(exit)) => {
                    self.exit(exit);
                    return;
                }
                Ok(None) => {}
                Err(sig) => {
                    if let Flow::Exited = self.react(sig, &script).await {
                        return;
                    }
                }
            }
        }
        while let Some(sig) = self.sig_rx.recv().await {
            if let Flow::Exited = self.react(sig, &script).await {
                return;
            }
        }
    }
}

struct Control {
    pid: u32,
    sig_tx: mpsc::UnboundedSender<Signal>,
    exit_rx: watch::Receiver<Option<ExitInfo>>,
    st: Arc<Mutex<State>>,
}

#[async_trait::async_trait]
impl ChildControl for Control {
    async fn signal_group(&mut self, sig: Signal) -> std::io::Result<()> {
        let after_exit = self.exit_rx.borrow().is_some();
        {
            let mut st = self.st.lock().unwrap_or_else(PoisonError::into_inner);
            let gate = st.gate.as_ref().map(AttemptGate::state);
            st.signals.push(SignalRecord {
                pid: Some(self.pid),
                signal: sig,
                at: Instant::now(),
                gate,
                after_exit,
            });
        }
        let _ = self.sig_tx.send(sig);
        Ok(())
    }

    async fn wait(&mut self) -> std::io::Result<ExitInfo> {
        let exit = self.exit_rx.wait_for(Option::is_some).await;
        match exit {
            Ok(e) => Ok(e.unwrap_or_default()),
            Err(_) => Ok(ExitInfo::default()),
        }
    }
}
