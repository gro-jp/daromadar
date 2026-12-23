//! The spawn sequence of spec 05 §4.4 in one owning task per attempt.
//!
//! [`AttemptTask::run`] owns the slot permit, the profile lock guard, the child and its pipes. It runs the steps
//! under `catch_unwind` and races them against the `execute_turn` future going away: when that future is dropped or
//! the adapter panics, the task closes the gate, runs the `Kill` ladder and does step 9 itself, and only then marks
//! the attempt done, so `interrupt(..)` can wait for the reap. [`Attempt::signal`] is the one function that sends a
//! signal: it closes the gate first and awaits nothing before the signal (§4.6a).

use std::any::Any;
use std::ffi::OsString;
use std::panic::AssertUnwindSafe;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use daromadar_types::canon::{self, Encoder, Value};
use daromadar_types::dispatch::{AttemptGate, GateState};
use futures::FutureExt;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::sync::{OwnedSemaphorePermit, mpsc, oneshot, watch};
use tokio::time::Instant;

use super::stop::{Ladder, LadderKind, LadderStep, StopCause, interrupt_kind};
use super::stream::{Framer, MAX_LINE, NonJsonCounter, StdoutLine};
use super::timers::{Fired, Timers};
use super::turn_dir::{CHILD_PID, ChildPidRecord, STDERR_LOG, STREAM_LOG, TMP_DIR, scratch_dir};
use super::{AttemptFacts, CliProtocol, Cx, EXIT_AFTER_RESULT_MS, LOCK_POLL_MS, Latch, Shared};
use crate::events::ProviderEvent;
use crate::harness::TurnSignal;
use crate::ports::{ChildControl, ChunkScrubber, ProfileLockGuard, Signal, SpawnSpec};
use crate::types::{
    ExitInfo, ProviderError, ProviderErrorClass, StopFact, StopFacts, TurnEnd, TurnReceipt,
    TurnRequest, TurnTimings,
};

/// The most of each scrubbed stream log kept for `stream.jsonl` and `stderr.log`.
const MAX_LOG_BYTES: usize = 32 * 1024 * 1024;
/// The size of one pipe read.
const READ_CHUNK: usize = 64 * 1024;

/// The digest of an argv (§4.4 "Digests"): `daromadar.provider.argv.v1`, field 1 `List<Str>` of the argv exactly as
/// passed to the spawner, program first (non-UTF-8 bytes replaced). The environment is never included.
pub fn argv_digest(program: &Path, args: &[OsString]) -> [u8; 32] {
    let words: Vec<String> = std::iter::once(program.as_os_str())
        .chain(args.iter().map(OsString::as_os_str))
        .map(|w| w.to_string_lossy().into_owned())
        .collect();
    let encode = || -> Result<[u8; 32], canon::CanonError> {
        let mut e = Encoder::new("daromadar.provider.argv.v1")?;
        e.field(
            1,
            Value::List(words.iter().map(|w| Value::Str(w)).collect()),
        )?;
        Ok(canon::sha256(&e.finish()))
    };
    encode().unwrap_or([0; 32])
}

/// What the task hands back to `execute`.
pub(crate) enum TaskResult {
    Done(Box<Result<TurnReceipt, ProviderError>>),
    Panicked(Box<dyn Any + Send>),
}

/// The stop bookkeeping a line handler shares with the task.
#[derive(Debug, Default)]
pub(crate) struct StopState {
    pub(crate) cause: Option<StopCause>,
    pub(crate) pending_ladder: Option<LadderKind>,
    pub(crate) terminal: bool,
    pub(crate) init_passed: bool,
    pub(crate) prompt_sent: bool,
    /// This task closed the gate itself (a stop, the terminal or exit handling).
    pub(crate) self_closed: bool,
    facts: StopFacts,
    pending_facts: Vec<StopFact>,
}

impl StopState {
    /// Records `cause` by §4.7's precedence and queues its stop fact (once per fact).
    pub(crate) fn record(&mut self, cause: StopCause) {
        if cause.replaces(self.cause) {
            self.cause = Some(cause);
        }
        let fact = match cause {
            StopCause::LockdownViolation if !self.facts.violation => StopFact::LockdownViolation,
            StopCause::Refusal if !self.facts.refusal => StopFact::Refusal,
            _ => return,
        };
        self.facts.add(fact);
        self.pending_facts.push(fact);
    }
}

pub(crate) struct AttemptTask {
    pub(crate) shared: Arc<Shared>,
    pub(crate) id: u64,
    pub(crate) latch: Arc<Latch>,
    pub(crate) events: mpsc::UnboundedSender<ProviderEvent>,
    pub(crate) orphaned: Arc<AtomicBool>,
    pub(crate) done: watch::Sender<bool>,
}

