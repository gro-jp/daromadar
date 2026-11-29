//! The crash/replay simulator of spec 01 §13.3: several [`Worker`]s over one [`MemJournal`], each behind its own
//! gated [`FaultyStore`], on a single-threaded executor with a [`SimulatedClock`].
//!
//! A [`SimCase`] holds the programs of the runs (lists of [`Op`]) and a schedule of [`Action`]s. Every store call
//! of every worker waits at its worker's [`Gate`]; [`Action::Advance`] lets exactly one call of one worker through,
//! so the schedule decides the interleaving and where crashes fall:
//!
//! - [`Action::Crash`] drops the worker's in-flight pass (all its futures) while it waits at the gate, i.e. between
//!   any two store calls, and restarts the slot with a new [`WorkerId`];
//! - [`Action::CrashAfterEffect`] advances the worker until a step result is about to be written (the closure's
//!   effect happened, the commit did not) and crashes it there;
//! - [`Action::Stall`] moves the clock past the lease while the worker keeps its futures: when it is advanced
//!   again it is a zombie whose writes must be rejected (G6);
//! - [`Action::Fault`] injects a transient backend error into the worker's next store call, before the call or
//!   after its commit (an ambiguous commit);
//! - [`Action::Resolve`], [`Action::Reject`] and [`Action::Cancel`] act from outside, as a resolver or operator.
//!
//! After every action the simulator checks the invariants that can be observed at that point; after the schedule
//! it drains (crashes every worker, resolves every promise of runs that were not cancelled, advances past every
//! deadline and lets a fresh worker run until all runs are terminal) and checks the rest:
//!
//! 1. A step's committed result is never followed by another invocation of its closure from the run's current
//!    execution (G1), and every completed run's output equals the result the program implies.
//! 2. An at-most-once closure is invoked at most once per run and step, ever (G3).
//! 3. Accepted fenced writes of a run carry non-decreasing lease epochs (G6).
//! 4. Every lock key has at most one holder, never a terminal run, and keys are handed to waiters in FIFO order (G8).
//! 5. A promise's settlement never changes after the first one was observed (G4).
//! 6. After the drain every run (children included) is terminal, no key is held, and each output matches the
//!    settlements, at-most-once outcomes and journaled values that occurred.
//! 7. Every run that received [`Action::Cancel`] becomes terminal although the drain never settles its promises.
//!
//! Wake hints play no part: the simulated workers drive [`Worker::run_once`] passes (poll only), so the cases
//! also show that no outcome depends on a hint.

use std::collections::{BTreeMap, BTreeSet};
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::task::Poll;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::clock::{SeqEntropy, SeqIdGen, SimulatedClock};
use super::faulty::{CallLog, FaultKind, FaultyStore, Gate};
use crate::context::WorkflowContext;
use crate::error::ZaaminError;
use crate::handles::{ChildOptions, LockHandle};
use crate::ids::{RunId, WorkerId, WorkflowKey};
use crate::mem::{MemJournal, MemWake};
use crate::promise::{Deadline, PromiseSettlement, Rejection, Settlement};
use crate::retry::RetryPolicy;
use crate::state::{EntryKind, EntryState, RunStatus};
use crate::step::{AmoOptions, AttemptError, StepCtx, StepError, StepOptions};
use crate::store::{EnqueueRequest, JournalStore, RunFilter, RunRecord};
use crate::worker::{PassReport, Worker, WorkerConfig};
use crate::workflow::{Registry, Workflow, WorkflowError};

/// Lease of the simulated workers.
pub const LEASE_MS: u64 = 30_000;
/// Renewal period of the simulated workers.
pub const RENEW_MS: u64 = 10_000;
/// Attempts of a simulated `step` (a [`Op::Step`] with `fail_first >= MAX_ATTEMPTS` fails terminally).
pub const MAX_ATTEMPTS: u32 = 3;
/// Number of lock keys (`k0` … `k3`).
pub const LOCK_KEYS: u8 = 4;
/// Where the simulated clock starts.
pub const START_MS: i64 = 1_767_225_600_000;

/// The store calls one [`Action::Advance`] may let through at most while looking for progress (normally one).
const MAX_POLLS_PER_ADVANCE: usize = 8;
/// The store calls [`Action::CrashAfterEffect`] lets through while looking for a pending step result.
const MAX_CALLS_BEFORE_EFFECT_CRASH: usize = 32;
/// Drain rounds before the simulator reports a liveness failure.
const MAX_DRAIN_ROUNDS: usize = 200;
/// Clock advance per drain round: past every lease, retry backoff, timer and deadline a program can create.
const DRAIN_STEP_MS: u64 = 120_000;

fn guard<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

/// One context operation of a simulated program.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Op {
    /// An at-least-once `step` whose first `fail_first` attempts fail with a retryable error.
    Step {
        /// Failed attempts before the closure succeeds.
        fail_first: u8,
    },
    /// A `step_at_most_once` whose closure counts an external effect.
    StepAmo,
    /// `sleep` for `ms`.
    Sleep {
        /// Duration.
        ms: u32,
    },
    /// `await_promise` on this op's promise, with an optional relative deadline.
    AwaitPromise {
        /// `Deadline::After(ms)`, or `Deadline::None`.
        deadline_ms: Option<u32>,
    },
    /// `lock` key `k{key}` (keys are taken in ascending order, see [`normalize`]).
    Lock {
        /// Key index, `0..LOCK_KEYS`.
        key: u8,
    },
    /// `unlock` the most recently taken key.
    Unlock,
    /// A journaled `now_ms`.
    Now,
    /// A journaled `random_u64`.
    Random,
    /// `enqueue_child` + `await_child` of the one-step child workflow.
    Child,
}

