//! The shared CLI machinery of spec 05 §4: profiles, environment, turn dir, binary resolution, the spawn sequence
//! with its owning task, stream framing, the attempt gate's close-before-signal rule, the interrupt ladder, the
//! timers and the boot reaper.
//!
//! A provider adapter (`claude` at M2; `codex`, `agy` at M6) implements [`CliProtocol`]: its argv, environment
//! additions, generated files and input ([`SpawnPlan`]), how it reads each stdout and stderr line, and how it builds
//! the receipt. [`CliMachinery`] does the rest of §4.4 for it:
//!
//! 1. the provider's concurrency slot (FIFO, `slot_wait`), then the profile lock (polled every 250 ms in the same
//!    budget); both waits end early when the attempt's gate closes or `interrupt(..)` latches a kind;
//! 2. the adapter's certification and login check ([`CliProtocol::check`]);
//! 3. the turn dir (0700, empty, `tmp/`) and the generated files (0600);
//! 4. one log scrubber each for stdout and stderr;
//! 5. argv and environment from the adapter;
//! 6. the gate check, the spawn into a new process group, `Spawned`, and `child.pid`;
//! 7. the input (the gate is checked once more right before it), then the stream: framing, the adapter's line
//!    handling, the timers of §4.8 and §4.9, the ladder of §4.7;
//! 8. after the terminal event: stdin closed, the exit awaited at most 10 s (before a passed init at most until the
//!    startup limit), else the `Kill` ladder;
//! 9. the receipt; the profile lock, then the slot, released only after the child was reaped; the generated files
//!    removed, token-bearing first, and `child.pid` with them.
//!
//! The child, the slot and the lock belong to a task of this module, not to the `execute_turn` future: when that
//! future is dropped or panics, the task closes the gate, runs the `Kill` ladder and does step 9 (§4.4). Every signal
//! to the process group goes through one function that closes the gate first, with nothing awaited in between
//! (§4.6a).

pub mod binary;
pub mod env;
pub mod profile;
pub mod reaper;
mod spawn;
pub mod stop;
pub mod stream;
mod timers;
pub mod turn_dir;

#[cfg(test)]
pub(crate) mod tests;

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

use daromadar_types::dispatch::{AttemptGate, GateState};
use daromadar_types::{Clock, EpochMs, ProviderId};
use tokio::sync::{Notify, Semaphore, mpsc, watch};

use crate::events::{ProviderEvent, ProviderEventSink};
use crate::harness::InterruptKind;
use crate::ports::{
    ChildControl, LockMode, LogScrubber, ProcessInspector, ProcessSpawner, ProfileLocks, Signal,
    TurnDir,
};
use crate::types::{
    ExitInfo, InitGateOutcome, ProviderError, ProviderErrorClass, ProviderKind, TurnAttemptRef,
    TurnEnd, TurnReceipt, TurnRequest, TurnTimings,
};

pub use spawn::argv_digest;
pub use stop::{LadderKind, StopCause};
pub use stream::StdoutLine;
pub use turn_dir::GeneratedFile;

/// The injected ports the machinery runs on (§3.2): the `system` module's implementations in production, the
/// `fakes` in tests.
#[derive(Clone)]
pub struct CliPorts {
    /// Spawns vendor processes.
    pub spawner: Arc<dyn ProcessSpawner>,
    /// Turn dirs and profile roots.
    pub turn_dir: Arc<dyn TurnDir>,
    /// The profile locks.
    pub locks: Arc<dyn ProfileLocks>,
    /// Process identities for `child.pid` and the boot reaper.
    pub inspector: Arc<dyn ProcessInspector>,
    /// Scrubs the raw stream logs.
    pub scrubber: Arc<dyn LogScrubber>,
    /// Wall-clock time (epoch timestamps); the timers run on `tokio::time`.
    pub clock: Arc<dyn Clock>,
}