/// Removes the attempt from the registry and marks it done, also when the task itself panics.
struct Finished<'a> {
    shared: &'a Shared,
    id: u64,
    done: &'a watch::Sender<bool>,
}

impl Drop for Finished<'_> {
    fn drop(&mut self) {
        self.shared.remove_entry(self.id);
        self.done.send_replace(true);
    }
}

impl AttemptTask {
    pub(crate) async fn run(
        self,
        req: TurnRequest,
        protocol: Box<dyn CliProtocol>,
        mut result_tx: oneshot::Sender<TaskResult>,
    ) {
        let _finished = Finished {
            shared: &self.shared,
            id: self.id,
            done: &self.done,
        };
        let mut a = Attempt::new(&self, req);
        let mut protocol = Some(protocol);
        let outcome = {
            let steps = AssertUnwindSafe(a.steps(&mut protocol)).catch_unwind();
            tokio::select! {
                biased;
                r = steps => Some(r),
                () = result_tx.closed() => None,
            }
        };
        match outcome {
            Some(Ok(result)) => {
                a.cleanup().await;
                let _ = result_tx.send(TaskResult::Done(Box::new(result)));
            }
            Some(Err(payload)) => {
                self.orphaned.store(true, Ordering::SeqCst);
                let _ = result_tx.send(TaskResult::Panicked(payload));
                a.abort().await;
            }
            None => {
                self.orphaned.store(true, Ordering::SeqCst);
                a.abort().await;
            }
        }
        drop(protocol);
    }
}

type Reader = Option<Box<dyn AsyncRead + Send + Unpin>>;

struct Attempt {
    shared: Arc<Shared>,
    latch: Arc<Latch>,
    events: mpsc::UnboundedSender<ProviderEvent>,
    req: TurnRequest,
    gate: AttemptGate,
    signal_rx: watch::Receiver<TurnSignal>,
    st: StopState,
    ladder: Ladder,
    closed_before_prompt: bool,
    terminal_handled: bool,
    /// `wait` failed: the exit is unknown, so cleanup still sends the `Kill` ladder.
    wait_failed: bool,
    // resources, released by `cleanup`
    permit: Option<OwnedSemaphorePermit>,
    lock: Option<Box<dyn ProfileLockGuard>>,
    turn_dir: Option<PathBuf>,
    written: Vec<(PathBuf, bool)>,
    /// A turn-dir file write still running in its own task (see [`Attempt::write_file`]).
    in_flight: Option<tokio::task::JoinHandle<std::io::Result<()>>>,
    control: Option<Box<dyn ChildControl>>,
    stdin: Option<Box<dyn AsyncWrite + Send + Unpin>>,
    stdout: Reader,
    stderr: Reader,
    // stream state
    input: Option<Vec<u8>>,
    input_pos: usize,
    exit: Option<ExitInfo>,
    last_signal: Option<Signal>,
    spawned: bool,
    timings: TurnTimings,
    out_framer: Framer,
    out_broken: bool,
    err_framer: Framer,
    non_json: NonJsonCounter,
    out_scrub: Option<Box<dyn ChunkScrubber>>,
    err_scrub: Option<Box<dyn ChunkScrubber>>,
    out_log: Vec<u8>,
    err_log: Vec<u8>,
    out_buf: Vec<u8>,
    err_buf: Vec<u8>,
}

enum Gated {
    Go,
    Closed,
}

async fn read_some(r: &mut Reader, buf: &mut [u8]) -> std::io::Result<usize> {
    match r {
        Some(r) => r.read(buf).await,
        None => std::future::pending().await,
    }
}

async fn wait_child(c: &mut Option<Box<dyn ChildControl>>) -> std::io::Result<ExitInfo> {
    match c {
        Some(c) => c.wait().await,
        None => std::future::pending().await,
    }
}

async fn write_some(
    w: &mut Option<Box<dyn AsyncWrite + Send + Unpin>>,
    bytes: &[u8],
) -> std::io::Result<usize> {
    match w {
        Some(w) if !bytes.is_empty() => w.write(bytes).await,
        _ => std::future::pending().await,
    }
}

async fn latched(latch: &Latch) {
    while latch.get().is_none() {
        latch.notified().await;
    }
}

async fn sleep_until_opt(at: Option<Instant>) {
    match at {
        Some(at) => tokio::time::sleep_until(at).await,
        None => std::future::pending().await,
    }
}

fn io_error(what: &str, e: &std::io::Error) -> ProviderError {
    ProviderError::new(
        ProviderErrorClass::ProcessFailed,
        format!("{what}: {}", e.kind()),
    )
}

fn append_capped(log: &mut Vec<u8>, bytes: &[u8]) {
    let room = MAX_LOG_BYTES.saturating_sub(log.len());
    log.extend_from_slice(&bytes[..bytes.len().min(room)]);
}