/// What the scheduler does next.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Action {
    /// Let one store call of worker `n` through (starting a new pass when it has none).
    Advance(usize),
    /// Drop worker `n`'s in-flight pass and restart the slot with a new worker id.
    Crash(usize),
    /// Advance worker `n` until a step result is about to be committed, then crash it there.
    CrashAfterEffect(usize),
    /// Move the clock past the lease while worker `n` keeps its futures (it becomes a zombie).
    Stall(usize),
    /// Move the clock forward.
    AdvanceClock(u32),
    /// Inject a fault into worker `worker`'s next store call.
    Fault {
        /// The worker.
        worker: usize,
        /// Before the call or after its commit.
        kind: FaultKind,
    },
    /// Resolve run `run`'s promise of op `op` with `value`.
    Resolve {
        /// Run index.
        run: usize,
        /// Op index (taken modulo the program length).
        op: usize,
        /// Resolved value.
        value: u8,
    },
    /// Reject run `run`'s promise of op `op`.
    Reject {
        /// Run index.
        run: usize,
        /// Op index (taken modulo the program length).
        op: usize,
    },
    /// Request cancellation of run `run`.
    Cancel(usize),
}

/// One simulation: the runs' programs, the schedule and the number of workers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SimCase {
    /// One program per run (normalized by [`run`]).
    pub programs: Vec<Vec<Op>>,
    /// The schedule.
    pub actions: Vec<Action>,
    /// Number of worker slots (at least 1; action worker indexes are taken modulo it).
    pub workers: usize,
}

/// What happened in a simulation (all invariants held).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct SimReport {
    /// Runs simulated (children not counted).
    pub runs: usize,
    /// Runs that ended `completed`.
    pub completed: usize,
    /// Runs that ended `cancelled`.
    pub cancelled: usize,
    /// Crashes performed (both kinds).
    pub crashes: usize,
    /// Fenced writes the store rejected (zombies and lost leases).
    pub rejected_fenced_writes: usize,
    /// Faults injected.
    pub faults: usize,
    /// At-most-once steps that ended indeterminate.
    pub indeterminate: usize,
    /// Step closure invocations (all attempts, all workers).
    pub step_invocations: usize,
}

/// Makes a program well-formed: lock keys are taken in strictly ascending order and never twice, `Unlock` only
/// releases a held key (the most recent one), and every key is released before a suspending op (`Sleep`,
/// `AwaitPromise`, `Child`), which would otherwise fail the run with `LockHeldAcrossSuspend`.
#[must_use]
pub fn normalize(program: &[Op]) -> Vec<Op> {
    let mut out = Vec::with_capacity(program.len());
    let mut held: Vec<u8> = Vec::new();
    for &op in program {
        match op {
            Op::Lock { key } => {
                let key = key % LOCK_KEYS;
                if held.last().is_none_or(|&top| key > top) {
                    held.push(key);
                    out.push(Op::Lock { key });
                }
            }
            Op::Unlock => {
                if held.pop().is_some() {
                    out.push(Op::Unlock);
                }
            }
            Op::Sleep { .. } | Op::AwaitPromise { .. } | Op::Child => {
                while held.pop().is_some() {
                    out.push(Op::Unlock);
                }
                out.push(op);
            }
            Op::Step { .. } | Op::StepAmo | Op::Now | Op::Random => out.push(op),
        }
    }
    out
}

/// The name of a run's promise for op `i`.
#[must_use]
pub fn promise_name(i: usize) -> String {
    format!("p{i}")
}

/// Shared observations of the workflows' closures.
#[derive(Debug, Default)]
struct Model {
    /// The ungated store (closures inspect the journal through it).
    mem: Mutex<Option<Arc<MemJournal>>>,
    /// At-most-once effects per (run, step name).
    amo_effects: Mutex<BTreeMap<(RunId, String), u32>>,
    step_invocations: Mutex<usize>,
    violations: Mutex<Vec<String>>,
}

impl Model {
    fn violation(&self, v: String) {
        guard(&self.violations).push(v);
    }

    fn store(&self) -> Option<Arc<MemJournal>> {
        guard(&self.mem).clone()
    }

    /// G1: the run's current execution must not invoke the closure of a step whose result is committed.
    async fn step_invoked(&self, sc: &StepCtx, claim_count: u32) {
        *guard(&self.step_invocations) += 1;
        let Some(mem) = self.store() else { return };
        let (Ok(Some(run)), Ok(journal), Ok(now)) = (
            mem.get_run(&sc.run_id).await,
            mem.load_journal_unfenced(&sc.run_id).await,
            mem.store_now_ms().await,
        ) else {
            return;
        };
        let current = run.status == RunStatus::Running
            && run.claim_count == claim_count
            && run.lease_expires_at_ms.is_some_and(|e| e > now);
        let committed = journal.iter().any(|e| {
            e.seq == sc.seq && matches!(e.state, EntryState::Completed | EntryState::Failed)
        });
        if current && committed {
            self.violation(format!(
                "G1: committed step {} (seq {}) of run {} re-run by its current execution",
                sc.name, sc.seq, sc.run_id
            ));
        }
    }

    /// G3: at most one effect per at-most-once step, ever.
    fn amo_effect(&self, sc: &StepCtx) {
        let n = {
            let mut e = guard(&self.amo_effects);
            let n = e.entry((sc.run_id, sc.name.clone())).or_insert(0);
            *n += 1;
            *n
        };
        if n > 1 {
            self.violation(format!(
                "G3: at-most-once step {} of run {} invoked {n} times",
                sc.name, sc.run_id
            ));
        }
    }