impl std::fmt::Debug for CliPorts {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CliPorts").finish_non_exhaustive()
    }
}

/// The `routing.toml [defaults]` durations the machinery owns (§4.4, §4.7, §4.9), in ms. The turn deadline, idle and
/// startup limits come with each [`TurnRequest`] (`TurnLimits`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CliTimings {
    /// `slot_wait`: the budget of the slot and the lock wait together.
    pub slot_wait_ms: u64,
    /// `pause_grace`.
    pub pause_grace_ms: u64,
    /// `interrupt_grace`: SIGINT to the next step.
    pub interrupt_grace_ms: u64,
    /// `kill_grace`: SIGTERM to SIGKILL.
    pub kill_grace_ms: u64,
}

impl Default for CliTimings {
    /// The template values of §11: 10 min, 30 s, 10 s, 5 s.
    fn default() -> CliTimings {
        CliTimings {
            slot_wait_ms: 600_000,
            pause_grace_ms: 30_000,
            interrupt_grace_ms: 10_000,
            kill_grace_ms: 5_000,
        }
    }
}

/// How often a held profile lock is tried again (§4.4 step 1).
pub const LOCK_POLL_MS: u64 = 250;
/// How long the exit is awaited after the terminal event and the close of stdin (§4.4 step 8).
pub const EXIT_AFTER_RESULT_MS: u64 = 10_000;

/// One CLI provider's machinery configuration.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CliConfig {
    /// The provider.
    pub provider: ProviderId,
    /// Its kind.
    pub kind: ProviderKind,
    /// `capabilities().reports_tool_inventory`: the startup limit and "only `Kill` before init" apply (§4.7, §4.8).
    pub reports_tool_inventory: bool,
    /// `<data>`: turn dirs and the profile lock live under `<data>/run/`.
    pub data_dir: PathBuf,
    /// `max_concurrent_turns` (the slot count; at least 1).
    pub max_concurrent_turns: u32,
    /// The lock mode of a turn ([`profile::turn_lock_mode`]).
    pub lock_mode: LockMode,
    /// The ladder, pause and wait durations.
    pub timings: CliTimings,
}

/// What a provider adapter does inside one attempt (§5 to §7). Called from the attempt's task, one call at a time.
pub trait CliProtocol: Send + 'static {
    /// §4.4 step 2: certification and login state from the cached provider status. No spawn. An `Err` returns from
    /// `execute_turn` unchanged (nothing reached the vendor).
    fn check(&mut self) -> Result<(), ProviderError> {
        Ok(())
    }

    /// §4.4 steps 3 and 5: argv, environment, generated files and input of this attempt, in the turn dir `turn_dir`
    /// (which exists, empty but for `tmp/`).
    ///
    /// # Errors
    ///
    /// Returned from `execute_turn` unchanged.
    fn plan(&mut self, req: &TurnRequest, turn_dir: &Path) -> Result<SpawnPlan, ProviderError>;

    /// One complete stdout line (§4.5). Called in the stdout reader: [`Cx::open_gate`] opens the gate synchronously
    /// here (§4.6a).
    fn on_stdout(&mut self, line: StdoutLine<'_>, cx: &mut Cx<'_>);

    /// One stderr line, for the provider's stderr classifier (§4.5). Its text never enters the transcript.
    fn on_stderr(&mut self, line: &[u8], cx: &mut Cx<'_>) {
        let _ = (line, cx);
    }

    /// §4.4 step 9: the receipt, or an `Err` when nothing reached the vendor (§2). Called after the child was
    /// reaped. [`AttemptFacts::receipt`] fills the fields the machinery knows.
    ///
    /// # Errors
    ///
    /// Returned from `execute_turn` unchanged.
    fn finish(self: Box<Self>, facts: &AttemptFacts) -> Result<TurnReceipt, ProviderError>;
}