impl Attempt {
    fn new(task: &AttemptTask, req: TurnRequest) -> Attempt {
        let t = task.shared.cfg.timings;
        Attempt {
            shared: Arc::clone(&task.shared),
            latch: Arc::clone(&task.latch),
            events: task.events.clone(),
            gate: req.gate.clone(),
            signal_rx: req.control.clone(),
            req,
            st: StopState::default(),
            ladder: Ladder::new(t.interrupt_grace_ms, t.kill_grace_ms),
            closed_before_prompt: false,
            terminal_handled: false,
            wait_failed: false,
            permit: None,
            lock: None,
            turn_dir: None,
            written: Vec::new(),
            in_flight: None,
            control: None,
            stdin: None,
            stdout: None,
            stderr: None,
            input: None,
            input_pos: 0,
            exit: None,
            last_signal: None,
            spawned: false,
            timings: TurnTimings::default(),
            out_framer: Framer::new(MAX_LINE),
            out_broken: false,
            err_framer: Framer::new(MAX_LINE),
            non_json: NonJsonCounter::default(),
            out_scrub: None,
            err_scrub: None,
            out_log: Vec::new(),
            err_log: Vec::new(),
            out_buf: vec![0; READ_CHUNK],
            err_buf: vec![0; READ_CHUNK],
        }
    }

    fn now_ms(&self) -> i64 {
        self.shared.ports.clock.now_ms()
    }

    fn closed_or_latched(&self) -> bool {
        self.gate.state() == GateState::Closed || self.latch.get().is_some()
    }

    fn busy_error() -> ProviderError {
        ProviderError::new(ProviderErrorClass::Busy, "slot_wait exceeded")
    }

    /// §4.4 step 1, the slot: FIFO, within `deadline`; ends early on a closed gate or a latched kind.
    async fn acquire_slot(&mut self, deadline: Instant) -> Result<Gated, ProviderError> {
        let acquire = Arc::clone(&self.shared.slots).acquire_owned();
        tokio::select! {
            biased;
            () = self.gate.wait_closed() => Ok(Gated::Closed),
            () = latched(&self.latch) => Ok(Gated::Closed),
            r = tokio::time::timeout_at(deadline, acquire) => match r {
                Ok(Ok(permit)) => {
                    self.permit = Some(permit);
                    self.shared.busy.send_modify(|n| *n += 1);
                    Ok(Gated::Go)
                }
                Ok(Err(_)) | Err(_) => Err(Self::busy_error()),
            },
        }
    }

    /// §4.4 step 1, the profile lock: tried every 250 ms within the same `deadline`.
    async fn acquire_lock(&mut self, deadline: Instant) -> Result<Gated, ProviderError> {
        let path = super::profile::lock_path(&self.shared.cfg.data_dir, &self.shared.cfg.provider);
        loop {
            if self.closed_or_latched() {
                return Ok(Gated::Closed);
            }
            match self
                .shared
                .ports
                .locks
                .try_lock(&path, self.shared.cfg.lock_mode)
                .await
            {
                Ok(Some(guard)) => {
                    self.lock = Some(guard);
                    return Ok(Gated::Go);
                }
                Ok(None) => {}
                Err(e) => return Err(io_error("profile lock", &e)),
            }
            let now = Instant::now();
            if now >= deadline {
                return Err(Self::busy_error());
            }
            let next = (now + Duration::from_millis(LOCK_POLL_MS)).min(deadline);
            tokio::select! {
                biased;
                () = self.gate.wait_closed() => return Ok(Gated::Closed),
                () = latched(&self.latch) => return Ok(Gated::Closed),
                () = tokio::time::sleep_until(next) => {}
            }
        }
    }

    fn facts(&self) -> AttemptFacts {
        let cfg = &self.shared.cfg;
        AttemptFacts {
            provider: cfg.provider.clone(),
            kind: cfg.kind,
            reports_tool_inventory: cfg.reports_tool_inventory,
            cause: self.st.cause,
            last_signal: self.last_signal,
            latched: self.latch.get(),
            prompt_sent: self.st.prompt_sent,
            spawned: self.spawned,
            init_passed: self.st.init_passed,
            terminal_seen: self.st.terminal,
            exit: self.exit,
            timings: self.timings,
        }
    }

    /// The closed-gate rule (§4.4): nothing more was started; `Interrupted`, `prompt_sent = false`.
    fn closed_receipt(&mut self) -> TurnReceipt {
        self.timings.ended_at_ms = self.now_ms();
        let facts = self.facts();
        let kind = interrupt_kind(self.last_signal, facts.latched);
        facts.receipt(TurnEnd::Interrupted { kind })
    }