    fn amo_count(&self, run: RunId, name: &str) -> u32 {
        guard(&self.amo_effects)
            .get(&(run, name.to_owned()))
            .copied()
            .unwrap_or(0)
    }
}

/// The input of [`SimWorkflow`].
#[derive(Debug, Clone, Serialize, Deserialize)]
struct SimInput {
    ops: Vec<Op>,
}

/// `zaamin.sim` v1: interprets its program and returns one JSON value per op.
struct SimWorkflow {
    model: Arc<Model>,
}

/// `zaamin.sim.child` v1: one step returning twice its input.
struct SimChild {
    model: Arc<Model>,
}

fn step_options() -> StepOptions {
    StepOptions {
        retry: RetryPolicy {
            max_attempts: MAX_ATTEMPTS,
            initial_backoff_ms: 1_000,
            max_backoff_ms: 4_000,
            multiplier_x100: 200,
            jitter_x100: 0,
        },
        attempt_timeout_ms: None,
    }
}

/// The JSON form of a settlement in a program's output.
fn settlement_json(s: &PromiseSettlement) -> Value {
    match s {
        PromiseSettlement::Resolved(v) => json!({ "resolved": v }),
        PromiseSettlement::Rejected(r) => json!({ "rejected": r.code }),
        PromiseSettlement::TimedOut => json!("timed_out"),
        PromiseSettlement::Cancelled => json!("cancelled"),
    }
}

fn typed_settlement_json(s: Settlement<Value>) -> Value {
    settlement_json(&match s {
        Settlement::Resolved(v) => PromiseSettlement::Resolved(v),
        Settlement::Rejected(r) => PromiseSettlement::Rejected(r),
        Settlement::TimedOut => PromiseSettlement::TimedOut,
        Settlement::Cancelled => PromiseSettlement::Cancelled,
    })
}

async fn checked_step(
    ctx: &mut WorkflowContext,
    model: &Arc<Model>,
    name: &str,
    input: &Value,
    fail_first: u32,
    output: Value,
) -> Result<Value, WorkflowError> {
    let claim = ctx.attempt_info().claim_count;
    let m = Arc::clone(model);
    let r = ctx
        .step(name, input, step_options(), move |sc: StepCtx| {
            let m = Arc::clone(&m);
            let output = output.clone();
            async move {
                m.step_invoked(&sc, claim).await;
                if sc.attempt <= fail_first {
                    Err(AttemptError::retryable("flaky", "simulated failure"))
                } else {
                    Ok(output)
                }
            }
        })
        .await?;
    Ok(match r {
        Ok(v) => v,
        Err(f) => json!({ "failed": f.code }),
    })
}

#[async_trait::async_trait]
impl Workflow for SimChild {
    type Input = u64;
    type Output = Value;
    const NAME: &'static str = "zaamin.sim.child";
    const VERSION: u32 = 1;

    async fn run(&self, ctx: &mut WorkflowContext, input: u64) -> Result<Value, WorkflowError> {
        checked_step(
            ctx,
            &self.model,
            "double",
            &json!(input),
            0,
            json!(input.saturating_mul(2)),
        )
        .await
    }
}

#[async_trait::async_trait]
impl Workflow for SimWorkflow {
    type Input = SimInput;
    type Output = Vec<Value>;
    const NAME: &'static str = "zaamin.sim";
    const VERSION: u32 = 1;

    async fn run(
        &self,
        ctx: &mut WorkflowContext,
        input: SimInput,
    ) -> Result<Vec<Value>, WorkflowError> {
        let mut out = Vec::with_capacity(input.ops.len());
        let mut held: Vec<LockHandle> = Vec::new();
        for (i, op) in input.ops.iter().enumerate() {
            let v = match *op {
                Op::Step { fail_first } => {
                    let name = format!("s{i}");
                    checked_step(
                        ctx,
                        &self.model,
                        &name,
                        &json!(i),
                        u32::from(fail_first),
                        json!("ok"),
                    )
                    .await?
                }
                Op::StepAmo => {
                    let name = format!("a{i}");
                    let m = Arc::clone(&self.model);
                    let r = ctx
                        .step_at_most_once(&name, &json!(i), AmoOptions::default(), move |sc| {
                            m.amo_effect(&sc);
                            async move { Ok::<Value, AttemptError>(json!("amo")) }
                        })
                        .await?;
                    match r {
                        Ok(v) => v,
                        Err(StepError::Indeterminate(_)) => json!("indeterminate"),
                        Err(StepError::Failed(f)) => json!({ "failed": f.code }),
                    }
                }
                Op::Sleep { ms } => {
                    ctx.sleep(&format!("t{i}"), u64::from(ms)).await?;
                    json!("slept")
                }
                Op::AwaitPromise { deadline_ms } => {
                    let deadline =
                        deadline_ms.map_or(Deadline::None, |d| Deadline::After(u64::from(d)));
                    let s = ctx
                        .await_promise::<Value>(&promise_name(i), deadline)
                        .await?;
                    typed_settlement_json(s)
                }
                Op::Lock { key } => {
                    held.push(ctx.lock(&format!("k{key}")).await?);
                    json!("locked")
                }
                Op::Unlock => match held.pop() {
                    Some(h) => {
                        ctx.unlock(h).await?;
                        json!("unlocked")
                    }
                    None => json!("noop"),
                },
                Op::Now => json!(ctx.now_ms()?),
                Op::Random => json!(ctx.random_u64()?),
                Op::Child => {
                    let input = u64::try_from(i).unwrap_or(u64::MAX);
                    let h = ctx
                        .enqueue_child::<SimChild>(
                            &format!("c{i}"),
                            &input,
                            ChildOptions::default(),
                        )
                        .await?;
                    typed_settlement_json(ctx.await_child(&h, Deadline::None).await?)
                }
            };
            out.push(v);
        }
        Ok(out)
    }
}