/// What the adapter asks the machinery to spawn (§4.4 steps 3, 5, 7).
#[derive(Clone)]
pub struct SpawnPlan {
    /// The resolved vendor binary (§4.3), absolute.
    pub program: PathBuf,
    /// The arguments, program not included. Never a credential (spec 14 INV-19).
    pub args: Vec<OsString>,
    /// The complete environment ([`env::child_env`]).
    pub env: BTreeMap<OsString, OsString>,
    /// The generated files, written 0600 before the spawn.
    pub files: Vec<GeneratedFile>,
    /// Written to stdin right after the spawn (Claude's one input line, §5.4); the gate is checked right before.
    pub input: Option<Vec<u8>>,
}

impl std::fmt::Debug for SpawnPlan {
    /// The environment's names and the sizes only: a value or the input may hold a secret or the prompt (INV-02).
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SpawnPlan")
            .field("program", &self.program)
            .field("args", &self.args)
            .field("env_names", &self.env.keys().collect::<Vec<_>>())
            .field("files", &self.files)
            .field("input_len", &self.input.as_ref().map(Vec::len))
            .finish()
    }
}

/// The one function that signals a turn's process group (§4.6a): it closes the attempt's gate first and awaits
/// nothing before the signal, so no database write or event can stand in front of it.
pub(crate) async fn close_gate_then_signal(
    gate: &AttemptGate,
    control: &mut dyn ChildControl,
    sig: Signal,
) -> std::io::Result<()> {
    gate.close();
    control.signal_group(sig).await
}

/// The facts of one attempt that the machinery observed, handed to [`CliProtocol::finish`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AttemptFacts {
    /// The provider.
    pub provider: ProviderId,
    /// Its kind.
    pub kind: ProviderKind,
    /// Whether the provider reports a tool inventory.
    pub reports_tool_inventory: bool,
    /// Why this daemon stopped the turn, after §4.7's precedence; `None` when it stopped nothing.
    pub cause: Option<StopCause>,
    /// The last signal sent to the process group.
    pub last_signal: Option<Signal>,
    /// The strongest kind `interrupt(..)` latched.
    pub latched: Option<InterruptKind>,
    /// The input was written completely.
    pub prompt_sent: bool,
    /// A process was spawned.
    pub spawned: bool,
    /// The adapter opened the gate ([`Cx::open_gate`]).
    pub init_passed: bool,
    /// The adapter reported the terminal event ([`Cx::terminal`]).
    pub terminal_seen: bool,
    /// How the process ended.
    pub exit: Option<ExitInfo>,
    /// Spawn, first output and end.
    pub timings: TurnTimings,
}

impl AttemptFacts {
    /// The end the machinery decides, if any: §4.7's stop mapping when it stopped the turn, else the exit mapping of
    /// §4.7 for a process that failed without a terminal event. `None` leaves the end to the adapter's result.
    /// `terminal_success` and `result_end` feed the pause-grace and reap-after-result rows.
    pub fn machinery_end(
        &self,
        terminal_success: bool,
        result_end: Option<TurnEnd>,
    ) -> Option<TurnEnd> {
        match self.cause {
            Some(cause) => Some(stop::stopped_end(
                cause,
                self.last_signal,
                self.latched,
                terminal_success,
                result_end,
            )),
            None => stop::unstopped_exit_end(self.exit, self.terminal_seen),
        }
    }

    /// A receipt with `end` and the fields the machinery knows (provider, kind, `prompt_sent`, exit, timings); the
    /// adapter fills the rest. `init_gate` is `NotReached` for a provider with a tool inventory and `NotApplicable`
    /// otherwise; usage is all `Unavailable`.
    pub fn receipt(&self, end: TurnEnd) -> TurnReceipt {
        TurnReceipt {
            provider: self.provider.clone(),
            kind: self.kind,
            vendor_version: None,
            model_reported: None,
            effort_applied: false,
            vendor_session: None,
            end,
            prompt_sent: self.prompt_sent,
            refusal_seen: false,
            lockdown: None,
            init_gate: if self.reports_tool_inventory {
                InitGateOutcome::NotReached
            } else {
                InitGateOutcome::NotApplicable
            },
            final_text: None,
            structured_output: None,
            usage: daromadar_types::Usage::default(),
            usage_snapshot: None,
            transcript_items: Vec::new(),
            rate_limits: Vec::new(),
            timings: self.timings,
            exit: self.exit,
            compactions: 0,
            native_denials: 0,
            model_requests: 0,
        }
    }
}

