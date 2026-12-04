# zaamin-core

zaamin (ضامن, "guarantor") runs long, multi-step jobs so that they survive crashes, restarts and deploys. You write
a **workflow** as ordinary async Rust. Every operation it performs through its `WorkflowContext` (a step, a named
promise, a timer, a lock, a child run, a read of the clock) is recorded in a **journal**. When the process dies, a
worker later claims the run again and **replays** the body: operations that are already in the journal return their
recorded result instantly, and execution continues live from the first operation that is not.

This crate holds the model and everything that is not storage:

- the `Workflow` trait, the `Registry` and the `WorkflowContext` operations;
- the `Worker` (claims due runs, replays them, renews leases, runs maintenance);
- the `JournalStore` and `WakeSignal` traits that storage back ends implement;
- `MemJournal` and `MemWake`, an in-memory store and wake signal (tests, examples, single-process tools);
- `RunAdmin` and `PromiseResolver`, the API used from outside a workflow;
- cron schedules (`ScheduleSpec`, `CronExpr`, `plan_ticks`);
- behind the `testkit` feature: `SimulatedClock`, `SeqIdGen`, `SeqEntropy`, the store contract
  `assert_journal_contract!`, the fault-injecting `FaultyStore` and the crash simulator `testkit::sim`.

It does no network, database, process or file I/O. [`zaamin-pg`](../zaamin-pg/README.md) is the PostgreSQL store.

- **Status:** implemented (milestone M1, [spec 11 §3.3](../../specs/11-BUILD-PLAN-AND-QUALITY-GATES.md)); pre-1.0, so
  the API may still change between minor versions.
- **Defined by:** [spec 01](../../specs/01-ZAAMIN-DURABLE-ENGINE.md) (the normative text; this README explains it).
- **Licence:** MIT OR Apache-2.0. **MSRV:** Rust 1.94.
- **Standalone:** zaamin never depends on daromadar or on another engine.

## Contents