/// A worker pass in flight.
type Pass = Pin<Box<dyn Future<Output = Result<PassReport, ZaaminError>>>>;

/// One worker slot of the scheduler.
struct Slot {
    index: usize,
    generation: u32,
    worker: Arc<Worker>,
    store: Arc<FaultyStore>,
    gate: Arc<Gate>,
    pass: Option<Pass>,
}

/// The whole simulated system.
struct System {
    clock: Arc<SimulatedClock>,
    mem: Arc<MemJournal>,
    registry: Arc<Registry>,
    ids: Arc<SeqIdGen>,
    entropy: Arc<SeqEntropy>,
    log: Arc<CallLog>,
    model: Arc<Model>,
    runs: Vec<(RunId, Vec<Op>)>,
    cancelled: BTreeSet<RunId>,
    report: SimReport,
    // Incremental checks.
    log_cursor: usize,
    max_epoch: BTreeMap<RunId, i64>,
    settlements: BTreeMap<(RunId, String), PromiseSettlement>,
    locks: BTreeMap<String, (Option<RunId>, Vec<RunId>)>,
}

fn worker_config(index: usize, generation: u32) -> WorkerConfig {
    let id = WorkerId(format!("sim-{index}-{generation}"));
    WorkerConfig {
        max_concurrent_runs: 2,
        claim_batch: 2,
        lease_ms: LEASE_MS,
        renew_every_ms: RENEW_MS,
        inline_backoff_max_ms: 0,
        max_reclaims: u32::MAX,
        retention_ms: None,
        heartbeat_every_ms: u64::MAX,
        ..WorkerConfig::new(id, "sim", u32::try_from(index).unwrap_or(0))
    }
}

impl System {
    fn new() -> Result<Self, String> {
        let clock = SimulatedClock::new(START_MS);
        let mem = MemJournal::new(clock.clone(), Arc::new(SeqIdGen::new()));
        let model = Arc::new(Model::default());
        *guard(&model.mem) = Some(Arc::clone(&mem));
        let mut registry = Registry::new();
        registry
            .register(SimWorkflow {
                model: Arc::clone(&model),
            })
            .map_err(|e| e.to_string())?;
        registry
            .register(SimChild {
                model: Arc::clone(&model),
            })
            .map_err(|e| e.to_string())?;
        Ok(Self {
            clock,
            mem,
            registry: Arc::new(registry),
            ids: Arc::new(SeqIdGen::new()),
            entropy: Arc::new(SeqEntropy::new(11)),
            log: CallLog::new(),
            model,
            runs: Vec::new(),
            cancelled: BTreeSet::new(),
            report: SimReport::default(),
            log_cursor: 0,
            max_epoch: BTreeMap::new(),
            settlements: BTreeMap::new(),
            locks: BTreeMap::new(),
        })
    }

    fn worker(
        &self,
        store: Arc<dyn JournalStore>,
        config: WorkerConfig,
    ) -> Result<Arc<Worker>, String> {
        Worker::new(
            store,
            Arc::new(MemWake::new()),
            Arc::clone(&self.registry),
            self.clock.clone(),
            self.ids.clone(),
            self.entropy.clone(),
            self.clock.clone(),
            config,
        )
        .map(Arc::new)
        .map_err(|e| e.to_string())
    }

    fn slot(&self, index: usize, generation: u32) -> Result<Slot, String> {
        let gate = Gate::new();
        let store = FaultyStore::with_parts(
            Arc::clone(&self.mem) as Arc<dyn JournalStore>,
            Arc::clone(&self.log),
            Some(Arc::clone(&gate)),
        );
        let worker = self.worker(store.clone(), worker_config(index, generation))?;
        Ok(Slot {
            index,
            generation,
            worker,
            store,
            gate,
            pass: None,
        })
    }

    async fn enqueue_all(&mut self, programs: &[Vec<Op>]) -> Result<(), String> {
        for (i, program) in programs.iter().enumerate() {
            let ops = normalize(program);
            let run_id = RunId(uuid::Uuid::from_u128(0x5_1000 + i as u128));
            let input =
                serde_json::to_value(SimInput { ops: ops.clone() }).map_err(|e| e.to_string())?;
            self.mem
                .enqueue(EnqueueRequest {
                    workflow: WorkflowKey {
                        name: SimWorkflow::NAME.to_owned(),
                        version: SimWorkflow::VERSION,
                    },
                    input,
                    run_id: Some(run_id),
                    idempotency_key: None,
                    priority: 0,
                    not_before_ms: None,
                    labels: json!({}),
                    parent: None,
                    schedule: None,
                })
                .await
                .map_err(|e| format!("enqueue: {e}"))?;
            self.runs.push((run_id, ops));
        }
        Ok(())
    }

    async fn run_record(&self, id: &RunId) -> Result<RunRecord, String> {
        self.mem
            .get_run(id)
            .await
            .map_err(|e| e.to_string())?
            .ok_or_else(|| format!("run {id} vanished"))
    }