/// What a line handler may do (§4.6, §4.6a, §4.7), and what it may read about the attempt.
pub struct Cx<'a> {
    gate: &'a AttemptGate,
    events: &'a mpsc::UnboundedSender<ProviderEvent>,
    st: &'a mut spawn::StopState,
    now_ms: EpochMs,
}

impl std::fmt::Debug for Cx<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Cx")
            .field("gate", &self.gate.state())
            .field("cause", &self.st.cause)
            .finish_non_exhaustive()
    }
}

impl Cx<'_> {
    /// Emits an event to the turn's sink (in order, never blocking).
    pub fn emit(&mut self, event: ProviderEvent) {
        let _ = self.events.send(event);
    }

    /// The init gate passed (§4.6a duty 1): opens the attempt's gate synchronously, then emits `GatePassed`. A gate
    /// that somebody closed stays closed (`open` after `close` does nothing); then nothing is emitted and `false` is
    /// returned.
    pub fn open_gate(&mut self) -> bool {
        self.gate.open();
        let open = self.gate.state() == GateState::Open;
        if open {
            self.st.init_passed = true;
            self.emit(ProviderEvent::GatePassed);
        }
        open
    }

    /// Stops the turn for `cause` with the `kind` ladder (before a passed init of a provider with a tool inventory
    /// always `Kill`, §4.7). The gate closes now; the first signal follows before the next line is read. The cause is
    /// recorded by §4.7's precedence.
    pub fn stop(&mut self, cause: StopCause, kind: LadderKind) {
        self.gate.close();
        self.st.self_closed = true;
        self.st.record(cause);
        self.st.pending_ladder = Some(match self.st.pending_ladder {
            Some(LadderKind::Kill) => LadderKind::Kill,
            _ => kind,
        });
    }

    /// Records `cause` and closes the gate without a signal (an init that fails without a violation and reads on,
    /// §5.5 rule 2). The startup limit and the reap after the terminal event still end the process.
    pub fn record_stop(&mut self, cause: StopCause) {
        self.gate.close();
        self.st.self_closed = true;
        self.st.record(cause);
    }

    /// Closes the gate without a cause and without a signal (an error result before init, §5.5 rule 5).
    pub fn close_gate(&mut self) {
        self.gate.close();
        self.st.self_closed = true;
    }

    /// The terminal event (`result`) arrived: stdin is closed and the exit awaited (§4.4 step 8, §4.7 Graceful step
    /// 2).
    pub fn terminal(&mut self) {
        self.st.terminal = true;
    }

    /// The cause recorded so far, also by the machinery itself (an interrupt, a timer, a framing error).
    pub fn stop_cause(&self) -> Option<StopCause> {
        self.st.cause
    }

    /// Whether the attempt's gate is closed, by anyone.
    pub fn gate_closed(&self) -> bool {
        self.gate.state() == GateState::Closed
    }

    /// Whether this attempt's gate was opened by [`Cx::open_gate`].
    pub fn init_passed(&self) -> bool {
        self.st.init_passed
    }

    /// Whether the input was written completely.
    pub fn prompt_sent(&self) -> bool {
        self.st.prompt_sent
    }

    /// Now, from the injected clock.
    pub fn now_ms(&self) -> EpochMs {
        self.now_ms
    }
}

/// The strongest kind `interrupt(..)` latched for one attempt, and a wake-up for its task.
#[derive(Debug, Default)]
pub(crate) struct Latch {
    kind: Mutex<Option<InterruptKind>>,
    notify: Notify,
}