    async fn steps(
        &mut self,
        protocol: &mut Option<Box<dyn CliProtocol>>,
    ) -> Result<TurnReceipt, ProviderError> {
        let budget = Duration::from_millis(self.shared.cfg.timings.slot_wait_ms);
        let deadline = Instant::now() + budget;
        if let Gated::Closed = self.acquire_slot(deadline).await? {
            return Ok(self.closed_receipt());
        }
        if let Gated::Closed = self.acquire_lock(deadline).await? {
            return Ok(self.closed_receipt());
        }
        let Some(p) = protocol.as_mut() else {
            return Err(ProviderError::new(
                ProviderErrorClass::Unknown,
                "no protocol",
            ));
        };
        p.check()?;
        if self.closed_or_latched() {
            return Ok(self.closed_receipt());
        }
        // step 3: the turn dir and the generated files
        let r = &self.req;
        let dir = scratch_dir(
            &self.shared.cfg.data_dir,
            r.run_id,
            r.turn_no,
            r.attempt,
            r.turn_id,
        );
        let fs = Arc::clone(&self.shared.ports.turn_dir);
        fs.create(&dir)
            .await
            .map_err(|e| io_error("turn dir", &e))?;
        self.turn_dir = Some(dir.clone());
        fs.create(&dir.join(TMP_DIR))
            .await
            .map_err(|e| io_error("turn dir", &e))?;
        let mut plan = p.plan(&self.req, &dir)?;
        if let Some(bad) = plan.files.iter().find(|f| !f.name_is_valid()) {
            let detail = format!("generated file name {:?}", bad.name);
            return Err(ProviderError::new(
                ProviderErrorClass::ProcessFailed,
                detail,
            ));
        }
        for f in std::mem::take(&mut plan.files) {
            self.write_file(dir.join(&f.name), f.bytes, f.token_bearing)
                .await
                .map_err(|e| io_error("turn file", &e))?;
        }
        // step 4: the log scrubbers
        self.out_scrub = Some(self.shared.ports.scrubber.open());
        self.err_scrub = Some(self.shared.ports.scrubber.open());
        if self.closed_or_latched() {
            return Ok(self.closed_receipt());
        }
        // steps 5 and 6: argv, the gate check, the spawn, `Spawned`, `child.pid`
        let digest = argv_digest(&plan.program, &plan.args);
        let spec = SpawnSpec {
            program: plan.program.clone(),
            args: plan.args,
            env: plan.env,
            cwd: dir.clone(),
            new_process_group: true,
            inherit_stdio: false,
        };
        let child =
            self.shared.ports.spawner.spawn(spec).await.map_err(|e| {
                ProviderError::new(ProviderErrorClass::ProcessFailed, e.to_string())
            })?;
        self.spawned = true;
        self.timings.spawned_at_ms = Some(self.now_ms());
        self.control = Some(child.control);
        self.stdin = child.stdin;
        self.stdout = child.stdout;
        self.stderr = child.stderr;
        let _ = self.events.send(ProviderEvent::Spawned {
            pid: child.pid,
            argv_digest: digest,
        });
        if let Some(pid) = child.pid {
            self.write_child_pid(&dir, pid, &plan.program).await?;
        }
        // step 7: input and stream; step 8 inside the loop
        match plan.input {
            Some(input) if !input.is_empty() => self.input = Some(input),
            _ => self.st.prompt_sent = true,
        }
        self.stream_loop(p.as_mut()).await;
        self.timings.ended_at_ms = self.now_ms();
        // the closed-gate rule's receipt, unless the adapter saw more than our own stop (a violation)
        if self.closed_before_prompt
            && !self.st.prompt_sent
            && self.st.cause == Some(StopCause::Interrupted)
        {
            return Ok(self.closed_receipt());
        }
        let facts = self.facts();
        match protocol.take() {
            Some(p) => p.finish(&facts),
            None => Err(ProviderError::new(
                ProviderErrorClass::Unknown,
                "no protocol",
            )),
        }
    }

    async fn write_child_pid(
        &mut self,
        dir: &Path,
        pid: u32,
        binary: &Path,
    ) -> Result<(), ProviderError> {
        let inspector = Arc::clone(&self.shared.ports.inspector);
        let (identity, boot_id) = match (inspector.identity(pid).await, inspector.boot_id().await) {
            // already gone: nothing is left for a boot reaper to stop
            (Ok(None), _) => return Ok(()),
            (Ok(Some(identity)), Ok(boot_id)) => (identity, boot_id),
            // without a record the boot reaper could not stop this child after a crash (spec 14 R-01): fail closed
            (Err(e), _) | (_, Err(e)) => {
                self.st.record(StopCause::Interrupted);
                return Err(io_error("child identity", &e));
            }
        };
        let record = ChildPidRecord {
            pid,
            pgid: pid,
            spawned_at_ms: self.timings.spawned_at_ms.unwrap_or_default(),
            boot_id,
            start_time: identity.start_time,
            exe: identity.exe,
            binary: binary.to_path_buf(),
        };
        let text = record.to_toml();
        if text.is_empty() {
            self.st.record(StopCause::Interrupted);
            return Err(ProviderError::new(
                ProviderErrorClass::ProcessFailed,
                "child.pid: a path is not UTF-8",
            ));
        }
        let written = self
            .write_file(dir.join(CHILD_PID), text.into_bytes(), false)
            .await;
        written.map_err(|e| {
            self.st.record(StopCause::Interrupted);
            io_error("turn file", &e)
        })
    }