    /// Lets one store call of `slot` through; returns once it waits at the gate again, sleeps, or its pass ends.
    async fn advance(slot: &mut Slot) {
        let pass = slot.pass.get_or_insert_with(|| {
            let w = Arc::clone(&slot.worker);
            Box::pin(async move { w.run_once().await })
        });
        if slot.gate.unused_permits() == 0 {
            slot.gate.open(1);
        }
        for _ in 0..MAX_POLLS_PER_ADVANCE {
            match futures::poll!(pass.as_mut()) {
                Poll::Ready(_) => {
                    slot.pass = None;
                    return;
                }
                Poll::Pending if slot.gate.unused_permits() == 0 => return,
                Poll::Pending if slot.gate.waiting().is_empty() => return, // sleeping on the clock
                Poll::Pending => tokio::task::yield_now().await,
            }
        }
    }

    fn crash(&mut self, slot: &mut Slot) -> Result<(), String> {
        slot.pass = None;
        let next = self.slot(slot.index, slot.generation + 1)?;
        *slot = next;
        self.report.crashes += 1;
        Ok(())
    }

    async fn act(&mut self, slots: &mut [Slot], action: Action) -> Result<(), String> {
        let n = slots.len();
        match action {
            Action::Advance(w) => Self::advance(&mut slots[w % n]).await,
            Action::Crash(w) => self.crash(&mut slots[w % n])?,
            Action::CrashAfterEffect(w) => {
                let slot = &mut slots[w % n];
                for _ in 0..MAX_CALLS_BEFORE_EFFECT_CRASH {
                    if slot.gate.waiting().contains(&"record_step_result") {
                        self.crash(slot)?;
                        break;
                    }
                    Self::advance(slot).await;
                    if slot.pass.is_none() {
                        break;
                    }
                }
            }
            Action::Stall(_) => self.clock.advance_ms(LEASE_MS + 1),
            Action::AdvanceClock(ms) => self.clock.advance_ms(u64::from(ms)),
            Action::Fault { worker, kind } => {
                slots[worker % n].store.fail_next_call(kind);
                self.report.faults += 1;
            }
            Action::Resolve { run, op, value } => {
                let (id, name) = self.promise_of(run, op);
                let _ = self
                    .mem
                    .resolve_promise(&id, &name, json!(value), "sim")
                    .await;
            }
            Action::Reject { run, op } => {
                let (id, name) = self.promise_of(run, op);
                let rejection = Rejection {
                    code: "rejected_by_sim".to_owned(),
                    message: String::new(),
                };
                let _ = self.mem.reject_promise(&id, &name, rejection, "sim").await;
            }
            Action::Cancel(run) => {
                let id = self.runs[run % self.runs.len()].0;
                self.mem
                    .cancel_run(&id, "sim")
                    .await
                    .map_err(|e| format!("cancel_run: {e}"))?;
                self.cancelled.insert(id);
            }
        }
        Ok(())
    }

    fn promise_of(&self, run: usize, op: usize) -> (RunId, String) {
        let (id, ops) = &self.runs[run % self.runs.len()];
        (*id, promise_name(op % ops.len().max(1)))
    }

    /// Invariants observable after every action: 3 (epochs), 4 (locks), 5 (settlements), and the closures'
    /// findings for 1 and 2.
    async fn check_step(&mut self, check_lock_order: bool) -> Result<(), String> {
        if let Some(v) = guard(&self.model.violations).first() {
            return Err(v.clone());
        }
        for r in self.log.records_since(self.log_cursor) {
            self.log_cursor += 1;
            let Some((run, epoch)) = r.lease else {
                continue;
            };
            if !r.accepted {
                if r.injected.is_none() {
                    self.report.rejected_fenced_writes += 1;
                }
                continue;
            }
            let max = self.max_epoch.entry(run).or_insert(epoch);
            if epoch < *max {
                return Err(format!(
                    "G6: {} of run {run} accepted at epoch {epoch} after epoch {max}",
                    r.method
                ));
            }
            *max = epoch;
        }
        self.check_locks(check_lock_order).await?;
        self.check_settlements().await
    }

    async fn check_locks(&mut self, check_order: bool) -> Result<(), String> {
        for k in 0..LOCK_KEYS {
            let key = format!("k{k}");
            let holder = self.mem.lock_holder(&key).map(|(r, _)| r);
            let waiters = self.mem.lock_waiters(&key);
            if let Some(h) = holder {
                let st = self.run_record(&h).await?.status;
                if st.is_terminal() {
                    return Err(format!("G8: key {key} held by terminal run {h} ({st:?})"));
                }
            }
            if let Some((prev_holder, prev_waiters)) = self.locks.get(&key)
                && check_order
                && holder != *prev_holder
                && let Some(new) = holder
                && let Some(pos) = prev_waiters.iter().position(|w| *w == new)
                && let Some(skipped) = prev_waiters[..pos].iter().find(|w| waiters.contains(w))
            {
                return Err(format!(
                    "G8: key {key} handed to {new} ahead of the older waiter {skipped}"
                ));
            }
            self.locks.insert(key, (holder, waiters));
        }
        Ok(())
    }

    /// Every promise name a run may have: its ops' `p{i}` and `child:c{i}`.
    fn promise_names(ops: &[Op]) -> Vec<String> {
        let mut v: Vec<String> = (0..ops.len()).map(promise_name).collect();
        for (i, op) in ops.iter().enumerate() {
            if *op == Op::Child {
                v.push(format!("child:c{i}"));
            }
        }
        v
    }

    async fn check_settlements(&mut self) -> Result<(), String> {
        for (id, ops) in &self.runs {
            for name in Self::promise_names(ops) {
                let Ok(Some(p)) = self.mem.get_promise(id, &name).await else {
                    continue;
                };
                let Some(s) = p.settlement else { continue };
                match self.settlements.get(&(*id, name.clone())) {
                    Some(first) if *first != s => {
                        return Err(format!(
                            "G4: promise {name} of run {id} changed from {first:?} to {s:?}"
                        ));
                    }
                    Some(_) => {}
                    None => {
                        self.settlements.insert((*id, name), s);
                    }
                }
            }
        }
        Ok(())
    }