impl Latch {
    /// Latches `kind`; a latched `Kill` stays.
    fn set(&self, kind: InterruptKind) {
        let mut k = self.kind.lock().unwrap_or_else(PoisonError::into_inner);
        if *k != Some(InterruptKind::Kill) {
            *k = Some(kind);
        }
    }

    /// Wakes the attempt's task (a wake-up given before it waits is kept).
    fn wake(&self) {
        self.notify.notify_one();
    }

    pub(crate) fn get(&self) -> Option<InterruptKind> {
        *self.kind.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub(crate) async fn notified(&self) {
        self.notify.notified().await;
    }
}

/// One live attempt in the registry, for `interrupt(..)`.
#[derive(Debug)]
struct Entry {
    id: u64,
    key: TurnAttemptRef,
    gate: AttemptGate,
    latch: Arc<Latch>,
    /// Set once the `execute_turn` future is gone (dropped or panicked).
    orphaned: Arc<AtomicBool>,
    /// Set once the process group was reaped and step 9 is done.
    done: watch::Receiver<bool>,
}

/// What `interrupt(..)` needs of one registry entry, taken out of the lock.
struct EntryHandle {
    latch: Arc<Latch>,
    gate: AttemptGate,
    orphaned: Arc<AtomicBool>,
    done: watch::Receiver<bool>,
}

#[derive(Debug)]
pub(crate) struct Shared {
    ports: CliPorts,
    cfg: CliConfig,
    slots: Arc<Semaphore>,
    busy: watch::Sender<u32>,
    entries: Mutex<Vec<Entry>>,
    next_id: Mutex<u64>,
}

/// The machinery of one CLI provider: its slot, its attempts and its ports. Cloning shares them.
#[derive(Clone, Debug)]
pub struct CliMachinery {
    shared: Arc<Shared>,
}

impl CliMachinery {
    /// A machinery with `cfg.max_concurrent_turns` slots (at least 1).
    pub fn new(ports: CliPorts, cfg: CliConfig) -> CliMachinery {
        let slots = usize::try_from(cfg.max_concurrent_turns.max(1)).unwrap_or(1);
        CliMachinery {
            shared: Arc::new(Shared {
                ports,
                cfg,
                slots: Arc::new(Semaphore::new(slots)),
                busy: watch::Sender::new(0),
                entries: Mutex::new(Vec::new()),
                next_id: Mutex::new(0),
            }),
        }
    }

    /// The configuration.
    pub fn config(&self) -> &CliConfig {
        &self.shared.cfg
    }