    /// Writes one turn-dir file (0600). The path is recorded before the write starts, and the write runs in a task
    /// of its own, which a dropped `execute_turn` future cannot cut short (`FsTurnDir`'s blocking write finishes in
    /// any case); [`Attempt::cleanup`] waits for a write still in flight before it removes the files, so no file,
    /// the token-bearing one included, is left behind (§4.4 step 9). A file whose write failed is removed as well.
    async fn write_file(
        &mut self,
        path: PathBuf,
        bytes: Vec<u8>,
        token_bearing: bool,
    ) -> std::io::Result<()> {
        self.written.push((path.clone(), token_bearing));
        let fs = Arc::clone(&self.shared.ports.turn_dir);
        let write = self.in_flight.insert(tokio::spawn(async move {
            fs.write_private(&path, &bytes).await
        }));
        let result = write
            .await
            .unwrap_or_else(|e| Err(std::io::Error::other(e)));
        self.in_flight = None;
        result
    }

    /// The one function that signals the process group: the gate closes first, and nothing is awaited before the
    /// signal (§4.6a). After the reap nothing is sent, because the pid could be reused.
    async fn signal(&mut self, sig: Signal) {
        self.gate.close();
        self.st.self_closed = true;
        self.last_signal = Some(sig);
        if self.exit.is_none()
            && let Some(control) = self.control.as_mut()
        {
            let _ = super::close_gate_then_signal(&self.gate, control.as_mut(), sig).await;
        }
    }

    async fn run_steps(&mut self, steps: Vec<LadderStep>) {
        for step in steps {
            match step {
                LadderStep::Signal(sig) => self.signal(sig).await,
                LadderStep::CloseStdin => self.stdin = None,
            }
        }
    }

    /// Starts or hardens the ladder; before a passed init of a provider with a tool inventory only `Kill` (§4.7).
    async fn request_ladder(&mut self, kind: LadderKind) {
        if self.exit.is_some() {
            return;
        }
        let kind = if self.shared.cfg.reports_tool_inventory && !self.st.init_passed {
            LadderKind::Kill
        } else {
            kind
        };
        let steps = self.ladder.request(kind, Instant::now());
        self.run_steps(steps).await;
    }

    /// Applies what a handler, a timer or an interrupt recorded: the gate, the ladder, the terminal event, the facts.
    async fn apply(&mut self, timers: &mut Timers) {
        if self.st.init_passed {
            timers.init_passed();
        }
        if let Some(kind) = self.st.pending_ladder.take() {
            self.request_ladder(kind).await;
        }
        if self.st.terminal && !std::mem::replace(&mut self.terminal_handled, true) {
            let now = Instant::now();
            if self.ladder.started() {
                let steps = self.ladder.on_terminal(now);
                self.run_steps(steps).await;
            } else {
                self.stdin = None;
                timers.on_terminal(now, EXIT_AFTER_RESULT_MS);
            }
        }
        for fact in std::mem::take(&mut self.st.pending_facts) {
            let _ = self.events.send(ProviderEvent::StopFact(fact));
        }
    }

    fn stop(&mut self, cause: StopCause, kind: LadderKind) {
        self.gate.close();
        self.st.self_closed = true;
        self.st.record(cause);
        self.st.pending_ladder = Some(match self.st.pending_ladder {
            Some(LadderKind::Kill) => LadderKind::Kill,
            _ => kind,
        });
    }

    fn handle_line(&mut self, p: &mut dyn CliProtocol, raw: &[u8]) {
        let parsed: Option<serde_json::Value> = serde_json::from_slice(raw).ok();
        let line = match &parsed {
            Some(value) => StdoutLine::Json { value, raw },
            None => {
                if self.non_json.bump() {
                    self.stop(StopCause::ProtocolError, LadderKind::Kill);
                }
                StdoutLine::NonJson { raw }
            }
        };
        let now_ms = self.now_ms();
        let mut cx = Cx {
            gate: &self.gate,
            events: &self.events,
            st: &mut self.st,
            now_ms,
        };
        p.on_stdout(line, &mut cx);
    }