    /// Drives `fut`, advancing the simulated clock to the next sleeper whenever it is idle.
    async fn drive<F: Future>(&self, fut: F) -> Result<F::Output, String> {
        let mut fut = std::pin::pin!(fut);
        for _ in 0..10_000 {
            if let Poll::Ready(v) = futures::poll!(fut.as_mut()) {
                return Ok(v);
            }
            tokio::task::yield_now().await;
            if let Poll::Ready(v) = futures::poll!(fut.as_mut()) {
                return Ok(v);
            }
            match self.clock.next_sleeper_deadline() {
                Some(at) => {
                    let _ = self.clock.set_ms(at.max(self.clock_now()));
                }
                None => return Err("a drain pass hangs with no sleeper to wake".to_owned()),
            }
        }
        Err("a drain pass did not finish".to_owned())
    }

    fn clock_now(&self) -> i64 {
        use crate::inject::Clock as _;
        self.clock.now_ms()
    }

    /// The drain phase: settle what the runs wait for (never for cancelled runs) and run a fresh worker until
    /// every run is terminal.
    async fn drain(&mut self) -> Result<(), String> {
        let drainer = self.worker(
            Arc::clone(&self.mem) as Arc<dyn JournalStore>,
            worker_config(usize::MAX, 0),
        )?;
        for _ in 0..MAX_DRAIN_ROUNDS {
            for (id, ops) in &self.runs {
                if self.cancelled.contains(id) {
                    continue;
                }
                for (i, op) in ops.iter().enumerate() {
                    if matches!(op, Op::AwaitPromise { .. }) {
                        let _ = self
                            .mem
                            .resolve_promise(id, &promise_name(i), json!("drain"), "sim:drain")
                            .await;
                    }
                }
            }
            self.drive(drainer.run_once())
                .await?
                .map_err(|e| format!("drain pass: {e}"))?;
            self.check_step(false).await?;
            let all = self
                .mem
                .list_runs(&RunFilter::default())
                .await
                .map_err(|e| e.to_string())?;
            if all.iter().all(|r| r.status.is_terminal()) {
                return Ok(());
            }
            self.clock.advance_ms(DRAIN_STEP_MS);
        }
        let stuck: Vec<String> = self
            .mem
            .list_runs(&RunFilter::default())
            .await
            .map_err(|e| e.to_string())?
            .into_iter()
            .filter(|r| !r.status.is_terminal())
            .map(|r| format!("{} {:?} {:?}", r.run_id, r.status, r.wait_kind))
            .collect();
        Err(format!(
            "liveness: runs not terminal after the drain: {stuck:?}"
        ))
    }

    /// The expected output value of op `i` of a completed run, checked against what it returned.
    async fn check_output(&mut self, id: RunId, ops: &[Op], output: &Value) -> Result<(), String> {
        let out = output
            .as_array()
            .ok_or_else(|| format!("run {id}: output is not an array"))?;
        if out.len() != ops.len() {
            return Err(format!(
                "run {id}: {} outputs for {} ops",
                out.len(),
                ops.len()
            ));
        }
        let journal = self
            .mem
            .load_journal_unfenced(&id)
            .await
            .map_err(|e| e.to_string())?;
        // `sleep` and relative deadlines journal a `now` of their own, so an op's value is matched against the
        // next journaled value of its kind (in seq order), not against the k-th one.
        let mut nows = journal.iter().filter(|e| e.kind == EntryKind::Now);
        let mut randoms = journal.iter().filter(|e| e.kind == EntryKind::Random);
        for (i, (op, got)) in ops.iter().zip(out).enumerate() {
            let want = match *op {
                Op::Step { fail_first } => {
                    if u32::from(fail_first) < MAX_ATTEMPTS {
                        json!("ok")
                    } else {
                        json!({ "failed": "flaky" })
                    }
                }
                Op::StepAmo => {
                    let n = self.model.amo_count(id, &format!("a{i}"));
                    if *got == json!("indeterminate") {
                        self.report.indeterminate += 1;
                        if n > 1 {
                            return Err(format!(
                                "run {id} op {i}: indeterminate after {n} effects"
                            ));
                        }
                        json!("indeterminate")
                    } else {
                        if n != 1 {
                            return Err(format!(
                                "run {id} op {i}: at-most-once result after {n} effects"
                            ));
                        }
                        json!("amo")
                    }
                }
                Op::Sleep { .. } => json!("slept"),
                Op::AwaitPromise { .. } => self.final_settlement(id, &promise_name(i)).await?,
                Op::Lock { .. } => json!("locked"),
                Op::Unlock => json!("unlocked"),
                Op::Now => next_recorded(&mut nows, got)
                    .ok_or_else(|| format!("run {id} op {i}: {got} is not a journaled now"))?,
                Op::Random => next_recorded(&mut randoms, got)
                    .ok_or_else(|| format!("run {id} op {i}: {got} is not a journaled random"))?,
                Op::Child => self.final_settlement(id, &format!("child:c{i}")).await?,
            };
            if *got != want {
                return Err(format!(
                    "run {id} op {i} ({op:?}): returned {got}, expected {want}"
                ));
            }
        }
        Ok(())
    }

    async fn final_settlement(&self, id: RunId, name: &str) -> Result<Value, String> {
        let p = self
            .mem
            .get_promise(&id, name)
            .await
            .map_err(|e| e.to_string())?
            .ok_or_else(|| format!("run {id}: promise {name} missing"))?;
        let s = p
            .settlement
            .ok_or_else(|| format!("run {id}: promise {name} still pending"))?;
        Ok(settlement_json(&s))
    }