1. [Concepts in five minutes](#concepts-in-five-minutes)
2. [Guarantees and non-guarantees](#guarantees-and-non-guarantees)
3. [A complete example on `MemJournal`](#a-complete-example-on-memjournal)
4. [Writing workflows](#writing-workflows)
5. [Starting, inspecting and cancelling runs](#starting-inspecting-and-cancelling-runs)
6. [Running workers](#running-workers)
7. [Configuration](#configuration)
8. [Cron schedules](#cron-schedules)
9. [Testing](#testing)
10. [Limitations](#limitations)
11. [Working on this crate](#working-on-this-crate)

## Concepts in five minutes

| term | meaning |
|---|---|
| workflow | A type implementing `Workflow`: a name, a version and an async `run(ctx, input)`. Registered in a `Registry`. |
| run | One execution of a workflow with one input. Has a `RunId` (UUIDv7) and a status: `queued`, `running`, `waiting` (timer, promise, lock or retry), `version_missing`, `nondeterministic`, `completed`, `failed`, `cancelled`. |
| journal | The ordered list of a run's context operations (`seq` 0, 1, 2, …) and their results, kept by the store. |
| replay | Re-running a run's body from the top. Each operation finds its recorded entry and returns the stored result; the first operation without an entry runs live. |
| step | `ctx.step(name, input, opts, closure)`: a unit of work with side effects. Retried with backoff until it succeeds or fails terminally; after its result is committed it is never run again for that run. |
| at-most-once step | `ctx.step_at_most_once(…)`: the closure runs only after a start marker is committed, and never twice. If the process dies mid-call the outcome is `Indeterminate`. |
| promise | A named value that something outside the run settles (`resolve` / `reject`), for example a human approval. `ctx.await_promise` parks the run with zero compute until it is settled or its deadline passes. |
| timer | `ctx.sleep` / `ctx.sleep_until`: parks the run until a wake time that is journaled once. |
| lock | `ctx.lock(key)`: a keyed mutex owned by the run (not by the process), with FIFO hand-off. |
| child run | `ctx.enqueue_child::<W>(…)` starts another run; `ctx.await_child` waits for its result. |
| lease | A worker owns a running run through a lease (worker id + epoch + the run row's incarnation + expiry by the store's clock). Every write is fenced by it. |
| store | A `JournalStore`: `MemJournal` (memory) or `PgJournal` (PostgreSQL). The store's clock decides leases and due times. |
| wake signal | A `WakeSignal`: a hint that there may be work ("NOTIFY"). Only a hint: workers also poll. |

The life of a run: `RunAdmin::start` enqueues it (`queued`). A worker claims it (`running`, epoch 1) and executes the
body until it finishes (`completed` / `failed`) or parks (`waiting`). Parking drops the future and releases the
lease: a waiting run costs nothing. When the timer is due, the promise is settled or the lock is handed over, the run
becomes claimable again; a worker claims it (epoch 2), replays the journal and continues.

## Guarantees and non-guarantees

These hold for every store that passes the contract (`assert_journal_contract!`) and is durable (`PgJournal` is;
`MemJournal` loses everything when the process exits).

What zaamin guarantees:

- **G1 – committed steps never re-run.** Once a step's result (success or terminal failure) is in the journal,
  every replay returns that result without calling the closure.
- **G2 – steps are at-least-once.** A step's closure can run more than once *before* its result is committed (a
  crash, a lost lease, a timeout, a retry). `StepCtx::idempotency_key` (`zmn-{run_id}-{seq}`) is the same for every
  attempt on every worker, so the service you call can deduplicate.
- **G3 – at-most-once steps run at most once, ever.** If a replay finds the start marker without a result, the
  step returns `StepError::Indeterminate`, and zaamin never retries it on its own.
- **G4 – first settlement wins.** The first resolve, reject, deadline timeout or cancellation of a promise is final.
  Resolving again with the same value returns `Duplicate`, with another value `Conflict(existing)`. A promise may be
  settled before the workflow creates or awaits it.
- **G5 – no lost wake-ups.** Settling a promise, handing over a lock and parking a run serialize on the run, so a
  resolve that arrives while the run is about to park is never missed. Timers and deadlines are found by the store's
  due index, without any wake signal.
- **G6 – fencing.** A worker whose lease epoch is stale or whose lease has expired by the store clock cannot commit
  anything (`ZaaminError::LeaseLost`). A "zombie" worker that wakes up after a pause does no harm, even when the run
  was deleted by retention and its id enqueued again: the new row has another incarnation. The lease is checked
  before any other argument, so a stale worker always gets `LeaseLost`.
- **G7 – timers are journaled once.** A timer's wake time is fixed when it is first reached and never recomputed;
  a run never resumes from a timer before that time by the store's clock.
- **G8 – keyed locks.** At most one run holds a key; waiters get it in FIFO order; a run's locks are released when
  it unlocks them or reaches a terminal state.
- **G9 – cron ticks materialize at most once** per `(schedule, tick)`, atomically with advancing the schedule.
- **G10 – replay determinism is checked.** At each position the recorded `(kind, name, input hash)` must match what
  the code asks for; extra or missing entries are violations. A violation parks the run `nondeterministic` instead
  of running new code against an old journal.
- **G11 – version pinning.** A run replays only under the exact `(name, version)` it started with; if no live
  worker has that version registered, the run parks as `version_missing` (a run whose cancel was requested is
  finalized instead). Versions go from 1 to `WorkflowKey::MAX_VERSION` (`i32::MAX`).

What zaamin does **not** guarantee (design for these):

- **No exactly-once side effects.** G1–G3 are about the journal, not the remote system. Use an idempotent callee
  keyed by `idempotency_key`, or `step_at_most_once` plus a human or reconciliation path for `Indeterminate`.
- **No latency promises.** A due run resumes at or after its due time, bounded by the poll interval and load.
- **No ordering or fairness between runs** beyond the claim order (priority, then due time, then run id).
- **No scale-out story.** Several workers may share a store (fencing keeps that correct), but the design target is
  one process per user.
- **No detection of nondeterminism that produces the same `(kind, name, input hash)` sequence.**
- **No preemption.** A cancel is seen at the next parking operation, at the next context operation after a lease
  renewal, or by a step closure that watches `StepCtx::cancel`. Nothing aborts a running closure.
- **No sagas or compensation, no automatic migration of runs to a new workflow version.**
- **No confidentiality.** Inputs, outputs, promise values and failure messages are stored as plaintext JSON. Never
  put secrets in them; pass references (daromadar passes `vault://` handles).
- **No lock wait timeouts, and no lock API outside a workflow body.** A run parked `version_missing` or
  `nondeterministic` keeps the locks it holds.

## A complete example on `MemJournal`

`Cargo.toml` of your crate (inside this workspace use `{ workspace = true }`):

```toml
[dependencies]
zaamin-core = "0.0"          # default feature `system`: SystemClock, UuidV7Gen, OsEntropy, TokioSleeper
async-trait = "0.1"
serde       = { version = "1", features = ["derive"] }
serde_json  = "1"
tokio       = { version = "1", features = ["macros", "rt", "time"] }
```

The workflow below renders an invoice (a step), waits for a human approval (a promise with a 24-hour deadline),
sends the invoice exactly once (an at-most-once step) and waits a cool-down (a durable timer). The `main` function
plays both sides: it is the worker and the approver. This example is compiled and run by `cargo test --doc`.

```rust
use std::sync::Arc;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use zaamin_core::system::{OsEntropy, SystemClock, TokioSleeper, UuidV7Gen};
use zaamin_core::{
    AmoOptions, AttemptError, Deadline, MemJournal, PromiseResolver, Registry, RunAdmin, RunFailure,
    RunStatus, Settlement, StartOptions, StepCtx, StepError, StepFailure, StepOptions, Worker, WorkerConfig,
    WorkerId, Workflow, WorkflowContext, WorkflowError,
};

#[derive(Debug, Clone, Serialize, Deserialize)]
struct Invoice {
    id: String,
    amount_cents: u64,
}

#[derive(Debug, PartialEq, Serialize, Deserialize)]
enum Outcome {
    Sent { receipt: String },
    NotApproved,
}

/// A terminal step failure becomes the run's failure.
fn failed(f: StepFailure) -> WorkflowError {
    WorkflowError::Failed(RunFailure { code: f.code, message: f.message })
}

struct SendInvoice;

#[async_trait::async_trait]
impl Workflow for SendInvoice {
    type Input = Invoice;
    type Output = Outcome;
    const NAME: &'static str = "send_invoice";
    const VERSION: u32 = 1;

    async fn run(&self, ctx: &mut WorkflowContext, invoice: Invoice) -> Result<Outcome, WorkflowError> {
        // 1. A step (at-least-once; never re-run once its result is committed). The outer `?` propagates
        //    engine control flow (parking, cancellation, a lost lease); the inner Result is the step's outcome.
        let pdf = ctx
            .step("render_pdf", &invoice.id, StepOptions::default(), |s: StepCtx| async move {
                Ok::<String, AttemptError>(format!("{}.pdf", s.idempotency_key))
            })
            .await?
            .map_err(failed)?;

        // 2. A named promise: the run parks (no task, no memory) until someone settles "approval".
        match ctx.await_promise::<bool>("approval", Deadline::After(24 * 3_600_000)).await? {
            Settlement::Resolved(true) => {}
            _ => return Ok(Outcome::NotApproved), // a "no", a rejection or the deadline
        }

        // 3. The external effect, at most once ever. `Indeterminate` means "it may or may not have happened".
        let id = invoice.id.clone();
        let sent = ctx
            .step_at_most_once("send_mail", &pdf, AmoOptions { timeout_ms: Some(30_000) }, move |s: StepCtx| {
                async move { Ok::<String, AttemptError>(format!("receipt-{id}-{}", s.seq)) }
            })
            .await?;
        let receipt = match sent {
            Ok(r) => r,
            Err(StepError::Failed(f)) => return Err(failed(f)),
            Err(StepError::Indeterminate(_)) => {
                return Err(WorkflowError::Failed(RunFailure {
                    code: "mail_unknown".into(),
                    message: "the mail call may have happened; check the mail log".into(),
                }));
            }
        };

        // 4. A durable timer: its wake time is journaled once and survives restarts.
        ctx.sleep("cool_down", 50).await?;
        Ok(Outcome::Sent { receipt })
    }
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    // The store and the production implementations of the injected clock, ids, entropy and sleeper.
    let clock = Arc::new(SystemClock);
    let store = MemJournal::new(clock.clone(), Arc::new(UuidV7Gen));
    let mut registry = Registry::new();
    registry.register(SendInvoice)?;
    let registry = Arc::new(registry);

    // Start a run (idempotent when you pass `run_id` or `idempotency_key` in StartOptions).
    let admin = RunAdmin::new(store.clone(), registry.clone(), None);
    let invoice = Invoice { id: "inv-7".into(), amount_cents: 12_900 };
    let run = admin.start::<SendInvoice>(&invoice, StartOptions::default()).await?.run_id();

    // A worker. `run_once` is one claim + execute + maintenance pass; a daemon calls `run` instead.
    let config = WorkerConfig::new(WorkerId::new("example-1")?, "localhost", std::process::id());
    let worker = Worker::new(
        store.clone(),
        Arc::new(store.wake()),
        registry,
        clock,
        Arc::new(UuidV7Gen),
        Arc::new(OsEntropy),
        Arc::new(TokioSleeper),
        config,
    )?;

    worker.run_once().await?; // renders the PDF, then parks on "approval"
    let r = admin.get(&run).await?.ok_or("run missing")?;
    assert_eq!(r.status, RunStatus::Waiting);

    // Someone approves: normally an authenticated HTTP handler. `by` is an audit label.
    let resolver = PromiseResolver::new(store.clone(), Some(Arc::new(store.wake())));
    resolver.resolve(&run, "approval", &true, "example:owner").await?;

    worker.run_once().await?; // replays render_pdf from the journal, sends the mail, parks on the timer
    tokio::time::sleep(Duration::from_millis(60)).await;
    worker.run_once().await?; // the timer is due: the run completes

    let r = admin.get(&run).await?.ok_or("run missing")?;
    assert_eq!(r.status, RunStatus::Completed);
    let outcome: Outcome = serde_json::from_value(r.output.ok_or("no output")?)?;
    assert!(matches!(outcome, Outcome::Sent { .. }));
    // The journal shows every recorded operation, in order.
    let kinds: Vec<_> = admin.journal(&run).await?.iter().map(|e| e.kind.as_str()).collect();
    assert_eq!(kinds, ["step", "now", "promise_await", "step_amo", "now", "timer"]);
    Ok(())
}
```

What happened, step by step:

1. Pass 1 claimed the run (epoch 1), ran `render_pdf`, committed its result, journaled the current time (the
   deadline `After(24 h)` is relative to a journaled `now`) and parked on `approval`.
2. `resolve` settled the promise and requeued the run in the same atomic operation.
3. Pass 2 claimed it again (epoch 2) and replayed: `render_pdf` returned its stored result *without* running the
   closure, the await returned `Resolved(true)`, `send_mail` committed its start marker and then its result, and the
   timer parked the run until `now + 50 ms`.
4. Pass 3, after the wake time, replayed everything and completed the run.

The same code runs on PostgreSQL by replacing `MemJournal` with `zaamin_pg::PgJournal` and `MemWake` with
`zaamin_pg::PgWakeSignal`; see the [zaamin-pg README](../zaamin-pg/README.md).

## Writing workflows

### The rules of replay

The body is re-executed from the top on every claim. For that to be correct:

- **Do all side effects and all nondeterminism through the context.** Network calls, file writes and database
  writes go into steps. Read time with `ctx.now_ms()`, randomness with `ctx.random_u64()` and ids with
  `ctx.new_id()`: these are journaled, so a replay sees the same values. Never call `SystemTime::now`, a random
  generator or `Uuid::new_v7` directly in a body.
- **Issue the same operations in the same order** for the same journal. Branching on values that came out of the
  journal (step results, promise settlements, journaled `now`) is fine. Branching on anything else is not.
- **Propagate `Interrupt` with `?`, never swallow it.** Every operation returns `Result<_, Interrupt>`. After an
  interrupt the context is poisoned; the worker acts on the recorded interrupt whatever the body returns.
- **Change the code, bump `VERSION`.** Changing the order, kinds, names or inputs of operations needs a new
  version. Keep the old version registered until no run uses it (`RunAdmin::count_runs_by_version`). Runs never
  move between versions.
- **Keep payloads small and secret-free.** Inputs, outputs, promise values and failure messages are at most
  `payload_max_bytes` (1 MiB) of JSON and are stored in plaintext. No string or key may contain U+0000
  (PostgreSQL cannot store it): such payloads are refused with `NulCharacter` (a step output becomes the step
  failure `output_encode`, a run output fails the run `nul_character`), and U+0000 is removed from failure
  messages. A value may nest at most 100 arrays and objects (`PayloadTooDeep`), because deeper JSON cannot be read
  back.
- **Return values that survive JSON.** A step returns the value decoded from what is stored, live and on replay, so
  both see the same thing. An output that does not decode back into its type (`f64::NAN` becomes `null`) is recorded
  as the step failure `output_encode`. Untyped numbers (`serde_json::Value`) take the form PostgreSQL gives back:
  `1e18` is the integer `1000000000000000000`, `-0.0` is `0.0`.
- **Failure codes** are `[a-z0-9_]{1,64}`. A code you build by hand is cleaned up (lowercased, other characters become
  `_`), not refused.

What the engine checks for you: a different `(kind, name, input hash)` at a recorded position, a missing position
with later entries recorded (a hole, for example after an operation future was dropped half-way), or journal entries
left over after the body returns, park the run `nondeterministic` with the details in `block_detail`. Fix the code
and `RunAdmin::requeue` the run, or cancel it.

### Steps

```rs
let r: Result<Receipt, StepFailure> = ctx
    .step("charge", &order, StepOptions::default(), |s: StepCtx| {
        let client = client.clone();               // `f` is `Fn`: clone captures inside, then move into the future
        async move {
            client
                .charge(&s.idempotency_key)        // stable across attempts and workers: dedupe on it
                .await
                .map_err(|e| AttemptError::retryable("charge_failed", e.to_string()))
        }
    })
    .await?;
```

- `AttemptError::Retryable { code, message, retry_after_ms }` retries with backoff; `retry_after_ms` overrides the
  computed delay (capped at `max_backoff_ms`). `AttemptError::Terminal` fails the step at once.
- `StepOptions { retry: RetryPolicy, attempt_timeout_ms }`. `RetryPolicy::default()` is 5 attempts, 1 s initial
  backoff, ×2.0, at most 60 s, 20 % downward jitter derived from (run, seq, attempt) so it is reproducible. A
  timeout or a panic of one attempt is a retryable error with code `timeout` / `panic`.
- Short backoffs (≤ `inline_backoff_max_ms`, default 2 s) are slept inline; longer ones park the run
  (`waiting/retry`) and free the worker slot. A run that holds a lock never parks on a retry.
- The returned `Ok(Err(StepFailure { code, message, attempts }))` is data: the workflow decides what a failed step
  means. Return `WorkflowError::Failed(RunFailure { code, message })` to fail the run (`code` is `[a-z0-9_]{1,64}`).
- Output values are serialized to JSON and decoded on replay, so `T` must round-trip through serde.

### At-most-once steps

`ctx.step_at_most_once(name, input, AmoOptions { timeout_ms }, f)` takes an `FnOnce` and never retries:

- `Ok(v)` → recorded as completed. `Err(_)` of either kind → recorded as failed (the closure asserts it knows the
  outcome).
- A timeout or a panic while the closure runs, or a crash before its result commits → `StepError::Indeterminate`.
- A cancel request while the closure runs only fires `StepCtx::cancel`; the engine keeps awaiting the closure and
  records what it returns.
- To try again after `Indeterminate`, the workflow must issue a **new** at-most-once step with a different name,
  after a decision only your application can make (ask a human, or consult a durable record that proves the effect
  never started).

### Promises

- `ctx.promise::<T>(name, deadline)` creates a pending promise and returns a handle (use it to tell a resolver the
  `(run_id, name)` pair, normally inside a step). Its `deadline_at_ms` is the effective deadline: the earliest one
  given for the name so far. `ctx.await_promise::<T>(name, deadline)` creates it if needed and
  waits. `ctx.peek_promise::<T>(name)` reads it without waiting (journaled).
- `Deadline::None`, `Deadline::At(epoch_ms)`, or `Deadline::After(ms)` (relative to a journaled `now`). Deadlines only
  shrink: the earliest one given wins.
- The result is `Settlement::Resolved(T) | Rejected(Rejection) | TimedOut | Cancelled`. A resolved value that does
  not decode into `T` fails the run with code `promise_decode`.
- Outside the workflow, `PromiseResolver::resolve(&run_id, name, &value, by)` and `reject(…)` settle it. They return
  `Settled`, `Duplicate` or `Conflict(existing)`, and `RunNotFound` / `RunTerminal` errors. zaamin authenticates
  nobody: authorize callers before you call the resolver.
- Names starting with `zaamin:` or `child:` are reserved for the engine.

### Timers

`ctx.sleep(name, ms)` and `ctx.sleep_until(name, epoch_ms)`. The wake time is computed from the worker clock once and
journaled; whether it is due is decided by the store clock. A run parked on a timer is found by the store's due index,
no wake signal needed.

### Locks

```rs
let a = ctx.lock("account:42").await?;   // parks while another run holds the key
let b = ctx.lock("account:57").await?;   // keys must be taken in ascending byte order
ctx.step("transfer", &t, StepOptions::default(), |s| async move { /* … */ Ok::<_, AttemptError>(()) }).await?;
ctx.unlock(b).await?;
ctx.unlock(a).await?;
```

- Locks belong to runs, not processes: a crashed and reclaimed run still holds its keys. There is no `Drop` release.
- Taking a key that does not sort after every held key is `Fatal(LockOrderViolation)`; taking a held key again is
  `LockReentry`; releasing a key you do not hold is `LockNotHeld`. All fail the run.
- Waiting for a key while holding lower keys is allowed (the order rule rules out deadlocks). Awaiting a promise or
  sleeping while holding any key is `Fatal(LockHeldAcrossSuspend)`.
- A terminal run releases its keys and hands each to its oldest waiter.

### Child runs

`ctx.enqueue_child::<W>(name, &input, ChildOptions::default())` (names of at most 213 bytes) starts a run of `W` (the child id is journaled, so a
replay does not start a second child) and returns a `ChildHandle<W::Output>`. `ctx.await_child(&handle, deadline)`
waits on the reserved promise `child:{name}`: `Resolved(output)`, or `Rejected { code: "child_failed" |
"child_cancelled" }`. With `cancel_with_parent` (default true) a child is cancelled when its parent finishes: a
running child gets a cancel request, any other non-terminal child is finalized `cancelled` in the parent's
transaction (its lock waits are dropped there too). Use children for parallel work; a body itself runs its operations one after another.

### Cancellation inside a body

`RunAdmin::cancel` finalizes a queued or waiting run at once and sets a flag on a running one. The flag is seen at the
next parking operation (it returns `Interrupt::Cancelled` instead of parking), at the next operation after a renewal,
and by `StepCtx::cancel` in a running closure (`is_cancelled()`, `cancelled().await`). A renewal that sees the flag
also ends an inline retry backoff at once. If the worker dies, any worker finalizes the run at its next claim,
whatever versions it registers. `ctx.check_cancelled()` lets a
long loop check it explicitly. `complete` still wins if the body finishes first.

### Read-only accessors

`ctx.run_id()`, `ctx.workflow()`, `ctx.labels()`, `ctx.scheduled_tick()` (for cron runs), `ctx.held_locks()`,
`ctx.is_cancel_requested()` and `ctx.attempt_info()` (claim and reclaim counts; diagnostics only, never branch on it).

## Starting, inspecting and cancelling runs

```rs
let admin = RunAdmin::new(store.clone(), registry.clone(), Some(wake.clone()));

// Idempotent start: repeat it after a crash and you get `Existing` for the same run.
let outcome = admin
    .start::<SendInvoice>(&invoice, StartOptions {
        run_id: Some(RunId(my_own_uuid)),          // or `idempotency_key: Some("invoice:inv-7".into())`
        priority: 0,
        not_before_ms: None,
        labels: serde_json::json!({ "tenant": "acme" }),
        ..StartOptions::default()
    })
    .await?;

let record = admin.get(&outcome.run_id()).await?;        // status, output, failure, lease, counters …
let journal = admin.journal(&outcome.run_id()).await?;   // every recorded operation
admin.cancel(&outcome.run_id(), "customer asked").await?; // Finalized | Requested | AlreadyTerminal
admin.requeue(&outcome.run_id()).await?;                  // after fixing a nondeterministic or missing version
let usage = admin.count_runs_by_version().await?;         // which (name, version) still have live runs
```

A start with the same `run_id` or `idempotency_key` and the same workflow name and input returns `Existing`; with a
different input or name it fails with `IdempotencyConflict`. The workflow version is not compared. The dedupe window
is the retention period: once a terminal run is deleted, its id and key can be used again.

## Running workers

```rs
let worker = Arc::new(Worker::new(store, wake, registry, clock, ids, entropy, sleeper, config)?);
let (stop, shutdown) = CancelSignal::pair();
let task = tokio::spawn({
    let worker = Arc::clone(&worker);
    async move { worker.run(shutdown).await }
});
// … on SIGTERM:
stop.fire();
task.await??;
```

`Worker::run` heartbeats, subscribes to the wake signal *before* its first scan (so no hint is lost), requeues
`version_missing` runs whose version is registered again, and then loops: claim up to the free slots, execute each
claimed run on its own task, run maintenance (promise deadline sweep, version sweep, cron ticks, retention every
`retention_every_ms`), and wait for a hint, a freed slot or the next due time of a run or schedule (at most
`poll_interval_ms`). Beside all of that, every `heartbeat_every_ms`, it heartbeats, and separately requeues its `version_missing` runs
again. Nothing a pass does can delay the heartbeat, because other workers take a worker without one for dead. Work that was due
before the pass and that the pass could not take (all slots full, a schedule left due) does not count as the next due
time, so it cannot delay what comes after it. On shutdown it stops claiming, gives in-flight runs `shutdown_grace_ms` to park or finish, then
fires their cancel signals, releases their leases (they become `queued` again) and marks the worker stopped.

`Worker::run_once` is a single pass that awaits the runs it claimed: use it in tests and tools. It heartbeats while the
pass works and at its end, not before and not between passes; with several workers on one store, use `Worker::run`.
`Worker::take_over_leases(&previous_ids)` expires the leases of a crashed previous process on the same host so its
runs are claimable at once; call it only while you hold your application's single-instance lock.

The version sweep only parks a run when no live worker serves its version: a worker row counts as live while it
is not stopped and its last heartbeat is less than three heartbeat periods old. So several workers with different
registries can share a store.

Each execution keeps its lease alive with a renewal every `renew_every_ms`. The worker presumes the lease lost at
`lease_ms − renew_every_ms / 2` after the start of the last successful renewal: a renewal still pending then is
abandoned (a hung database connection cannot keep the run), and after a failed renewal the worker stops as soon as
the next try would come too late (with the defaults, after two failures). It drops the run without writing; another
worker reclaims it after expiry. A run whose lease expired more than `max_reclaims` times fails with `reclaim_limit`
instead of crashing workers forever; if it was cancelled meanwhile, it ends `cancelled`. A panic in a body fails the run with code `panic`; a panic in a step closure is
a retryable attempt.

## Configuration

`WorkerConfig::new(worker_id, host, pid)` gives these defaults. `Worker::new` validates the struct and returns
`ZaaminError::InvalidConfig { field }` naming the offending field. zaamin reads no files.

| field | default | meaning and rule |
|---|---|---|
| `worker_id` | — | `[A-Za-z0-9._:-]{1,128}`, unique per process (e.g. `<host>-<pid>-<8 hex>`) |
| `host`, `pid` | — | stored in the workers table only |
| `max_concurrent_runs` | 8 | runs executing at once; parked runs hold no slot; > 0 |
| `claim_batch` | 8 | runs per claim; > 0 |
| `lease_ms` | 30 000 | lease length by the store clock; > 0 and ≤ `i64::MAX` |
| `renew_every_ms` | 10 000 | renewal period; > 0 and ≤ `lease_ms / 2` |
| `poll_interval_ms` | 1 000 | longest wait between passes, with or without hints; > 0 |
| `inline_backoff_max_ms` | 2 000 | retry delays up to this are slept inline; 0 = always park (unless a lock is held) |
| `max_reclaims` | 20 | lease expiries before a run fails with `reclaim_limit` |
| `sweep_batch` | 100 | rows per maintenance batch; > 0 |
| `retention_ms` | 30 days | delete terminal runs older than this; `None` keeps them; `Some(0)` is invalid |
| `retention_every_ms` | 3 600 000 | retention pass period; > 0 |
| `heartbeat_every_ms` | 10 000 | workers-table heartbeat period; > 0 |
| `shutdown_grace_ms` | 10 000 | time in-flight runs get at shutdown |
| `payload_max_bytes` | 1 048 576 | largest serialized input (of a run or a schedule), output, promise value or rejection; > 0. The stored form counts. Give the store (`MemJournal::new_with_payload_max`, `PgJournal::with_payload_max`), `RunAdmin` and `PromiseResolver` (`with_payload_max`) the same value |

Injected dependencies (`Clock`, `IdGen`, `Entropy`, `Sleeper`) come from `zaamin_core::system` in production
(`SystemClock`, `UuidV7Gen`, `OsEntropy`, `TokioSleeper`; feature `system`, on by default) or from the `testkit` in
tests. The store's clock is separate: `MemJournal` takes one in `new`, `PgJournal` uses the database clock.

## Cron schedules

```rs
let mut spec = ScheduleSpec::new("nightly-report", "0 2 * * *", "Europe/Berlin", "report", serde_json::json!({}));
spec.misfire_policy = MisfirePolicy::RunOnce;   // Skip | RunOnce (default) | RunAll
spec.misfire_grace_ms = 60_000;                 // Skip: fire the latest missed tick only if this recent
spec.max_catchup = 100;                         // RunAll: fire at most this many missed ticks
let id = admin.schedule(spec).await?;           // upsert by name: same name, same ScheduleId
store.set_schedule_enabled(&id, false).await?;
```

- Expressions are croner syntax with 5 fields (`min hour dom month dow`) or 6 with a leading seconds field. Time
  zones are IANA names resolved by jiff's bundled database; the host zone is never used.
- DST: a local time that does not exist (spring gap) fires at the first instant after the gap; a repeated local time
  (autumn overlap) fires once, at its first occurrence.
- Each due tick becomes one run with idempotency key `cron:{schedule_id}:{tick_ms}`, created in the same atomic step
  that advances the schedule (G9). The run sees the tick through `ctx.scheduled_tick()`.
- Idempotency keys starting with `cron:` are reserved: `enqueue` refuses them (`ReservedName`), so no other run can
  take a tick's key. If such a row exists anyway (written with SQL), the schedule is not advanced and the tick report
  names the run (`TickReport::blocked_by`, log event `cron_tick_key_taken`).
- The schedule input is the input of every run it creates, so it has the same size limit (`payload_max_bytes`).
- Creating, changing or enabling a schedule sends a wake hint, and the worker's wait ends at the next tick: a schedule
  that fires every second also works with a longer `poll_interval_ms`.
- A schedule whose workflow is not registered stays due and fires by its misfire policy once it is.
- A schedule whose stored row cannot be read (after an upgrade or a change by SQL) does not fire and is logged once
  (`cron_schedule_unreadable`); the other schedules fire. `list_schedules` names the bad fields in
  `ScheduleRecord::unreadable`: switch it off, save it again under its name with those fields filled in (they are listed
  with default values), or delete it.
- `plan_ticks` walks at most `TICK_WALK_CAP` (100 000) missed ticks; beyond that the skip count is a lower bound and
  `cron_skip_count_saturated` is logged.

## Testing

### Your workflows

Use `MemJournal` with the `testkit` feature's deterministic clock and ids, so time-dependent paths run instantly:

```toml
[dev-dependencies]
zaamin-core = { version = "0.0", features = ["testkit"] }   # only on dev-dependency edges
```

```rs
use zaamin_core::testkit::{SeqEntropy, SeqIdGen, SimulatedClock};

let clock = SimulatedClock::new(1_767_225_600_000);           // implements Clock and Sleeper
let store = MemJournal::new(clock.clone(), Arc::new(SeqIdGen::new()));
let worker = Worker::new(store.clone(), Arc::new(store.wake()), registry, clock.clone(),
    Arc::new(SeqIdGen::new()), Arc::new(SeqEntropy::new(7)), clock.clone(), config)?;
worker.run_once().await?;            // parks on a 1-hour timer
clock.advance_ms(3_600_000);         // no real waiting
worker.run_once().await?;            // completes
```

To simulate a crash, drop the future of `run_once` while a step closure is blocked, advance the clock past
`lease_ms`, and run a second worker: it reclaims the run and replays it. `MemWake::set_drop_hints(true)` drops every
hint, to prove a scenario does not depend on them.

### Red-team tests

daromadar's security catalogue (spec 14 §10) has three rows whose engine part is tested here, in
`src/redteam/`: SEC-APR-02 (a promise resolved before the workflow awaits it is delivered once; the
first write wins), SEC-EFF-04 (an at-most-once step replayed with a start marker and no result is
`StepIndeterminate` and is never run again) and the engine part of SEC-EFF-05 (a cancel during an
at-most-once step only fires `StepCtx::cancel` and the returned outcome is recorded; a cancel followed by
a crash finalizes the run without replaying the body). Their names start with the row id, so
daromadar's `cargo xtask invariants` finds them.

### Your own store: the contract macro

A new `JournalStore` (another database, a cache, a remote service) is correct when it passes the same contract as
`MemJournal` and `PgJournal`: about 160 cases covering enqueue identity, claims and leases, fencing of every method,
steps and retries, at-most-once markers, promises and deadlines, timers, locks, cancellation, versions, children,
cron, maintenance, and full worker scenarios (crash between steps, determinism violations, approval after restart,
graceful shutdown, …).

```rs
use std::sync::Arc;
use zaamin_core::testkit::{CONTRACT_START_MS, ContractEnv};
use zaamin_core::{JournalStore, WakeSignal};

struct MyEnv { store: Arc<MyStore> }

#[async_trait::async_trait]
impl ContractEnv for MyEnv {
    fn store(&self) -> Arc<dyn JournalStore> { self.store.clone() }
    async fn now_ms(&self) -> i64 { self.store.test_clock_ms() }               // starts at CONTRACT_START_MS
    async fn advance_ms(&self, ms: u64) { self.store.advance_test_clock(ms) }  // moves the *store* clock
    fn wake(&self) -> Arc<dyn WakeSignal> { Arc::new(self.store.wake_signal()) } // must block up to max_wait
}

/// A fresh store per case, or `None` to skip (e.g. the database is not configured).
async fn create() -> Option<MyEnv> { Some(MyEnv { store: MyStore::fresh().await }) }

zaamin_core::assert_journal_contract!(create());   // one #[test] per case, in module `journal_contract`
```

Requirements: the store clock must start at `CONTRACT_START_MS` (2026-01-01T00:00:00Z) and move only through
`advance_ms`; each case gets a fresh, empty store. `PgJournal`'s harness replaces `zaamin.now_ms()` with a function
reading a test table for this. See `src/testkit/contract/` for every case.

### Faults and crashes

- `testkit::FaultyStore` wraps any store and injects transient errors before a call (`fail_next`) or after its
  commit (`fail_after_commit`, an ambiguous commit), records every call (and the leases a claim granted) in a
  `CallLog` and can hold calls at a `Gate` until you let them through one at a time, oldest first (`open`) or the
  oldest call of one method (`open_method`).
- `testkit::sim` runs several workers over one gated `MemJournal` under a generated schedule of advances, crashes,
  crashes right after a step's effect, stalls of one worker (zombies), clock moves, faults, resolves, rejects and
  cancels, and checks the invariants after every store call (committed steps never re-run, at-most-once never twice, epochs never go back, FIFO locks,
  settlements never change, every run terminal at the end with the output its program implies). The fast tier runs
  64 generated cases; the slow tier (`cargo nextest run -p zaamin-core --lib --profile slow`) runs 2,304 cases of up
  to 300 actions over 5 workers.

## Limitations

- `MemJournal` is not durable and holds everything in one mutex: tests, examples and small tools only.
- One workflow body runs its operations sequentially; use child runs for parallelism.
- No lock wait timeouts, no shared (read) locks, no lock API from outside a body or inside a step closure.
- No automatic version migration and no patch markers; old versions stay registered until their runs finish.
- Cron supports croner's syntax without a year field.
- Promise resolvers address runs by `(run_id, name)` with no secret tokens; your application must authenticate and
  authorize every resolve.
- Wake signals are hints; the poll interval bounds the latency when hints are lost.

## Working on this crate

Read [spec 01](../../specs/01-ZAAMIN-DURABLE-ENGINE.md) completely first, then [CLAUDE.md](../../CLAUDE.md),
[CONTRIBUTING.md](../../CONTRIBUTING.md) and the developer guide chapter
[zaamin](../../docs/developer-guide/zaamin.md). Tests live next to the code:

```bash
cargo nextest run -p zaamin-core --lib                    # fast tier (contract on MemJournal, scenarios, 64 sim cases)
cargo nextest run -p zaamin-core --lib --profile slow     # 2,304 sim cases, 10,000-run claim fairness, the 100k cron walk
cargo test -p zaamin-core --doc                           # this README's example
cargo xtask coverage fast                                 # Fast95: ≥ 95 % lines from the fast tier
```