    async fn on_stdout_chunk(
        &mut self,
        p: &mut dyn CliProtocol,
        timers: &mut Timers,
        chunk: &[u8],
    ) {
        if self.timings.first_output_at_ms.is_none() {
            self.timings.first_output_at_ms = Some(self.now_ms());
        }
        if let Some(s) = self.out_scrub.as_mut() {
            let safe = s.push(chunk);
            append_capped(&mut self.out_log, &safe);
        }
        if self.out_broken {
            return;
        }
        match self.out_framer.push(chunk) {
            Ok(lines) => {
                for line in lines {
                    timers.on_line(Instant::now());
                    self.handle_line(p, &line);
                    self.apply(timers).await;
                }
            }
            Err(_) => {
                self.out_broken = true;
                self.stop(StopCause::ProtocolError, LadderKind::Kill);
                self.apply(timers).await;
            }
        }
    }

    async fn on_stdout_read(
        &mut self,
        p: &mut dyn CliProtocol,
        timers: &mut Timers,
        r: std::io::Result<usize>,
    ) {
        match r {
            Ok(0) | Err(_) => {
                self.stdout = None;
                if r.is_err() {
                    self.stop(StopCause::ProtocolError, LadderKind::Kill);
                } else if let Some(rest) = self.out_framer.finish().filter(|_| !self.out_broken) {
                    self.handle_line(p, &rest);
                }
                self.apply(timers).await;
            }
            Ok(n) => {
                let chunk = self.out_buf[..n].to_vec();
                self.on_stdout_chunk(p, timers, &chunk).await;
            }
        }
    }

    async fn on_stderr_read(
        &mut self,
        p: &mut dyn CliProtocol,
        timers: &mut Timers,
        r: std::io::Result<usize>,
    ) {
        let n = match r {
            Ok(n) if n > 0 => n,
            _ => {
                self.stderr = None;
                if let Some(rest) = self.err_framer.finish() {
                    self.handle_stderr_line(p, &rest);
                }
                self.apply(timers).await;
                return;
            }
        };
        let chunk = self.err_buf[..n].to_vec();
        if let Some(s) = self.err_scrub.as_mut() {
            let safe = s.push(&chunk);
            append_capped(&mut self.err_log, &safe);
        }
        for line in self.err_framer.push_lossy(&chunk) {
            self.handle_stderr_line(p, &line);
        }
        self.apply(timers).await;
    }

    fn handle_stderr_line(&mut self, p: &mut dyn CliProtocol, line: &[u8]) {
        let now_ms = self.now_ms();
        let mut cx = Cx {
            gate: &self.gate,
            events: &self.events,
            st: &mut self.st,
            now_ms,
        };
        p.on_stderr(line, &mut cx);
    }

    /// The process exited: the gate closes (an exit before init closes it too, §5.5 rule 5), no timer is left, and the
    /// pipes are drained for at most `kill_grace`.
    fn on_exit(&mut self, r: std::io::Result<ExitInfo>, timers: &mut Timers) -> Instant {
        match r {
            Ok(exit) => self.exit = Some(exit),
            Err(_) => self.wait_failed = true,
        }
        self.gate.close();
        self.st.self_closed = true;
        self.ladder.on_exit();
        timers.on_exit();
        Instant::now() + Duration::from_millis(self.shared.cfg.timings.kill_grace_ms)
    }

    /// An interrupt latched a kind: `Interrupted` with that ladder; before the prompt the closed-gate rule, `Kill`.
    async fn on_latch(&mut self, timers: &mut Timers) {
        let Some(kind) = self.latch.get() else {
            return;
        };
        if self.exit.is_some() || self.wait_failed {
            return;
        }
        if self.st.terminal {
            // the result arrived: its end stands (§4.4 step 8); the interrupt only reaps the process now
            self.st.record(StopCause::ReapAfterResult);
            self.st.pending_ladder = Some(LadderKind::Kill);
            self.apply(timers).await;
            return;
        }
        let ladder = if self.st.prompt_sent {
            LadderKind::from_interrupt(kind)
        } else {
            self.closed_before_prompt = true;
            self.input = None;
            LadderKind::Kill
        };
        self.stop(StopCause::Interrupted, ladder);
        self.apply(timers).await;
    }

    /// The gate closed. Our own close changes nothing; a latched kind is an interrupt; otherwise somebody else closed
    /// it (§4.6a): before the prompt the closed-gate rule, after a passed deadline the deadline stop, else the
    /// process is `Interrupted` without a signal until `interrupt(..)` comes.
    async fn on_gate_closed(&mut self, timers: &mut Timers) {
        if self.latch.get().is_some() {
            return self.on_latch(timers).await;
        }
        if self.st.self_closed || self.st.terminal || self.exit.is_some() {
            return;
        }
        if !self.st.prompt_sent {
            self.closed_before_prompt = true;
            self.input = None;
            self.stop(StopCause::Interrupted, LadderKind::Kill);
        } else if self.now_ms() >= self.req.limits.deadline_ms {
            self.stop(StopCause::Deadline, LadderKind::Graceful);
        } else {
            self.st.self_closed = true;
            self.st.record(StopCause::Interrupted);
        }
        self.apply(timers).await;
    }