    /// Invariants 6 and 7 after the drain.
    async fn check_final(&mut self) -> Result<(), String> {
        let all = self
            .mem
            .list_runs(&RunFilter::default())
            .await
            .map_err(|e| e.to_string())?;
        if let Some(r) = all.iter().find(|r| !r.status.is_terminal()) {
            return Err(format!("liveness: run {} is {:?}", r.run_id, r.status));
        }
        for k in 0..LOCK_KEYS {
            let key = format!("k{k}");
            if let Some((h, _)) = self.mem.lock_holder(&key) {
                return Err(format!("key {key} still held by {h} after the drain"));
            }
        }
        for (id, ops) in self.runs.clone() {
            let r = self.run_record(&id).await?;
            match r.status {
                RunStatus::Completed => {
                    self.report.completed += 1;
                    let output = r.output.clone().unwrap_or(Value::Null);
                    self.check_output(id, &ops, &output).await?;
                }
                RunStatus::Cancelled if self.cancelled.contains(&id) => self.report.cancelled += 1,
                other => {
                    return Err(format!(
                        "run {id} ended {other:?} ({:?}); cancel requested: {}",
                        r.failure,
                        self.cancelled.contains(&id)
                    ));
                }
            }
        }
        self.report.step_invocations = *guard(&self.model.step_invocations);
        Ok(())
    }
}

/// The next entry of `it` whose output equals `got` (consumed up to it), as that output.
fn next_recorded<'a>(
    it: &mut impl Iterator<Item = &'a crate::store::JournalEntry>,
    got: &Value,
) -> Option<Value> {
    it.find(|e| e.output.as_ref() == Some(got))
        .and_then(|e| e.output.clone())
}

/// Runs one simulation and checks its invariants: `Err` names the first violation.
///
/// # Errors
///
/// The description of the first invariant that failed (or of a harness failure, such as a runtime that cannot be
/// built).
pub fn run(case: &SimCase) -> Result<SimReport, String> {
    // No I/O or time driver: every clock in the simulation is the `SimulatedClock`.
    let rt = tokio::runtime::Builder::new_current_thread()
        .build()
        .map_err(|e| format!("runtime: {e}"))?;
    rt.block_on(run_async(case))
}