    /// Runs one attempt (§4.4) with `protocol` and relays its events to `sink`. Dropping the returned future, or a
    /// panic in it, leaves the cleanup to the attempt's task: gate closed, `Kill` ladder, step 9. A panic in the
    /// adapter is raised here again.
    ///
    /// # Errors
    ///
    /// `Busy` when the slot or the lock wait ran out; `ProcessFailed` when the turn dir or a file could not be
    /// written, the profile lock could not be opened, or the spawn failed; an `Err` from the adapter's `check`, `plan`
    /// or `finish`.
    pub async fn execute(
        &self,
        req: TurnRequest,
        protocol: Box<dyn CliProtocol>,
        sink: &dyn ProviderEventSink,
    ) -> Result<TurnReceipt, ProviderError> {
        let (events_tx, mut events_rx) = mpsc::unbounded_channel();
        let (result_tx, mut result_rx) = tokio::sync::oneshot::channel();
        let latch = Arc::new(Latch::default());
        let orphaned = Arc::new(AtomicBool::new(false));
        let (done_tx, done_rx) = watch::channel(false);
        let id = {
            let mut n = self
                .shared
                .next_id
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            *n += 1;
            *n
        };
        self.shared
            .entries
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(Entry {
                id,
                key: TurnAttemptRef {
                    run_id: req.run_id,
                    turn_no: req.turn_no,
                    attempt: req.attempt,
                },
                gate: req.gate.clone(),
                latch: Arc::clone(&latch),
                orphaned: Arc::clone(&orphaned),
                done: done_rx,
            });
        let task = spawn::AttemptTask {
            shared: Arc::clone(&self.shared),
            id,
            latch,
            events: events_tx,
            orphaned: Arc::clone(&orphaned),
            done: done_tx,
        };
        tokio::spawn(task.run(req, protocol, result_tx));
        // Dropping this future (or a panic in the sink) marks the attempt orphaned at once, so an `interrupt(..)`
        // right after it waits for the reap.
        let mut guard = OrphanOnDrop(Some(orphaned));
        loop {
            tokio::select! {
                biased;
                Some(event) = events_rx.recv() => sink.emit(event),
                result = &mut result_rx => {
                    while let Ok(event) = events_rx.try_recv() {
                        sink.emit(event);
                    }
                    if matches!(result, Ok(spawn::TaskResult::Done(_))) {
                        guard.0 = None;
                    }
                    return match result {
                        Ok(spawn::TaskResult::Done(r)) => *r,
                        Ok(spawn::TaskResult::Panicked(payload)) => std::panic::resume_unwind(payload),
                        Err(_) => Err(ProviderError::new(ProviderErrorClass::Unknown, "attempt task ended")),
                    };
                }
            }
        }
    }

    /// Interrupts an attempt (§4.7): closes its gate synchronously before any signal (§4.6a), latches `kind` (the
    /// stronger of two wins) and wakes its task, which stops a queued or starting attempt before its next step and
    /// runs the ladder for a running one. `Ok(false)` when no attempt of `turn` is active. For an attempt whose
    /// `execute_turn` future is gone it returns once the process group was reaped.
    ///
    /// # Errors
    ///
    /// None at present; the `Result` is the harness trait's.
    pub async fn interrupt(
        &self,
        turn: TurnAttemptRef,
        kind: InterruptKind,
    ) -> Result<bool, ProviderError> {
        let found: Vec<EntryHandle> = self
            .shared
            .entries
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .iter()
            .filter(|e| e.key == turn)
            .map(|e| EntryHandle {
                latch: Arc::clone(&e.latch),
                gate: e.gate.clone(),
                orphaned: Arc::clone(&e.orphaned),
                done: e.done.clone(),
            })
            .collect();
        if found.is_empty() {
            return Ok(false);
        }
        for mut e in found {
            e.latch.set(kind);
            e.gate.close();
            e.latch.wake();
            if e.orphaned.load(Ordering::SeqCst) {
                let _ = e.done.wait_for(|d| *d).await;
            }
        }
        Ok(true)
    }

    /// How many slots are held (by turns and other vendor processes of this provider).
    pub fn busy_slots(&self) -> u32 {
        *self.shared.busy.borrow()
    }

    /// Waits until no slot is held, at most `timeout_ms` (the drain of `Router::hold(id, true)`, §12.4, from
    /// `m6-router`). `true` once idle.
    pub async fn wait_idle(&self, timeout_ms: u64) -> bool {
        let mut rx = self.shared.busy.subscribe();
        let idle = rx.wait_for(|n| *n == 0);
        tokio::time::timeout(std::time::Duration::from_millis(timeout_ms), idle)
            .await
            .is_ok()
    }
}

/// Marks an attempt orphaned when the `execute` future goes away before its result.
struct OrphanOnDrop(Option<Arc<AtomicBool>>);

impl Drop for OrphanOnDrop {
    fn drop(&mut self) {
        if let Some(flag) = self.0.take() {
            flag.store(true, Ordering::SeqCst);
        }
    }
}

impl Shared {
    fn remove_entry(&self, id: u64) {
        self.entries
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .retain(|e| e.id != id);
    }
}