    fn on_written(&mut self, w: std::io::Result<usize>, timers: &mut Timers) {
        let done = match (w, self.input.as_ref()) {
            (Ok(n), Some(input)) if n > 0 => {
                self.input_pos += n;
                self.input_pos >= input.len()
            }
            _ => {
                // a failed (or zero-length) write: the vendor did not get the prompt; its exit decides the end
                self.input = None;
                self.stdin = None;
                return;
            }
        };
        if done {
            self.input = None;
            self.st.prompt_sent = true;
            if self.shared.cfg.reports_tool_inventory && !self.st.init_passed {
                timers.start_startup(Instant::now());
            }
        }
    }

    /// Reads what stdout already holds, so a late daemon does not blame the vendor for a missing init (§4.8).
    async fn drain_ready_stdout(&mut self, p: &mut dyn CliProtocol, timers: &mut Timers) {
        tokio::task::yield_now().await;
        while self.stdout.is_some() {
            let r = {
                let (stdout, buf) = (&mut self.stdout, &mut self.out_buf);
                read_some(stdout, buf).now_or_never()
            };
            match r {
                Some(r) => self.on_stdout_read(p, timers, r).await,
                None => break,
            }
        }
    }

    async fn on_timers(&mut self, p: &mut dyn CliProtocol, timers: &mut Timers) {
        let now = Instant::now();
        let mut fired = timers.due(now);
        if fired.contains(&Fired::Startup) {
            self.drain_ready_stdout(p, timers).await;
            if self.st.init_passed || self.exit.is_some() {
                fired.retain(|f| *f != Fired::Startup);
            }
        }
        for f in fired {
            match f {
                Fired::Deadline => self.stop(StopCause::Deadline, LadderKind::Graceful),
                Fired::Idle => self.stop(StopCause::Idle, LadderKind::Graceful),
                Fired::PauseGrace => self.stop(StopCause::PauseGrace, LadderKind::Graceful),
                Fired::Startup => {
                    // after a terminal event (an error result before init) the end stays the result's (§4.8)
                    let cause = if self.st.terminal {
                        StopCause::ReapAfterResult
                    } else {
                        StopCause::Startup
                    };
                    self.gate.close();
                    self.st.self_closed = true;
                    self.st.record(cause);
                    if !self.ladder.started() {
                        self.st.pending_ladder = Some(LadderKind::Kill);
                    }
                }
                Fired::AfterTerminal => {
                    self.st.record(StopCause::ReapAfterResult);
                    self.st.pending_ladder = Some(LadderKind::Kill);
                }
            }
        }
        self.apply(timers).await;
        let steps = self.ladder.due(now);
        self.run_steps(steps).await;
    }

    /// §4.4 steps 7 and 8: input, stream, timers and ladder, until the child was reaped and its pipes drained.
    async fn stream_loop(&mut self, p: &mut dyn CliProtocol) {
        let now = Instant::now();
        let limits = self.req.limits;
        let deadline_in =
            u64::try_from(limits.deadline_ms.saturating_sub(self.now_ms())).unwrap_or(0);
        let mut timers = Timers::new(
            now,
            deadline_in,
            limits.idle_timeout_ms,
            limits.startup_timeout_ms,
            self.shared.cfg.timings.pause_grace_ms,
        );
        let s = *self.signal_rx.borrow_and_update();
        timers.on_signal(now, s.inflight_calls, s.paused || s.asked_user);
        if self.st.prompt_sent && self.shared.cfg.reports_tool_inventory {
            // the prompt went with the spawn (no input line): the startup limit runs from now
            timers.start_startup(now);
        }
        let mut signal_open = true;
        let mut gate_seen = false;
        let mut drain_until: Option<Instant> = None;
        loop {
            if (self.exit.is_some() || self.wait_failed)
                && self.stdout.is_none()
                && self.stderr.is_none()
            {
                break;
            }
            if self.input.is_some() && self.closed_or_latched() {
                if self.latch.get().is_none() && self.st.self_closed {
                    // our own stop before the prompt: the prompt is not written (§4.6 step 1)
                    self.input = None;
                } else {
                    gate_seen = true;
                    self.on_gate_closed(&mut timers).await;
                }
            }
            let next = [timers.next(), self.ladder.next_at(), drain_until]
                .into_iter()
                .flatten()
                .min();
            let writing = self.input.is_some() && self.st.cause.is_none();
            let pending: &[u8] = self
                .input
                .as_deref()
                .map_or(&[], |i| &i[self.input_pos.min(i.len())..]);
            tokio::select! {
                biased;
                r = read_some(&mut self.stdout, &mut self.out_buf), if self.stdout.is_some() => {
                    self.on_stdout_read(p, &mut timers, r).await;
                }
                r = read_some(&mut self.stderr, &mut self.err_buf), if self.stderr.is_some() => {
                    self.on_stderr_read(p, &mut timers, r).await;
                }
                r = wait_child(&mut self.control), if self.exit.is_none() && !self.wait_failed => {
                    drain_until = Some(self.on_exit(r, &mut timers));
                }
                () = self.latch.notified() => self.on_latch(&mut timers).await,
                () = self.gate.wait_closed(), if !gate_seen => {
                    gate_seen = true;
                    self.on_gate_closed(&mut timers).await;
                }
                r = self.signal_rx.changed(), if signal_open => {
                    if r.is_err() {
                        signal_open = false;
                    } else {
                        let s = *self.signal_rx.borrow_and_update();
                        timers.on_signal(Instant::now(), s.inflight_calls, s.paused || s.asked_user);
                    }
                }
                w = write_some(&mut self.stdin, pending), if writing => self.on_written(w, &mut timers),
                () = sleep_until_opt(next), if next.is_some() => {
                    if drain_until.is_some_and(|at| at <= Instant::now()) {
                        self.stdout = None;
                        self.stderr = None;
                    }
                    self.on_timers(p, &mut timers).await;
                }
            }
        }
        if let Some(stdin) = self.stdin.as_mut() {
            let _ = stdin.shutdown().await;
        }
        self.stdin = None;
    }