async fn run_async(case: &SimCase) -> Result<SimReport, String> {
    if case.programs.is_empty() {
        return Ok(SimReport::default());
    }
    let mut sys = System::new()?;
    sys.enqueue_all(&case.programs).await?;
    sys.report.runs = sys.runs.len();
    let mut slots = (0..case.workers.max(1))
        .map(|i| sys.slot(i, 0))
        .collect::<Result<Vec<_>, _>>()?;
    for &action in &case.actions {
        sys.act(&mut slots, action).await?;
        sys.check_step(true).await?;
    }
    // Every worker of the schedule crashes before the drain: nothing of theirs survives but the store.
    drop(slots);
    sys.drain().await?;
    sys.check_final().await?;
    Ok(sys.report)
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;

    use super::*;

    fn op() -> impl Strategy<Value = Op> {
        prop_oneof![
            4 => (0u8..4).prop_map(|fail_first| Op::Step { fail_first }),
            2 => Just(Op::StepAmo),
            1 => (0u32..60_000).prop_map(|ms| Op::Sleep { ms }),
            2 => proptest::option::of(0u32..60_000).prop_map(|deadline_ms| Op::AwaitPromise { deadline_ms }),
            2 => (0u8..LOCK_KEYS).prop_map(|key| Op::Lock { key }),
            1 => Just(Op::Unlock),
            1 => Just(Op::Now),
            1 => Just(Op::Random),
            1 => Just(Op::Child),
        ]
    }

    /// Actions, weighted per mille. `Cancel` gets 1500 / `actions` ‰, so a schedule requests about one cancel on
    /// average whatever its length, and most runs still complete.
    fn action(workers: usize, runs: usize, actions: usize) -> impl Strategy<Value = Action> {
        let w = 0..workers;
        let r = 0..runs;
        let cancel = u32::try_from(1_500 / actions.max(1)).unwrap_or(1).max(1);
        prop_oneof![
            560 => w.clone().prop_map(Action::Advance),
            50 => w.clone().prop_map(Action::Crash),
            50 => w.clone().prop_map(Action::CrashAfterEffect),
            40 => w.clone().prop_map(Action::Stall),
            90 => (0u32..40_000).prop_map(Action::AdvanceClock),
            50 => (w, prop_oneof![Just(FaultKind::Before), Just(FaultKind::AfterCommit)])
                .prop_map(|(worker, kind)| Action::Fault { worker, kind }),
            110 => (r.clone(), 0usize..8, any::<u8>()).prop_map(|(run, op, value)| Action::Resolve { run, op, value }),
            50 => (r.clone(), 0usize..8).prop_map(|(run, op)| Action::Reject { run, op }),
            cancel => r.prop_map(Action::Cancel),
        ]
    }

    /// Cases of `runs` programs of up to `ops` ops and up to `actions` actions over `workers` workers.
    pub(super) fn case(
        runs: usize,
        ops: usize,
        actions: usize,
        workers: usize,
    ) -> impl Strategy<Value = SimCase> {
        (1..=runs).prop_flat_map(move |n| {
            (
                proptest::collection::vec(proptest::collection::vec(op(), 1..=ops), n),
                proptest::collection::vec(action(workers, n, actions), 0..=actions),
            )
                .prop_map(move |(programs, actions)| SimCase {
                    programs,
                    actions,
                    workers,
                })
        })
    }

    // Fast tier (spec 01 §13.3): 64 cases with ≤ 30 actions, split over four tests of 16 cases with different
    // shapes, so each test stays inside the fast tier's per-test budget (spec 11 §5.1).
    proptest! {
        #![proptest_config(ProptestConfig { cases: 16, ..ProptestConfig::default() })]
        #[test]
        fn crash_replay_one_run_three_workers(case in case(1, 6, 30, 3)) {
            let r = run(&case);
            prop_assert!(r.is_ok(), "{:?}", r);
        }

        #[test]
        fn crash_replay_two_runs_two_workers(case in case(2, 6, 30, 2)) {
            let r = run(&case);
            prop_assert!(r.is_ok(), "{:?}", r);
        }

        #[test]
        fn crash_replay_three_runs_three_workers(case in case(3, 6, 30, 3)) {
            let r = run(&case);
            prop_assert!(r.is_ok(), "{:?}", r);
        }

        #[test]
        fn crash_replay_three_runs_one_worker(case in case(3, 6, 30, 1)) {
            let r = run(&case);
            prop_assert!(r.is_ok(), "{:?}", r);
        }
    }

    #[test]
    fn normalize_orders_and_releases_locks() {
        let p = [
            Op::Lock { key: 2 },
            Op::Lock { key: 1 },
            Op::Lock { key: 7 },
            Op::Unlock,
            Op::Unlock,
            Op::Unlock,
            Op::Lock { key: 0 },
            Op::Lock { key: 3 },
            Op::Sleep { ms: 5 },
            Op::Now,
        ];
        assert_eq!(
            normalize(&p),
            vec![
                Op::Lock { key: 2 },
                Op::Lock { key: 3 },
                Op::Unlock,
                Op::Unlock,
                Op::Lock { key: 0 },
                Op::Lock { key: 3 },
                Op::Unlock,
                Op::Unlock,
                Op::Sleep { ms: 5 },
                Op::Now,
            ]
        );
    }

    #[test]
    fn empty_case_is_trivially_fine() {
        let r = run(&SimCase {
            programs: Vec::new(),
            actions: vec![Action::Advance(0)],
            workers: 0,
        });
        assert_eq!(r, Ok(SimReport::default()));
    }

    /// A hand-written schedule that reaches every action kind: crash after an at-most-once effect, a zombie
    /// after a stall, ambiguous commits, early resolve, reject and cancel.
    #[test]
    fn a_scripted_schedule_exercises_every_action() {
        let programs = vec![
            vec![
                Op::Step { fail_first: 1 },
                Op::StepAmo,
                Op::Lock { key: 1 },
                Op::Now,
                Op::Unlock,
                Op::AwaitPromise { deadline_ms: None },
                Op::Random,
                Op::Child,
            ],
            vec![
                Op::Lock { key: 1 },
                Op::Step { fail_first: 3 },
                Op::Sleep { ms: 1_000 },
                Op::AwaitPromise {
                    deadline_ms: Some(10),
                },
            ],
            vec![Op::AwaitPromise { deadline_ms: None }, Op::StepAmo],
        ];
        let mut actions = vec![
            Action::Resolve {
                run: 0,
                op: 5,
                value: 7,
            },
            Action::Advance(0),
            Action::Advance(0),
            Action::Advance(0),
            Action::Fault {
                worker: 0,
                kind: FaultKind::AfterCommit,
            },
            Action::Advance(0),
            Action::Advance(1),
            Action::Advance(1),
            Action::CrashAfterEffect(1),
            Action::Stall(0),
            Action::Advance(2),
            Action::Advance(2),
            Action::Advance(2),
            Action::Advance(0),
            Action::Advance(0),
            Action::Fault {
                worker: 2,
                kind: FaultKind::Before,
            },
            Action::Advance(2),
            Action::Reject { run: 1, op: 3 },
            Action::Cancel(2),
            Action::AdvanceClock(5_000),
        ];
        actions.extend((0..40).map(|i| Action::Advance(i % 3)));
        actions.push(Action::Crash(1));
        let r = run(&SimCase {
            programs,
            actions,
            workers: 3,
        })
        .unwrap();
        assert_eq!(r.runs, 3);
        assert!(r.crashes >= 1, "{r:?}");
        assert_eq!(r.faults, 2);
        assert!(r.step_invocations >= 2, "{r:?}");
        assert_eq!(r.completed + r.cancelled, 3, "{r:?}");
    }

    /// The simulator's own checks fire: a model that recorded a violation fails the case.
    #[test]
    fn a_recorded_violation_fails_the_case() {
        let case = SimCase {
            programs: vec![vec![Op::Now]],
            actions: Vec::new(),
            workers: 1,
        };
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let r: Result<(), String> = rt.block_on(async {
            let mut sys = System::new()?;
            sys.enqueue_all(&case.programs).await?;
            sys.model.violation("G1: planted".to_owned());
            sys.check_step(true).await
        });
        assert_eq!(r, Err("G1: planted".to_owned()));
    }

    mod slow {
        use proptest::prelude::*;

        use super::super::run;
        use super::case;

        proptest! {
            // Slow tier (spec 11 §3.3: ≥ 2,048 cases; spec 01 §13.3: ≤ 300 actions, 5 workers).
            #![proptest_config(ProptestConfig { cases: 2_048, ..ProptestConfig::default() })]
            #[test]
            fn crash_replay_invariants_hold_at_scale(case in case(5, 8, 300, 5)) {
                let r = run(&case);
                prop_assert!(r.is_ok(), "{:?}", r);
            }
        }
    }
}