    /// The `execute_turn` future is gone (dropped, or the adapter panicked): `Interrupted`, gate closed, then
    /// [`Attempt::cleanup`] with its `Kill` ladder.
    async fn abort(&mut self) {
        self.st.record(StopCause::Interrupted);
        self.gate.close();
        self.st.self_closed = true;
        self.cleanup().await;
    }

    /// Step 9 for whatever this attempt holds: a live child gets the `Kill` ladder and is reaped; then the logs are
    /// written, the profile lock and then the slot released, and the generated files and `child.pid` removed,
    /// token-bearing files first. Safe to call more than once.
    async fn cleanup(&mut self) {
        if self.exit.is_none() && self.control.is_some() {
            self.stdin = None;
            // the `Kill` ladder, continued where a running one stands: SIGTERM unless it was sent, then SIGKILL
            // `kill_grace` after the SIGTERM
            let grace = Duration::from_millis(self.shared.cfg.timings.kill_grace_ms);
            let kill_at = match self.last_signal {
                Some(Signal::Kill) => None,
                Some(Signal::Term) => Some(self.ladder.next_at().unwrap_or_else(Instant::now)),
                _ => {
                    self.signal(Signal::Term).await;
                    Some(Instant::now() + grace)
                }
            };
            let exit = match kill_at {
                None => wait_child(&mut self.control).await,
                Some(at) => {
                    match tokio::time::timeout_at(at, wait_child(&mut self.control)).await {
                        Ok(Ok(exit)) => Ok(exit),
                        // still running, or its exit cannot be read: SIGKILL at `kill_grace`
                        _ => {
                            tokio::time::sleep_until(at).await;
                            self.signal(Signal::Kill).await;
                            wait_child(&mut self.control).await
                        }
                    }
                }
            };
            self.exit = Some(exit.unwrap_or_default());
        }
        self.control = None;
        self.stdout = None;
        self.stderr = None;
        let fs = Arc::clone(&self.shared.ports.turn_dir);
        if let (Some(dir), true) = (self.turn_dir.clone(), self.spawned) {
            let mut out = std::mem::take(&mut self.out_log);
            if let Some(s) = self.out_scrub.take() {
                append_capped(&mut out, &s.finish());
            }
            let mut err = std::mem::take(&mut self.err_log);
            if let Some(s) = self.err_scrub.take() {
                append_capped(&mut err, &s.finish());
            }
            let _ = fs.write_private(&dir.join(STREAM_LOG), &out).await;
            let _ = fs.write_private(&dir.join(STDERR_LOG), &err).await;
        }
        self.lock = None;
        if self.permit.take().is_some() {
            self.shared.busy.send_modify(|n| *n = n.saturating_sub(1));
        }
        // a write that a dropped future left running ends first, so its file exists when it is removed
        if let Some(write) = self.in_flight.take() {
            let _ = write.await;
        }
        // token-bearing files first, `child.pid` last (it was written last, with no token)
        let mut files = std::mem::take(&mut self.written);
        files.sort_by_key(|(path, token)| {
            (
                !*token,
                path.file_name() == Some(std::ffi::OsStr::new(CHILD_PID)),
            )
        });
        for (path, _) in &files {
            let _ = fs.remove_all(path).await;
        }
    }
}
