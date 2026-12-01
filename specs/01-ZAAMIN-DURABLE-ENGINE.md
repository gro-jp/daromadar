# 01 — zaamin Durable Execution Engine

`zaamin` is a standalone durable-execution engine (`MIT OR Apache-2.0`): workflows written as ordinary async Rust
whose context operations (steps, named promises, timers, keyed locks, child runs, journaled clock/random/id reads) are
recorded in a journal so that a run survives process crashes and resumes by replay. It has three crates: `zaamin-core`
(model, traits, worker, in-memory store, contract tests; no I/O), `zaamin-pg` (PostgreSQL store + LISTEN/NOTIFY wake
signal) and `zaamin-valkey` (optional Valkey pub/sub wake signal). daromadar uses it for the `agent_run` workflow
(spec 12), approvals (spec 07), schedules and quota sleeps; zaamin itself knows nothing about daromadar.

## 1. Crates, dependencies and build-vs-buy

| crate | contents | normal dependencies (versions only in spec 00) |
|---|---|---|
| `zaamin-core` | ids, `Clock`/`IdGen`/`Entropy`/`Sleeper` traits, canonical digest, journal model, `JournalStore` + `WakeSignal` traits, `Workflow` + `Registry`, `WorkflowContext`, `RetryPolicy`, cron planning, `Worker`, `PromiseResolver`, `RunAdmin`, `MemJournal`, `MemWake`; feature `testkit`: `SimulatedClock`, `SeqIdGen`, `SeqEntropy`, contract macro, fault-injecting store, simulation harness (enabled only on dev-dependency edges; `testkit` is in spec 00 R8's test-feature set) | serde, serde_json (feature `float_roundtrip`, §3), thiserror, async-trait, uuid (v7, serde), sha2, futures, tracing, tokio (features `sync`, `time`, `macros`, `rt` only), croner (`default-features = false`, features `std`, `jiff`), jiff |
| `zaamin-pg` | `PgJournal: JournalStore`, `PgWakeSignal: WakeSignal`, migrations for schema `zaamin` | zaamin-core, sqlx (`runtime-tokio`, `postgres`, `uuid`, `json`, `tls-rustls-ring-native-roots`), tokio, tracing |
| `zaamin-valkey` | `ValkeyWakeSignal: WakeSignal` | zaamin-core, redis (BSD-3-Clause) [research: deps Q2-fred-license], tokio |

`zaamin-core` has none of sqlx, redis, tokio `net`/`process`/`fs` (enforced by `cargo xtask dag`, spec 00). All
async traits in this spec use `#[async_trait]` (they are used as `Arc<dyn …>`; the `Workflow` trait also needs `Send`
futures to be spawned).

Build-vs-buy record. Restate's server is BSL 1.1 [research: priorart B1a], excluded by the licence rule. Temporal's
Rust SDK needs a separate server cluster [research: priorart B2a]. DBOS for Rust 0.6 is "a pre-production release"
and "A recovery compares step names and not inputs, and only at positions that have a record" [research: priorart
B2b, B3b]. duroxide + duroxide-pg (MIT, "currently in preview", 0.2.x) are the closest match; nothing at 1.0 combines
journal, promises, timers and keyed locks on PostgreSQL [research: priorart B3a]. zaamin is therefore built in-house,
borrowing: Restate's split of promise creation from waiting [research: priorart B1b, B1c], Absurd's "first emit wins"
events [research: priorart B3b], DBOS's call-time sequence allocation [research: priorart B2b], and fencing epochs
plus database-clock leases [research: priorart B3d].

## 2. Guarantees and non-guarantees

The guarantees hold for any store that passes `assert_journal_contract!` (§13) and assume the store is durable
(`MemJournal` is not).

| id | guarantee |
|---|---|
| G1 | **Committed step results never re-run.** Once a step's result (success or terminal failure) is committed, every later replay of that run returns the stored result without invoking the closure. |
| G2 | **Step attempts are at-least-once.** A `step` closure may be invoked more than once for the same journal position (crash, lease loss, timeout or retry before commit). `StepCtx::idempotency_key` is stable across all attempts and workers so the callee can deduplicate. |
| G3 | **At-most-once steps.** A `step_at_most_once` closure is invoked only after its start marker is committed under a valid lease; the marker is unique per (run, seq); so the closure runs at most once ever. If a replay finds the marker without a result, the step resolves to `StepError::Indeterminate` (committed, deterministic, never retried by the engine). |
| G4 | **Promises: first write wins.** The first settlement of a promise (resolve, reject, deadline timeout, cancellation) is final. A later identical resolve returns `Duplicate`; a different one returns `Conflict` with the stored settlement. Settlements may arrive before the workflow creates or awaits the promise. |
| G5 | **No lost wake-ups.** Settling a promise, granting a lock and parking a run on it are serialized on the run row; whichever commits second sees the first. A cancel request and a park of the same run are serialized the same way, so a run whose cancel was requested is never left parked (§5.6). A run parked on a timer or deadline becomes claimable by the store's due index without any wake signal. Wake signals are hints only. |
| G6 | **Fencing.** No write from a worker whose lease epoch is stale, whose token names an earlier incarnation of the run row (a run deleted by retention whose id was enqueued again), or whose lease has expired by the database clock, is committed (`ZaaminError::LeaseLost`). |
| G7 | **Timers are journaled once.** A timer's wake time is fixed on first entry and never recomputed on replay. A run is never resumed from a timer before its wake time by the store's clock. |
| G8 | **Keyed locks.** At most one run holds a key. Waiters are granted in FIFO order of their enqueue. A lock is released when its holder releases it or reaches a terminal state. |
| G9 | **Cron ticks materialize at most once.** For each (schedule_id, tick_ms) at most one run is created; materialization and `next_tick_ms` advance commit in one transaction. |
| G10 | **Replay determinism is checked.** At every journal position the recorded (kind, name, input hash) must equal what the code requests; trailing or missing entries are violations. Violations park the run as `nondeterministic` instead of executing different code against the journal. |
| G11 | **Version pinning.** A run replays only under the exact (workflow name, version) it was started with; if no live worker registers a matching handler, the run parks as `version_missing` (a run whose cancel was requested is finalized instead, §5.6). |

Non-guarantees (callers must design for these):

- No exactly-once external effects. G1–G3 cover the journal, not the remote side. A remote effect needs either a
  callee that deduplicates on `idempotency_key` or `step_at_most_once` plus a human/reconciliation path for
  `Indeterminate` [consult: codex Q2, agy Q2].
- No latency or timing guarantees. A due run is resumed at or after its due time, bounded by the poll interval and
  load; numbers in this spec are defaults, not promises.
- No ordering between different runs, and no fairness beyond the claim order of §9.2 (no primary source documents
  `SKIP LOCKED` fairness [research: priorart B3d]; a starvation test is required instead).
- No multi-process scale-out or replica convergence. Several workers may share a store (fencing keeps that correct),
  but v1 runs one `daromadar serve` process per user (brief §1).
- No detection of nondeterminism that produces the same (kind, name, input hash) sequence.
- No preemption: cancellation is observed at the next fenced store write, at the next context operation after a claim
  or lease renewal, or at lease renewal. A running closure is only asked to stop through `StepCtx::cancel`. A run
  whose cancel was requested is never parked (§5.6 cancellation fence). Lease loss is observed the same way, at the
  next fenced store write (G6) or at lease renewal.
- No compensation/saga hooks; no automatic migration of runs between workflow versions.
- No confidentiality: inputs, outputs, promise values and failure messages are stored in plaintext JSON. Callers must
  never put secret material in them (daromadar passes `vault://` handles only, CLAUDE.md 1.5).
- Lock waits have no timeout in v1; a run parked `version_missing` or `nondeterministic` keeps the locks it holds.
- Keyed locks are workflow-context operations only (§5.5). There is no API to acquire or release a zaamin lock from
  outside a workflow body, from another process, or from inside a step closure; contention parks the run, it never
  times out. Process-local mutual exclusion with a wait timeout (daromadar's `SandboxLocks`, spec 06 §12.1) is not
  built on zaamin locks.

## 3. Identifiers, time and injected nondeterminism

```rust
#![forbid(unsafe_code)]
pub struct EpochMs(pub i64);                     // ms since Unix epoch
pub struct RunId(pub uuid::Uuid);                // UUIDv7 from IdGen, or caller-chosen (§8); Display = lowercase hyphenated
pub struct ScheduleId(pub uuid::Uuid);
pub struct WorkerId(pub String);                 // 1..=128 chars, [A-Za-z0-9._:-]
pub struct WorkflowKey { pub name: String, pub version: u32 } // name 1..=128 [a-z0-9_.-], version 1..=i32::MAX
pub struct LeaseToken { pub run_id: RunId, pub worker_id: WorkerId, pub epoch: i64, pub incarnation: i64 }

pub trait Clock: Send + Sync + 'static { fn now_ms(&self) -> i64; }
pub trait IdGen: Send + Sync + 'static { fn new_uuid(&self) -> uuid::Uuid; }      // v7 in production
pub trait Entropy: Send + Sync + 'static { fn next_u64(&self) -> u64; }
#[async_trait::async_trait]
pub trait Sleeper: Send + Sync + 'static { async fn sleep_ms(&self, ms: u64); }
```

All derive `Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize` (LeaseToken: no serde).
`WorkflowKey::MAX_VERSION = i32::MAX` keeps every version in a signed 32-bit column (§10.1); `WorkflowKey::validate`
(used by `Registry::register`, `enqueue`, `ScheduleSpec::validate` and every store method that takes a key list:
`claim`, `mark_version_missing`, `requeue_version_missing`, `materialize_due_ticks`, `heartbeat_worker`) refuses
a larger version with `InvalidName { what: "workflow_version" }` (`InvalidSchedule { field: "workflow_version" }`
for a schedule). `LeaseToken::incarnation` is the run row's incarnation: a store-wide number that no other row
inserted into the same store carries, also after retention deleted a run (§8). Production impls live
in `zaamin_core::system` (feature `system`, default on): `SystemClock`, `UuidV7Gen`, `OsEntropy`, `TokioSleeper`, each
with `#[allow(clippy::disallowed_methods)]` and a comment (brief §3). `daromadar-daemon` may pass its own adapters
instead.

Clock rules:
- Lease expiry and "is this due" decisions are made by the **store's** clock: in `zaamin-pg` the database clock via
  `zaamin.now_ms()` (§10.1), never the worker clock [research: priorart B3d]; in `MemJournal` its injected `Clock`.
- Values the workflow observes (`ctx.now_ms()`, `sleep(dur)` wake times, promise `Deadline::After`) come from the
  worker's `Clock` and are journaled. On one host both clocks are the same OS clock; skew between them shifts timer
  firing by the skew and never affects fencing.

Canonical digest (`zaamin_core::canon`): `digest(kind: &str, name: &str, value: &serde_json::Value) -> [u8; 32]` =
SHA-256 over `b"ZMN1"`, then fields `tag:u8, len:u32 BE, bytes` for `kind`, `name`, and the value encoded
recursively: null `0x00`, false `0x01`, true `0x02`, number `0x03` + `Number::to_string()` bytes, string `0x04` +
UTF-8, array `0x05` + count + elements, object `0x06` + count + (key, value) pairs **sorted by key bytes**. serde_json
output is never hashed directly (brief §3). Hashes are computed from the in-memory value at call time, never from a
value read back from JSONB. Stores compute `input_digest` (§8) and the settlement digest (§10.6) from the in-memory
value in stored form (below).

Stored form of a JSON value (`limits::normalize_json`). `JSONB` keeps numbers as exact decimals and prints them
without an exponent or a negative zero, so `1e18` comes back as the integer `1000000000000000000` and `-0.0` as
`0.0`. Every store therefore keeps, and every method returns, the normalized value: a float that `serde_json` prints
with a positive exponent and whose decimal digits fit an `i64` or `u64` is that integer, `-0.0` is `0.0`, everything
else is unchanged. `zaamin-core` enables `serde_json`'s `float_roundtrip`, because the default parser may return a
neighbouring float and refuses the decimal form of the largest ones. Normalization is idempotent and predicts
`JSONB` exactly (integration test `normalized_numbers_are_what_jsonb_gives_back`), so a value observed live, the
stored value and the value a replay reads are equal.

Limits (configurable, `ZaaminError::PayloadTooLarge` / `InvalidName` when exceeded): serialized payload
(run or schedule input/output/promise value or rejection) ≤ `payload_max_bytes` (default 1 MiB), measured in stored form (a
rejection as its stored value `{"code", "message"}`, after the message was truncated); container nesting of every stored JSON
value ≤ `limits::MAX_JSON_DEPTH = 100` (`ZaaminError::PayloadTooDeep`, code `payload_too_deep`: `serde_json` parses at
most 127 levels, and the engine's wrappers, such as a settlement, need room below that); step, promise and timer names 1..=256
bytes of printable ASCII; child names 1..=213 bytes (§5.7); lock keys 1..=256 bytes; promise names starting with `zaamin:` or `child:` and
idempotency keys starting with `cron:` (§12) or, outside `enqueue_child`, `child:` (§5.7) are reserved for the engine
(`ZaaminError::ReservedName`).

## 4. Workflows and the registry

```rust
#[async_trait::async_trait]
pub trait Workflow: Send + Sync + 'static {
    type Input: Serialize + DeserializeOwned + Send + 'static;
    type Output: Serialize + DeserializeOwned + Send + 'static;
    const NAME: &'static str;
    const VERSION: u32;
    async fn run(&self, ctx: &mut WorkflowContext, input: Self::Input) -> Result<Self::Output, WorkflowError>;
}

pub enum WorkflowError { Interrupt(Interrupt), Failed(RunFailure) }
impl From<Interrupt> for WorkflowError { /* … */ }
pub struct RunFailure { pub code: String, pub message: String }   // code: [a-z0-9_]{1,64}; message ≤ 4 KiB, no secrets
// Codes built through the public fields (RunFailure, AttemptError) are sanitized, not refused (`RunFailure::storable`,
// `StepFailure::storable`): U+0000 removed, ASCII lowercased, any other character `_`, 64 bytes; empty → "unspecified".

pub struct Registry { /* BTreeMap<WorkflowKey, Arc<dyn ErasedWorkflow>>, current: BTreeMap<String, u32> */ }
impl Registry {
    pub fn new() -> Self;
    pub fn register<W: Workflow>(&mut self, w: W) -> Result<(), ZaaminError>;       // duplicate key → error
    pub fn set_current(&mut self, name: &str, version: u32) -> Result<(), ZaaminError>; // default: highest registered
    pub fn current_version(&self, name: &str) -> Option<u32>;
    pub fn keys(&self) -> Vec<WorkflowKey>;                                         // sorted
    pub fn get(&self, key: &WorkflowKey) -> Option<Arc<dyn ErasedWorkflow>>;
}
#[async_trait::async_trait]
pub trait ErasedWorkflow: Send + Sync {
    async fn run_json(&self, ctx: &mut WorkflowContext, input: serde_json::Value)
        -> Result<serde_json::Value, WorkflowError>;
}
```

Versioning rules:
- A run records `(workflow_name, workflow_version)` at enqueue; new runs use `current_version(name)`.
- Changing the order, kinds, names or inputs of context operations requires a new `VERSION`. Old versions stay
  registered until no non-terminal run uses them (`RunAdmin::count_runs_by_version`).
- The worker claims only runs whose key is in `registry.keys()`, and runs whose cancel was requested whatever their
  key (claim SQL §10.3; `execute` step 2 finalizes them without a handler). A due run whose key no live worker
  registers is set to `version_missing` (§9.4); at worker startup and every `heartbeat_every_ms` after it,
  `version_missing` runs whose key is now registered are requeued. Nothing replays a run under a different version.
- Input decode failure at run start → run `failed` with code `input_decode`; so is a run whose stored input or labels
  the store itself cannot decode (`ClaimedRun::unreadable`, §10.3). A panic in the workflow body (outside a
  step closure) → run `failed` with code `panic` (replay would panic again).

## 5. WorkflowContext API

All operations take `&mut self`, so a workflow issues context operations sequentially; parallel work is expressed as
child runs (§5.7). Each operation allocates the next journal sequence number `seq` at call time [research: priorart
B2b]. Every operation returns `Result<_, Interrupt>`; workflow code propagates `Interrupt` with `?` and must not
swallow it. After any `Interrupt` the context is poisoned: every later operation returns the same `Interrupt` and
the worker acts on the recorded interrupt regardless of what `run` returns.

Non-journaled accessors (fixed for the run): `run_id() -> &RunId`, `workflow() -> &WorkflowKey`, `labels() ->
&serde_json::Value`, `scheduled_tick() -> Option<ScheduledTick>` (set for cron-created runs, §12), `attempt_info()
-> RunAttemptInfo { claim_count, reclaim_count }` (diagnostics only; must not influence control flow).

```rust
pub enum Interrupt {
    Suspended(SuspendReason),   // run already parked by the store; drop the future
    Cancelled,                  // cancel requested; worker finalizes as cancelled
    LeaseLost,                  // fenced write rejected; worker stops touching this run
    Blocked(BlockReason),       // run parked as nondeterministic
    Fatal(ZaaminError),         // programming error (lock misuse, reserved name …): run failed
    Store(StoreError),          // backend unavailable/ambiguous; worker abandons, lease expiry reclaims
}
pub enum SuspendReason { Timer { wake_at_ms: i64 }, Promise { name: String }, Lock { key: String },
                         Retry { seq: u32, retry_at_ms: i64 } }
pub enum BlockReason { DeterminismViolation(Box<DeterminismViolation>) }
pub struct DeterminismViolation { pub run_id: RunId, pub seq: u32,
    pub recorded: Option<EntryFingerprint>, pub requested: Option<EntryFingerprint> }
pub struct EntryFingerprint { pub kind: EntryKind, pub name: String, pub input_hash: [u8; 32] }
```

### 5.1 Steps

```rust
impl WorkflowContext {
    pub async fn step<I, T, F, Fut>(&mut self, name: &str, input: &I, opts: StepOptions, f: F)
        -> Result<Result<T, StepFailure>, Interrupt>
    where I: Serialize, T: Serialize + DeserializeOwned + Send,
          F: Fn(StepCtx) -> Fut + Send, Fut: Future<Output = Result<T, AttemptError>> + Send;

    pub async fn step_at_most_once<I, T, F, Fut>(&mut self, name: &str, input: &I, opts: AmoOptions, f: F)
        -> Result<Result<T, StepError>, Interrupt>
    where I: Serialize, T: Serialize + DeserializeOwned + Send,
          F: FnOnce(StepCtx) -> Fut + Send, Fut: Future<Output = Result<T, AttemptError>> + Send;
}
pub struct StepOptions { pub retry: RetryPolicy, pub attempt_timeout_ms: Option<u64> } // Default: RetryPolicy::default(), None
pub struct AmoOptions { pub timeout_ms: Option<u64> }
pub enum AttemptError {
    Retryable { code: String, message: String, retry_after_ms: Option<u64> },
    Terminal  { code: String, message: String },
}
pub struct StepFailure { pub code: String, pub message: String, pub attempts: u32 }
pub enum StepError { Failed(StepFailure), Indeterminate(StepIndeterminate) }
pub struct StepIndeterminate { pub step: String, pub seq: u32, pub started_at_ms: i64 }
pub struct StepCtx {
    pub run_id: RunId, pub seq: u32, pub name: String, pub attempt: u32,
    pub idempotency_key: String,          // "zmn-{run_id}-{seq}", identical for every attempt
    pub cancel: CancelSignal,             // fires on cancel request, lease loss or shutdown
}
pub struct CancelSignal { /* tokio::sync::watch::Receiver<bool> */ }
impl CancelSignal { pub fn is_cancelled(&self) -> bool; pub async fn cancelled(&self); }
```

`f` is called once per attempt (step 4, and again after each retry in step 6), so a closure must not move its
captures into the returned future. It clones each owned capture inside the closure body before building an
`async move` future. `step_at_most_once` takes `FnOnce` and calls `f` at most once.

`step` algorithm (input hash `h = canon::digest("step", name, to_value(input))`):
1. Check the in-memory cancel flag (§5.6) → `Interrupt::Cancelled`; then the determinism check at `seq` (§5.8).
2. Recorded `completed` → decode and return `Ok(Ok(v))`; recorded `failed` → `Ok(Err(failure))`.
3. Recorded `retry_wait{attempt, retry_at}`: if `retry_at > max(worker now, claim db_now)` → park via
   `record_step_retry(park = true)` → `RetryOutcome::Parked` gives `Interrupt::Suspended(Retry)`,
   `RetryOutcome::Cancelled` gives `Interrupt::Cancelled` (§5.6); else continue with `attempt + 1`.
4. Flush buffered local entries (§5.4), then invoke `f(StepCtx)` with `catch_unwind`, and `attempt_timeout_ms` via
   the `Sleeper`. A panic becomes `Retryable{code: "panic"}`; a timeout becomes `Retryable{code: "timeout"}`.
5. `Ok(v)` → encode `v`, bring it to stored form (§3) and decode it again into `T` → `record_step_result(completed)`
   → return the **decoded** value, which is what every replay returns. A value that does not encode, cannot be stored
   or does not decode (`f64::NAN` encodes as `null`) is recorded `failed` (`output_encode`, `payload_too_large`,
   `payload_too_deep`), never as a success. `Terminal` → `record_step_result(failed)` → return
   `Ok(Err(..))`. `Retryable` with `attempt == retry.max_attempts` → `failed` with the last code/message.
6. Otherwise compute the delay (§6). If the run holds a lock or `delay ≤ inline_backoff_max_ms`: record
   `retry_wait` without parking, sleep inline (lease keeps renewing), check the in-memory cancel flag
   (→ `Interrupt::Cancelled`), go to 4. Else record with `park = true` → `Interrupt::Suspended(Retry)`, or
   `Interrupt::Cancelled` when the store returns `RetryOutcome::Cancelled` (§5.6).

An attempt interrupted by a crash leaves no row (or the previous `retry_wait` row) and is re-run with the same attempt
number after reclaim; reclaims are bounded separately by `max_reclaims` (§9.3).

`step_at_most_once` (kind `step_amo`): no automatic retries.
1. Determinism check. Recorded `completed`/`failed` → return it. Recorded `indeterminate` → `Ok(Err(Indeterminate))`.
2. Recorded `started` (marker, no result) → `mark_indeterminate` (fenced) → `Ok(Err(Indeterminate))`.
3. No record → `record_step_started` (fenced, flushes local entries in the same transaction). `StartOutcome::Cancelled`
   (a cancel was requested, §5.6) → only the locals were committed, no marker exists, `f` is never invoked, and the
   operation returns `Interrupt::Cancelled`. Only after `StartOutcome::Started` commits, invoke `f`;
   `StartOutcome::AlreadyStarted` (another call inserted the marker, for example a start whose commit was ambiguous)
   goes to step 2 instead. `Ok(v)` → `record_step_result(completed)` (encoded and decoded as in `step` step 5);
   `Err(_)` (either variant) → `failed` (the closure asserts by
   returning an error that it knows the outcome; a closure that cannot know must return `Ok` with its own
   "unknown" payload or let the timeout fire). Only a timeout or a panic while the closure runs →
   `mark_indeterminate` without a result. A cancel request while the closure runs only fires `StepCtx::cancel`: the
   engine does not drop the closure's future, keeps awaiting it (the lease keeps renewing) and records whatever it
   returns as above; the next context operation then returns `Interrupt::Cancelled` (§5.6). Lease loss and shutdown
   past `shutdown_grace_ms` (§9.2) are not cancel requests: the future is dropped with no write, the `started` marker
   stays, and it becomes `indeterminate` at the next replay (step 2) or when the run is finalized (§7.1).
4. The engine never retries after `Indeterminate`. To try again, the workflow issues a new `step_at_most_once` with a
   different name, after an explicit decision by the embedding application. For daromadar that decision is either
   owner approval or a durable record that proves the closure's effect never started: the call ledger still reads
   `approved` because the closure's first action, the CAS `approved → executing`, never committed (spec 12 §7.4,
   retry as `exec:{id}:r1`). zaamin cannot make that judgement itself; it only guarantees that the new name gets its
   own start marker and its own at-most-once invocation.

### 5.2 Named promises

```rust
pub enum Deadline { None, At(i64), After(u64) }       // After: relative to journaled ctx.now at first entry
pub struct PromiseHandle<T> { pub run_id: RunId, pub name: String, pub deadline_at_ms: Option<i64>, _t: PhantomData<T> }
pub enum Settlement<T> { Resolved(T), Rejected(Rejection), TimedOut, Cancelled }
pub struct Rejection { pub code: String, pub message: String }

impl WorkflowContext {
    pub async fn promise<T: DeserializeOwned>(&mut self, name: &str, deadline: Deadline)
        -> Result<PromiseHandle<T>, Interrupt>;
    pub async fn await_promise<T: DeserializeOwned>(&mut self, name: &str, deadline: Deadline)
        -> Result<Settlement<T>, Interrupt>;
    pub async fn peek_promise<T: DeserializeOwned>(&mut self, name: &str)
        -> Result<Option<Settlement<T>>, Interrupt>;   // journaled read; never parks
}
```

Semantics (brief §6.3):
- Promises are keyed `(run_id, name)`; there are no secret ids. External code addresses them by (run_id, name)
  through `PromiseResolver` (§8); resolvers are authenticated services of the embedding application.
- `promise(name, deadline)` (kind `promise_create`) is idempotent: it upserts the row `pending` if absent and returns
  a handle whose `deadline_at_ms` is the effective deadline after the call (journaled in the entry's `wake_at_ms`, so
  a replay reports the same one). The workflow then delivers `(run_id, name)` to whoever will resolve it, normally inside a step.
- `await_promise(name, deadline)` (kind `promise_await`) creates the row if absent, returns immediately if settled,
  else parks the run (zero compute: the future is dropped and the lease released).
- Deadlines only shrink: effective deadline = min of all non-`None` deadlines given by `promise`/`await_promise`
  for that name, stored on the row. A pending promise whose deadline has passed by the store clock is settled
  `TimedOut` by whichever comes first: the await, the deadline sweep (§9.4) or a resolver (which then gets
  `Conflict{TimedOut}`).
- An `await_promise` that finds the promise pending on a run whose cancel was requested does not park: the store
  returns `AwaitOutcome::Cancelled` and the context returns `Interrupt::Cancelled` (§5.6).
- A resolve may arrive before `promise`/`await_promise`: the row is created `created_by_run = false` and settled.
- While the run is not parked on that promise, a settlement only records the value (no requeue). If the run is
  parked on it, the same transaction requeues the run and emits a wake hint.
- The settlement observed by `await_promise`/`peek_promise` is written into the journal entry; replay returns it.
- A resolved value that fails to decode into `T` → run `failed` with code `promise_decode` (a programming error in
  the resolver; resolvers should use the typed `PromiseResolver`).
- Awaiting while holding any lock → `Interrupt::Fatal(LockHeldAcrossSuspend)`, checked by the context and again by
  the store [research: priorart B1b].
- When a run reaches a terminal state, its pending promises become `cancelled`.

### 5.3 Timers

```rust
impl WorkflowContext {
    pub async fn sleep(&mut self, name: &str, duration_ms: u64) -> Result<(), Interrupt>;
    pub async fn sleep_until(&mut self, name: &str, wake_at_ms: i64) -> Result<(), Interrupt>;
}
```
First entry: `wake_at = sleep_until arg` or `journaled now + duration`; the entry (kind `timer`, input hash over the
name only) and `wake_at` are written by `park_timer`, which in the same transaction either returns `Elapsed` (store
clock ≥ wake_at; entry state `fired`) or parks the run (`waiting/timer`, `next_wake_at_ms = wake_at`), except that a
run whose cancel was requested is not parked: the entry stays `waiting` and the store returns `TimerOutcome::Cancelled`
(→ `Interrupt::Cancelled`, §5.6). Replay reads
`wake_at` from the entry and never recomputes it [consult: agy Part 1 specs/01]. Sleeping while holding a lock →
`Fatal(LockHeldAcrossSuspend)`.

### 5.4 Journaled values

```rust
impl WorkflowContext {
    pub fn now_ms(&mut self) -> Result<i64, Interrupt>;        // kind "now"
    pub fn random_u64(&mut self) -> Result<u64, Interrupt>;    // kind "random"
    pub fn new_id(&mut self) -> Result<uuid::Uuid, Interrupt>; // kind "new_id"
}
```
Live: take the value from `Clock`/`Entropy`/`IdGen`, append to an in-memory buffer of **local entries**. Replay:
return the recorded value. The buffer is flushed in the same transaction as the next store write, and always before a
step closure is invoked, so no value that reached an external effect can be regenerated differently. A crash before
the flush discards values nobody outside the process observed.

### 5.5 Keyed locks

```rust
pub struct LockHandle { pub key: String }
impl WorkflowContext {
    pub async fn lock(&mut self, key: &str) -> Result<LockHandle, Interrupt>;      // kind "lock_acquire"
    pub async fn unlock(&mut self, handle: LockHandle) -> Result<(), Interrupt>;   // kind "lock_release"
    pub fn held_locks(&self) -> &[String];
}
```
- Scope: `lock`/`unlock` are journal operations issued by the workflow body between other context operations. A
  step closure cannot call them (the context is mutably borrowed for the step), and no external API acquires,
  releases or inspects-and-takes a lock. A workflow that needs a key held across a step locks before the step and
  unlocks after it; it cannot await a promise or sleep in between (§5.2, §5.3).
- Locks belong to runs, not workers: a reclaimed run still holds its locks. There is no `Drop` release (an async
  release cannot run in `Drop`, and a crashed process runs no destructors) [consult: codex Q1, agy Q1].
- Free key → granted in the acquire transaction. Held by another run → waiter appended (FIFO), run parked
  `waiting/lock`; the release transaction hands the lock to the oldest waiter and requeues it. Held by another run
  and the run's cancel was requested → no waiter row, no park, `LockOutcome::Cancelled` (→ `Interrupt::Cancelled`,
  §5.6).
- Acquiring a key the run already holds → `Fatal(LockReentry)`. Releasing a key not held → `Fatal(LockNotHeld)`.
  Acquiring while holding other keys requires the new key to sort after all held keys (byte order), else
  `Fatal(LockOrderViolation)`; this rules out lock-order deadlocks between runs.
- On terminal state (completed, failed, cancelled) all held locks are released with hand-off and all waiter rows of
  the run are deleted, in the finalizing transaction (orphan release).

### 5.6 Cancellation

```rust
impl WorkflowContext {
    pub fn check_cancelled(&mut self) -> Result<(), Interrupt>;   // not journaled
    pub fn is_cancel_requested(&self) -> bool;
}
```
Every context operation also checks the flag first. The flag is set from `ClaimedRun::cancel_requested`, every
lease renewal and every store outcome that reports `Cancelled` (cancellation fence, below); renewal also fires
`StepCtx::cancel` for an in-flight closure. Firing `StepCtx::cancel` never aborts the closure: the engine keeps
awaiting it and records its result (`step` and `step_at_most_once` alike, §5.1); the closure decides whether and how
to stop. A cancel of a run that is not `running` finalizes it directly (§7.1).

Cancellation fence. `cancel_run` and every fenced write lock the same `zaamin.runs` row, so they serialize. The fence
SELECT of every fenced write (§10.4) also returns `cancel_requested_at_ms IS NOT NULL`, and the context flag is set
from it whenever the operation's outcome reports it (the `Cancelled` variants of §8).
- A parking transition (`park_timer` not due, `promise_await` pending, `lock_acquire` contended,
  `record_step_retry(park = true)`) that finds the flag set commits its locals and journal entry and inserts no
  lock-waiter row. It leaves the run `running` under the same lease and returns `Cancelled`. The context then returns
  `Interrupt::Cancelled` and the worker calls `finish_cancelled`.
- If the worker dies before `finish_cancelled`, the lease expires and the reclaim finalizes the run at `execute`
  step 2 (§9.2).
- If the park commits first, `cancel_run` sees `waiting` and finalizes directly (§7.1).
- `record_step_started` that finds the flag set commits only the locals and returns `Cancelled`. The closure is never
  invoked.
- `block` (determinism violation) that finds the flag set finalizes the run `cancelled` in the same transaction
  instead of parking it `nondeterministic` (the state `cancel_run` of a blocked run gives), so a cancel committed
  just before the block is not left on a run without a wake time.
- A `step` invocation that makes no store write, and each inline-retry re-invocation (§5.1 step 6), checks the
  in-memory flag first. An inline retry backoff is ended at once when the renewal reports the cancel (or the lease
  is lost), so a run that holds a lock reaches `finish_cancelled` and hands the key on. Their observation latency is
  bounded by `renew_every_ms`.
- `complete` and `fail` commit even when a cancel was requested. The first terminal transition wins, and
  `CancelOutcome::Requested` does not promise final status `cancelled`.
- The other fenced writes (`commit_entries`, `record_step_result`, `mark_indeterminate`, `promise_create`,
  `promise_peek`, `lock_release`, `enqueue_child`) have no `Cancelled` outcome: they commit normally, and the
  context observes the cancel at the next parking transition, `record_step_started`, operation-start flag check or
  renewal.
- A run whose cancel was requested is never swept to `version_missing` (§9.4), and every worker's `claim` takes it
  when due whatever its key, so the reclaim below needs no handler of the run's version.

A run whose worker crashed after a cancel request is finalized by `execute` step 2 (§9.2) without replaying the
body, so code that would have run after the interrupted step never runs; finalize marks its `started` at-most-once
entries `indeterminate` (§7.1). An embedding application that keeps its own records of in-flight effects must
reconcile them itself after termination (daromadar: spec 12 §10.3, `LedgerStore::repair_orphan_executing`).

### 5.7 Child runs

```rust
pub struct ChildOptions { pub priority: i16, pub labels: serde_json::Value, pub cancel_with_parent: bool } // default true
pub struct ChildHandle<T> { pub run_id: RunId, pub name: String, _t: PhantomData<T> }
impl WorkflowContext {
    pub async fn enqueue_child<W: Workflow>(&mut self, name: &str, input: &W::Input, opts: ChildOptions)
        -> Result<ChildHandle<W::Output>, Interrupt>;                       // kind "child"
    pub async fn await_child<T: DeserializeOwned>(&mut self, h: &ChildHandle<T>, deadline: Deadline)
        -> Result<Settlement<T>, Interrupt>;   // = await_promise("child:{name}")
}
```
The child's run id comes from a journaled `new_id` and is passed as `EnqueueRequest::run_id`; the child row is
inserted in the same transaction as the journal entry with idempotency key `child:{parent_run_id}:{name}`, under the
run-identity rules of §8. The key must fit 256 bytes, so a child name has at most 213; the context checks it before
it takes the `new_id` (`InvalidName { what: "child_name" }`). When the child reaches a terminal state, its finalizing
transaction settles the parent's promise `child:{name}`: `Resolved(output)`, `Rejected{code: "child_failed" |
"child_cancelled"}`. When a parent reaches a terminal state, its non-terminal `cancel_with_parent` children are
cancelled: a `running` child gets a cancel request; a `queued`, `waiting`, `version_missing` or `nondeterministic`
child is finalized `cancelled` in the parent's finalizing transaction, together with its own children of the same
kind (§10.7).

### 5.8 Determinism check

Entry kinds: `step`, `step_amo`, `now`, `random`, `new_id`, `timer`, `promise_create`, `promise_await`,
`promise_peek`, `lock_acquire`, `lock_release`, `child`. Input hash inputs: step/step_amo = the `input` argument;
child = `{"workflow": name, "version": v, "input": …}`; lock = key; timer/promise = `null` (name is hashed anyway);
now/random/new_id = `null` with name `""`.

Replay state: the journal loaded at claim, ordered by `seq`. For a requested operation at `seq`:
- recorded entry exists and `(kind, name, input_hash)` equal → use it;
- recorded entry differs → `DeterminismViolation{recorded: Some, requested: Some}`;
- no recorded entry, but a later one is recorded (an interior hole) → `DeterminismViolation{recorded: None,
  requested: Some}` before any closure is invoked;
- no recorded entry at the end of the history → live execution from here on.
The check comes before the lock-misuse checks of §5.2, §5.3 and §5.5 (for an operation that journals a `now` first,
both positions are checked), so changed code that misuses a lock blocks the run with its locks instead of failing it.
When `run` returns `Ok`, recorded entries with `seq` beyond the last requested one → violation
`{recorded: Some, requested: None}`. A violation parks the run `nondeterministic` with the violation in
`block_detail`; an operator can fix the code and `requeue`, or cancel.

## 6. RetryPolicy (integer math)

```rust
pub struct RetryPolicy {
    pub max_attempts: u32,        // >= 1; 1 = no retry
    pub initial_backoff_ms: u64,
    pub max_backoff_ms: u64,
    pub multiplier_x100: u32,     // 200 = 2.0x; >= 100
    pub jitter_x100: u32,         // 0..=100: share of the delay that is randomized downward
}
impl Default for RetryPolicy { /* 5, 1_000, 60_000, 200, 20 */ }
impl RetryPolicy {
    pub fn validate(&self) -> Result<(), ZaaminError>;
    /// attempt = number of the attempt that just failed (1-based)
    pub fn delay_ms(&self, run_id: &RunId, seq: u32, attempt: u32) -> u64;
}
```
`delay_ms`: `d = initial`; repeat `attempt − 1` times `d = min(max, d.saturating_mul(multiplier_x100 as u64) / 100)`;
`d = min(d, max)`; jitter `j = d * jitter_x100 / 100`; `r = u64::from_be_bytes(SHA-256("ZMNJ" ‖ run_id bytes ‖ seq
BE ‖ attempt BE)[0..8])`; result `d − (if j == 0 { 0 } else { r % (j + 1) })`. No floating point; reproducible
without journaling entropy. `AttemptError::Retryable{retry_after_ms: Some(x)}` replaces the computed delay with
`min(x, max_backoff_ms)`.

## 7. State machines

### 7.1 Run

Statuses: `queued`, `running`, `waiting` (with `wait_kind ∈ {timer, promise, lock, retry}`), `version_missing`,
`nondeterministic`, `completed`, `failed`, `cancelled`. Terminal: the last three. `next_wake_at_ms` = when the run
next needs attention (queued: not-before time; running: lease expiry; waiting timer/retry: due time; waiting promise:
deadline or NULL; waiting lock, blocked and terminal: NULL).

| from | event | to | side effects |
|---|---|---|---|
| — | `enqueue` (no existing run matches `run_id` or `idempotency_key`) | queued | `next_wake_at = max(now, not_before)`; hint |
| — | `enqueue` (existing run matches `run_id` and/or key, same name+input digest, §8 identity rules) | (unchanged) | returns `Existing` |
| — | `enqueue` (existing match differs: other name, other input digest, or `run_id` and key name different runs) | — | `IdempotencyConflict` |
| queued / waiting(due) | `claim` (key registered, or cancel requested) | running | `epoch += 1`, lease set, `claim_count += 1`, wait fields cleared |
| running (lease expired) | `claim` | running | as above and `reclaim_count += 1` |
| running | `renew` (fenced) | running | lease and `next_wake_at` extended; returns cancel flag |
| running | `park_timer` not due | waiting/timer | lease cleared |
| running | `promise_await` pending | waiting/promise | lease cleared; `next_wake_at = deadline` |
| running | `lock_acquire` contended | waiting/lock | waiter row; lease cleared |
| running | `record_step_retry(park)` | waiting/retry | `next_wake_at = retry_at`; lease cleared |
| running with `cancel_requested_at_ms` set | `park_timer` not due / `promise_await` pending / `lock_acquire` contended / `record_step_retry(park)` / `record_step_started` | running | no park, no waiter row, lease kept; returns `Cancelled` |
| waiting/promise | promise settled (resolve, reject, sweep timeout) | queued | `next_wake_at = now`; hint |
| waiting/lock | lock handed to this run | queued | hint |
| running | `release_lease` (graceful shutdown) | queued | lease cleared, `next_wake_at = now` |
| running | `complete` | completed | output; finalize (below) |
| running | `fail` / reclaim limit / input decode / panic / Fatal | failed | failure; finalize |
| running | `finish_cancelled` | cancelled | finalize |
| queued / waiting / version_missing / nondeterministic | `cancel_run` | cancelled | finalize directly |
| running | `cancel_run` | running | `cancel_requested_at_ms` set; hint; a later park of this run returns `Cancelled` (§5.6) |
| queued / waiting / running(expired), due, no cancel requested, key served by no live worker | version sweep | version_missing | lease cleared |
| version_missing | worker with the key registered starts or reaches its heartbeat period / `requeue` | queued | |
| running | determinism violation (`block`) | nondeterministic | `block_detail` |
| running with `cancel_requested_at_ms` set | `block` | cancelled | finalize (cancellation fence, §5.6) |
| nondeterministic | operator `requeue` | queued | |
| terminal | `cancel_run` | (unchanged) | returns `AlreadyTerminal` |
| terminal, `finished_at < cutoff` | retention | (deleted) | cascade to steps, promises, waiters |

Finalize (in the terminal transaction): delete the waiter rows of the run and of every child finalized with it (below);
release held locks with hand-off; set pending promises `cancelled`; mark `started` at-most-once entries
`indeterminate`; settle the parent's `child:{name}` promise; request cancel of `running` `cancel_with_parent`
children and finalize the other non-terminal ones `cancelled` (recursively, `cancel_reason = 'parent_terminal'`);
`finished_at_ms = now`, `next_wake_at_ms = NULL`.

### 7.2 Promise

| from | event | to | notes |
|---|---|---|---|
| absent | `promise`/`await_promise` (run) | pending | `created_by_run = true` |
| absent | `resolve` / `reject` (run non-terminal) | resolved / rejected | `created_by_run = false` |
| absent | `resolve` / `reject` (run terminal or absent) | absent | `RunTerminal` / `RunNotFound` |
| pending | `resolve` / `reject` before deadline | resolved / rejected | wake run if parked on it |
| pending | deadline ≤ now at await, sweep or resolve | timed_out | resolver gets `Conflict{TimedOut}` |
| pending | run reaches terminal state | cancelled | |
| pending | `promise`/`await_promise` with earlier deadline | pending | `deadline = min(old, new)` |
| settled | identical settlement (same state + value digest) | (unchanged) | `Duplicate` |
| settled | different settlement | (unchanged) | `Conflict{existing}` |

### 7.3 Lock (per key)

| from | event | to |
|---|---|---|
| free | acquire by R | held(R) |
| held(H) | acquire by R ≠ H | held(H), waiters += R (FIFO) |
| held(H) | acquire by H (new seq) | error `LockReentry` (H's run fails) |
| held(H), waiters [] | release by H / H terminal | free |
| held(H), waiters [W, …] | release by H / H terminal | held(W), W requeued |
| held(H), waiters [.., W, ..] | W cancelled | W removed |
| any | release by non-holder | error `LockNotHeld` |

### 7.4 Journal entry

| kind | states |
|---|---|
| `step` | (absent) → `completed` \| `failed` \| `retry_wait`; `retry_wait` → `retry_wait` \| `completed` \| `failed` |
| `step_amo` | (absent) → `started` → `completed` \| `failed` \| `indeterminate` |
| `timer` | `waiting` → `fired` (or directly `fired`) |
| `promise_await`, `lock_acquire` | `waiting` → `completed` (settlement / grant recorded) |
| `now`, `random`, `new_id`, `promise_create`, `promise_peek`, `lock_release`, `child` | `completed` |

## 8. Store and wake traits

```rust
pub struct EnqueueRequest {
    pub workflow: WorkflowKey, pub input: serde_json::Value,
    pub run_id: Option<RunId>,                    // caller-chosen id; None = the store's injected IdGen picks one
    pub idempotency_key: Option<String>,          // ≤ 256 bytes; unique across the store; not "cron:…" (§12)
    pub priority: i16, pub not_before_ms: Option<i64>, pub labels: serde_json::Value,
    pub parent: Option<ParentLink>,               // set only by enqueue_child
    pub schedule: Option<ScheduledTick>,          // set only by cron materialization, refused from callers
}
pub struct ParentLink { pub parent_run_id: RunId, pub promise_name: String, pub cancel_with_parent: bool }
pub struct ScheduledTick { pub schedule_id: ScheduleId, pub tick_ms: i64 }
pub enum EnqueueOutcome { Created(RunId), Existing { run_id: RunId, status: RunStatus } }
pub struct ClaimedRun { pub lease: LeaseToken, pub workflow: WorkflowKey, pub input: serde_json::Value,
    pub unreadable: bool,                         // stored input or labels do not decode (§10.3)
    pub lease_expires_at_ms: i64, pub db_now_ms: i64, pub reclaim_count: u32, pub cancel_requested: bool,
    pub claim_count: u32, pub labels: serde_json::Value, pub schedule: Option<ScheduledTick> } // last three feed the §5 accessors
pub struct RenewOutcome { pub lease_expires_at_ms: i64, pub cancel_requested: bool }
pub struct NewEntry { pub seq: u32, pub kind: EntryKind, pub name: String, pub input_hash: [u8; 32],
    pub state: EntryState, pub output: Option<serde_json::Value>, pub attempt: u32 }
pub struct JournalEntry { /* NewEntry fields + failure, retry_at_ms, wake_at_ms, started_at_ms, recorded_at_ms, lease_epoch */ }
// `Cancelled`: the fence found `cancel_requested_at_ms` set; locals (and the entry, except for StartOutcome)
// were committed, the run was not parked and keeps its lease (§5.6 cancellation fence).
pub enum TimerOutcome { Elapsed, Parked, Cancelled }
pub enum AwaitOutcome { Settled(PromiseSettlement), Parked, Cancelled }
pub enum LockOutcome { Granted, Parked, Cancelled }
pub enum RetryOutcome { Recorded, Parked, Cancelled }   // park = false → always Recorded; park = true → Parked or Cancelled
pub enum StartOutcome { Started, AlreadyStarted, Cancelled }   // only Started permits the invocation
pub struct PromiseCreated { pub settlement: Option<PromiseSettlement>, pub deadline_at_ms: Option<i64> }
pub enum PromiseSettlement { Resolved(serde_json::Value), Rejected(Rejection), TimedOut, Cancelled }
pub enum ResolveOutcome { Settled, Duplicate, Conflict(PromiseSettlement) }
pub enum CancelOutcome { Finalized, Requested, AlreadyTerminal(RunStatus) }

#[async_trait::async_trait]
pub trait JournalStore: Send + Sync + 'static {
    // ---- external, unfenced ----
    async fn enqueue(&self, req: EnqueueRequest) -> Result<EnqueueOutcome, ZaaminError>;
    async fn get_run(&self, run_id: &RunId) -> Result<Option<RunRecord>, ZaaminError>;
    async fn list_runs(&self, filter: &RunFilter) -> Result<Vec<RunRecord>, ZaaminError>;
    async fn load_journal_unfenced(&self, run_id: &RunId) -> Result<Vec<JournalEntry>, ZaaminError>; // inspection
    async fn cancel_run(&self, run_id: &RunId, reason: &str) -> Result<CancelOutcome, ZaaminError>;
    async fn requeue_blocked(&self, run_id: &RunId) -> Result<(), ZaaminError>;
    async fn requeue_version_missing(&self, registered: &[WorkflowKey]) -> Result<u64, ZaaminError>;
    async fn resolve_promise(&self, run_id: &RunId, name: &str, value: serde_json::Value, by: &str)
        -> Result<ResolveOutcome, ZaaminError>;
    async fn reject_promise(&self, run_id: &RunId, name: &str, rejection: Rejection, by: &str)
        -> Result<ResolveOutcome, ZaaminError>;
    async fn get_promise(&self, run_id: &RunId, name: &str) -> Result<Option<PromiseRecord>, ZaaminError>;

    // ---- worker: claim and lease ----
    async fn claim(&self, worker: &WorkerId, registered: &[WorkflowKey], max: u32, lease_ms: u64)
        -> Result<Vec<ClaimedRun>, ZaaminError>;
    async fn renew(&self, lease: &LeaseToken, lease_ms: u64) -> Result<RenewOutcome, ZaaminError>;
    async fn load_journal(&self, lease: &LeaseToken) -> Result<Vec<JournalEntry>, ZaaminError>;
    async fn release_lease(&self, lease: &LeaseToken) -> Result<(), ZaaminError>;
    async fn expire_worker_leases(&self, workers: &[WorkerId]) -> Result<u64, ZaaminError>;

    // ---- worker: fenced journal writes; `locals` are buffered local entries flushed first ----
    async fn commit_entries(&self, lease: &LeaseToken, locals: &[NewEntry]) -> Result<(), ZaaminError>;
    async fn record_step_started(&self, lease: &LeaseToken, locals: &[NewEntry], entry: NewEntry)
        -> Result<StartOutcome, ZaaminError>;
    async fn record_step_result(&self, lease: &LeaseToken, locals: &[NewEntry], entry: NewEntry,
        failure: Option<StepFailure>) -> Result<(), ZaaminError>;
    async fn record_step_retry(&self, lease: &LeaseToken, locals: &[NewEntry], entry: NewEntry,
        last_error: StepFailure, retry_at_ms: i64, park: bool) -> Result<RetryOutcome, ZaaminError>;
    async fn mark_indeterminate(&self, lease: &LeaseToken, locals: &[NewEntry], seq: u32) -> Result<(), ZaaminError>;
    async fn park_timer(&self, lease: &LeaseToken, locals: &[NewEntry], entry: NewEntry, wake_at_ms: i64)
        -> Result<TimerOutcome, ZaaminError>;
    async fn promise_create(&self, lease: &LeaseToken, locals: &[NewEntry], entry: NewEntry,
        deadline_at_ms: Option<i64>) -> Result<PromiseCreated, ZaaminError>;
    async fn promise_await(&self, lease: &LeaseToken, locals: &[NewEntry], entry: NewEntry,
        deadline_at_ms: Option<i64>) -> Result<AwaitOutcome, ZaaminError>;
    async fn promise_peek(&self, lease: &LeaseToken, locals: &[NewEntry], entry: NewEntry)
        -> Result<Option<PromiseSettlement>, ZaaminError>;
    async fn lock_acquire(&self, lease: &LeaseToken, locals: &[NewEntry], entry: NewEntry, key: &str)
        -> Result<LockOutcome, ZaaminError>;
    async fn lock_release(&self, lease: &LeaseToken, locals: &[NewEntry], entry: NewEntry, key: &str)
        -> Result<(), ZaaminError>;
    async fn enqueue_child(&self, lease: &LeaseToken, locals: &[NewEntry], entry: NewEntry, req: EnqueueRequest)
        -> Result<RunId, ZaaminError>;
    async fn complete(&self, lease: &LeaseToken, locals: &[NewEntry], output: serde_json::Value)
        -> Result<(), ZaaminError>;
    async fn fail(&self, lease: &LeaseToken, locals: &[NewEntry], failure: RunFailure) -> Result<(), ZaaminError>;
    async fn finish_cancelled(&self, lease: &LeaseToken, locals: &[NewEntry]) -> Result<(), ZaaminError>;
    async fn block(&self, lease: &LeaseToken, reason: &BlockReason) -> Result<(), ZaaminError>;

    // ---- maintenance ----
    async fn sweep_expired_promises(&self, limit: u32) -> Result<u64, ZaaminError>;
    async fn mark_version_missing(&self, registered: &[WorkflowKey], worker_ttl_ms: u64, limit: u32)
        -> Result<u64, ZaaminError>;
    async fn next_due_at(&self, after_ms: Option<i64>) -> Result<Option<i64>, ZaaminError>;
    async fn store_now_ms(&self) -> Result<i64, ZaaminError>;
    async fn upsert_schedule(&self, spec: ScheduleSpec) -> Result<ScheduleId, ZaaminError>;
    async fn set_schedule_enabled(&self, id: &ScheduleId, enabled: bool) -> Result<(), ZaaminError>;
    async fn delete_schedule(&self, id: &ScheduleId) -> Result<(), ZaaminError>;
    async fn list_schedules(&self) -> Result<Vec<ScheduleRecord>, ZaaminError>;
    async fn materialize_due_ticks(&self, current: &[WorkflowKey], limit: u32)
        -> Result<Vec<TickReport>, ZaaminError>;
    async fn delete_terminal_before(&self, cutoff_ms: i64, limit: u32) -> Result<u64, ZaaminError>;
    async fn heartbeat_worker(&self, info: &WorkerInfo) -> Result<(), ZaaminError>;
    async fn stop_worker(&self, worker: &WorkerId) -> Result<(), ZaaminError>;
}
```

Rules for every implementation:
- Run identity at `enqueue` (and `enqueue_child`). `run_id` and `idempotency_key` are both optional and both
  unique across the store. Let `digest = canon::digest("run_input", workflow.name, input)` (stored as
  `input_digest`), `A` = the existing run with `run_id = req.run_id` (if given), `B` = the existing run with
  `idempotency_key = req.idempotency_key` (if given). Then, evaluated atomically with the insert:

  | existing rows | result |
  |---|---|
  | neither `A` nor `B` | insert with `req.run_id`, or a fresh id from the store's `IdGen`; `Created(id)` |
  | `A` and `B` are different runs | `IdempotencyConflict { existing: A.run_id }` |
  | only `B`, and `req.run_id` is given (the key already names another id) | `IdempotencyConflict { existing: B.run_id }` |
  | only `A`, `req.idempotency_key` given and `A.idempotency_key` differs (or is NULL) | `IdempotencyConflict { existing: A.run_id }` |
  | the one matching run `X` has another `workflow_name` or `input_digest` | `IdempotencyConflict { existing: X.run_id }` |
  | otherwise (`X` has the same name and input digest) | `Existing { run_id: X.run_id, status: X.status }` |

  The workflow version is not compared: a retry after `set_current` changed the current version still returns the
  first run. A nil UUID as `run_id` → `ZaaminError::InvalidRunId`. The dedupe window for both `run_id` and
  `idempotency_key` is the retention period (§10.7): after a terminal run is deleted, its id and key can be enqueued
  again as a new run, so callers must not re-start a run they know is terminal (daromadar's reconciler only starts
  runs whose `daromadar.runs` row is non-terminal and has no engine start recorded, spec 13 §10.2).
  `get_run` returning `None` means either "never enqueued" or "terminal and deleted after retention"; the engine
  cannot tell them apart, so a caller must decide from its own record of whether it already enqueued the run.
  daromadar repairs a run to `failed(engine_terminal)` for a missing zaamin row only when its `engine_started_at_ms`
  is set; a run with `engine_started_at_ms IS NULL` has no zaamin row by design and is only ever started (spec 12
  §10.3, spec 13 §10.4).
- Every method taking a `LeaseToken` verifies, inside its transaction and before any write, that the run row has
  `status = 'running'`, `lease_epoch = lease.epoch`, `incarnation = lease.incarnation`, `lease_worker_id =
  lease.worker_id` and `lease_expires_at_ms > store now`; otherwise it writes nothing and returns `LeaseLost{reason:
  EpochMismatch | Expired | NotRunning}` (another incarnation is `EpochMismatch`).
  The same check reads `cancel_requested_at_ms IS NOT NULL` under the run row lock; the parking methods and
  `record_step_started` apply the cancellation fence of §5.6 with it.
- Fence first. A `LeaseToken` method checks its other arguments only after the fence, so a stale lease is always
  `LeaseLost`, whatever the arguments, and no argument that the method refuses reaches a statement before the
  fence. With a valid lease a refused argument writes nothing, not even the locals, and every store returns the same
  error: an entry whose kind or state the method cannot write → `InvalidEntryTransition`; a local entry that is not
  a legal first write (§7.4) → `JournalConflict`; `lease_ms > i64::MAX` in `renew` (and in `claim`, which has no
  fence) → `InvalidConfig{field: "lease_ms"}`; names, keys and payloads → the errors of §3.
- JSON values are stored and returned in the stored form of §3; identity digests, settlement digests and the
  idempotent-retry comparison of entries use that form. The size, U+0000 and nesting limits of §3 hold at every
  boundary: `enqueue`, `enqueue_child`, `record_step_result`, `complete`, `resolve_promise`, `reject_promise`,
  `upsert_schedule`, and the outputs of local and `child` entries (`what: "entry_output"`; local and `child` outputs
  have no size limit, and the engine, not the store, applies the one of step outputs). Other entry outputs are not
  taken from the caller. The resolve methods and `PromiseResolver` check in one order: name, `by`, rejection code,
  stored value (`PromiseSettlement::validate`); the limit applies in stored form everywhere.
- Caller requests. `enqueue` and `enqueue_child` refuse an idempotency key that starts with `cron:` (`ReservedName`)
  and a `schedule` link (`InvalidSchedule { field: "schedule" }`): only cron materialization (§12) inserts tick runs.
  `enqueue` also refuses a `parent` link (`InvalidName { what: "parent" }`) and an idempotency key that starts with
  `child:` (`ReservedName`): only `enqueue_child` makes a child run, and only one of the leased run: a `parent` link to
  another run or to another promise than `child:{entry name}`, a `child:` key that is not this child's, and a `child:`
  key without a link are refused the same way, after the fence.
- `enqueue_child` writes the child's run id as the entry's output; an output given by the caller must name that run
  (else `JournalConflict`). A call that finds its entry recorded (same kind, name and input hash) is a retry: it
  flushes the locals and returns the recorded id without looking at the runs, also when the request has neither id
  nor key or retention deleted the child. A request id or output that names another run is `JournalConflict`.
- `next_due_at(after_ms)` is the smallest due time later than `after_ms` (`None`: of all) among the
  `next_wake_at_ms` of all runs and the `next_tick_ms` of enabled schedules.
- `record_step_started` answers `Started`, the permission to invoke the closure, only in the transaction that inserts
  the marker. An identical marker that is still `started` (same lease or after a reclaim) is left unchanged and
  answers `AlreadyStarted`; any other row is `JournalConflict`. A repeated `record_step_result` is an idempotent retry
  only if the failure is identical too. A repeated `promise_create` returns what its entry recorded.
- Lease length. The expiry is `store now + lease_ms`, saturating at `i64::MAX`, in every store.
- Run incarnation. Every inserted run row gets an incarnation from a store-wide counter that never repeats
  (`zaamin.run_incarnation` in PostgreSQL, a counter in `MemJournal`); `claim` copies it into the token. The epoch
  alone restarts at 1 for a run id that retention freed and `enqueue` reused (§10.7), so without it an old token
  `(run_id, worker, epoch)` could equal the new run's token.
- `locals` are inserted in the same transaction before the main write. A conflicting existing row at the same seq →
  `JournalConflict` unless byte-identical (idempotent retry after an ambiguous commit).
- `promise_await`, `park_timer`, `lock_acquire` on a run that holds locks (for promise/timer) → `LockHeldAcrossSuspend`.
  A contended `lock_acquire` on a run that holds other keys is not refused: it parks the run, which keeps the keys
  it holds; the context's ascending-order rule (§5.5) rules out cycles between such waiters.
- Transient backend errors are `ZaaminError::Store(StoreError{transient: true, ..})`. An error during COMMIT is
  ambiguous: the worker abandons the run in memory and lets lease expiry and replay establish the truth.

```rust
#[async_trait::async_trait]
pub trait WakeSignal: Send + Sync + 'static {
    /// Must not return until the subscription is active (LISTEN committed / SUBSCRIBE acknowledged).
    async fn subscribe(&self) -> Result<Box<dyn WakeSubscription>, ZaaminError>;
    /// Best-effort publish after a commit; used by out-of-band signals (Valkey). Errors are logged, never fatal.
    async fn publish(&self, hint: &WakeHint) -> Result<(), ZaaminError>;
}
#[async_trait::async_trait]
pub trait WakeSubscription: Send {
    async fn wait(&mut self, max_wait_ms: u64) -> WakeEvent;
}
pub enum WakeEvent { Hint(WakeHint), Timeout, Gap }   // Gap: reconnected, hints may be lost → caller rescans
pub struct WakeHint { pub run_id: Option<RunId> }      // diagnostic only; never trusted
```

External API wrappers in `zaamin-core`:

```rust
pub struct PromiseResolver { store: Arc<dyn JournalStore>, wake: Option<Arc<dyn WakeSignal>> }
impl PromiseResolver {
    pub async fn resolve<T: Serialize>(&self, run: &RunId, name: &str, value: &T, by: &str) -> Result<ResolveOutcome, ZaaminError>;
    pub async fn reject(&self, run: &RunId, name: &str, rejection: Rejection, by: &str) -> Result<ResolveOutcome, ZaaminError>;
    pub async fn get(&self, run: &RunId, name: &str) -> Result<Option<PromiseRecord>, ZaaminError>;
}
pub struct StartOptions {
    pub run_id: Option<RunId>,             // caller-chosen run id (daromadar: its RunId, spec 12 D-2); None = store IdGen
    pub idempotency_key: Option<String>,
    pub priority: i16,                     // default 0
    pub not_before_ms: Option<i64>,        // default None
    pub labels: serde_json::Value,         // default {} (an empty object, not null)
}
impl Default for StartOptions { /* None, None, 0, None, json!({}) */ }

pub struct RunAdmin { store: Arc<dyn JournalStore>, registry: Arc<Registry>, wake: Option<Arc<dyn WakeSignal>> }
impl RunAdmin {
    pub fn new(store: Arc<dyn JournalStore>, registry: Arc<Registry>, wake: Option<Arc<dyn WakeSignal>>) -> Self;
    pub async fn start<W: Workflow>(&self, input: &W::Input, opts: StartOptions) -> Result<EnqueueOutcome, ZaaminError>;
    pub async fn cancel(&self, run: &RunId, reason: &str) -> Result<CancelOutcome, ZaaminError>;
    pub async fn requeue(&self, run: &RunId) -> Result<(), ZaaminError>;
    pub async fn get(&self, run: &RunId) -> Result<Option<RunRecord>, ZaaminError>;
    pub async fn journal(&self, run: &RunId) -> Result<Vec<JournalEntry>, ZaaminError>;
    pub async fn count_runs_by_version(&self) -> Result<Vec<(WorkflowKey, RunStatus, u64)>, ZaaminError>;
    pub async fn schedule(&self, spec: ScheduleSpec) -> Result<ScheduleId, ZaaminError>;
}
```
`RunAdmin::start::<W>`: `version = registry.current_version(W::NAME)` (none → `ZaaminError::UnknownWorkflow`);
serialize `input` (size limit §3); build `EnqueueRequest { workflow: (W::NAME, version), input, run_id, idempotency_key,
priority, not_before_ms, labels, parent: None, schedule: None }` from `opts`; `store.enqueue`; on `Created`, publish a
wake hint if `wake` is set. `start` is idempotent under the identity rules above, so a caller that chose `run_id`
(daromadar: create its own row first, then start with `run_id = Some(RunId)`, spec 12 §3.3, spec 13 §10) can repeat
the call after a crash and gets `Existing` for the run it started before. Example:
`admin.start::<AgentRun>(&AgentRunInput { run_id }, StartOptions { run_id: Some(zaamin_core::RunId(run_id.0)),
..Default::default() })`.

`by` is a free-text resolver label (≤ 128 bytes, e.g. `console:actor:<uuid>`) stored as `settled_by` for audit. The
embedding application authenticates callers before invoking these; zaamin performs no authorization.

## 9. Worker

### 9.1 Configuration

```rust
pub struct WorkerConfig {
    pub worker_id: WorkerId,            // daemon builds "<host>-<pid>-<8 hex of a uuid>"
    pub host: String, pub pid: u32,     // for the workers table only
    pub max_concurrent_runs: u32,       // 8
    pub claim_batch: u32,               // 8
    pub lease_ms: u64,                  // 30_000
    pub renew_every_ms: u64,            // 10_000 (must be <= lease_ms / 2)
    pub poll_interval_ms: u64,          // 1_000 (brief §6.3)
    pub inline_backoff_max_ms: u64,     // 2_000
    pub max_reclaims: u32,              // 20
    pub sweep_batch: u32,               // 100
    pub retention_ms: Option<u64>,      // Some(30 days); None = keep forever
    pub retention_every_ms: u64,        // 3_600_000
    pub heartbeat_every_ms: u64,        // 10_000
    pub shutdown_grace_ms: u64,         // 10_000
    pub payload_max_bytes: u32,         // 1_048_576
}
```
`WorkerConfig` is a plain Rust struct; zaamin reads no files. `Worker::new` validates it and returns
`ZaaminError::InvalidConfig { field: &'static str }` (field name as in the struct) when `max_concurrent_runs`,
`claim_batch`, `lease_ms`, `renew_every_ms`, `poll_interval_ms`, `sweep_batch`, `retention_every_ms`,
`heartbeat_every_ms` or `payload_max_bytes` is 0, when `lease_ms > i64::MAX`, when `renew_every_ms > lease_ms / 2`,
or when `retention_ms == Some(0)`.

**daromadar configuration.** daromadar fills `WorkerConfig` from the `[zaamin]` table of `daromadar.toml`. Spec 10
§9.2 owns the file, its parser and its value rule (durations and sizes are unit strings parsed by
`daromadar_types::config`; key names carry no unit suffix); this spec owns the semantics and defaults of the keys
below, and spec 10 §9.2 lists them with these defaults. The daemon converts each unit string to the struct's unit
(durations to ms, sizes to bytes); a value that does not fit the field's integer type is a config error.

| `[zaamin]` key | `WorkerConfig` field | default | notes |
|---|---|---|---|
| — | `worker_id`, `host`, `pid` | built by the daemon | not configurable |
| `max_concurrent_runs` | `max_concurrent_runs` | `8` | runs executing at once in this worker; parked runs hold no slot |
| `claim_batch` | `claim_batch` | `8` | |
| `lease` | `lease_ms` | `"30s"` | |
| `renew_every` | `renew_every_ms` | `"10s"` | ≤ `lease` / 2 |
| `poll_interval` | `poll_interval_ms` | `"1s"` | brief §6.3; applies with either wake backend |
| `inline_backoff_max` | `inline_backoff_max_ms` | `"2s"` | `"0"` allowed (park every retry with a non-zero delay unless a lock is held, §5.1) |
| `max_reclaims` | `max_reclaims` | `20` | |
| `sweep_batch` | `sweep_batch` | `100` | |
| `retention` | `retention_ms` | `"30d"` | `"0"` = keep forever (`None`) |
| `retention_every` | `retention_every_ms` | `"1h"` | |
| `heartbeat_every` | `heartbeat_every_ms` | `"10s"` | |
| `shutdown_grace` | `shutdown_grace_ms` | `"10s"` | must be < spec 10's `[daemon] shutdown_grace` (the turn wait, which ends before the daemon fires the worker's shutdown signal, spec 09 §10) |
| `payload_max` | `payload_max_bytes` | `"1MiB"` | size string; the daemon passes the same value to the store, `RunAdmin` and `PromiseResolver` (`with_payload_max`) |

Any other key in `[zaamin]` is rejected (`deny_unknown_fields`, spec 10 §9.2). Config errors, including a violated
rule from the validation paragraph above, make the daemon exit 78 before it claims anything (spec 10). The wake
backend is chosen by spec 10's `[wake] backend = "pg" | "valkey"` (§10.8, §11); the poll interval is
`[zaamin] poll_interval` and is not repeated in `[wake]`. `[zaamin] max_concurrent_runs` is the only key that bounds
how many zaamin runs execute at once; `[daemon]` does not carry a second `max_concurrent_runs`. Concurrent agent
turns are bounded separately by `[daemon] max_concurrent_turns` (default 2; spec 12 §19 owns its semantics, spec 10
§9.2 lists it): a process-wide semaphore that spec 12's `turn:{n}` step closure takes, so a run waiting for a permit
stays `running` in zaamin and keeps renewing its lease. It is not a zaamin setting.

### 9.2 Loop

```rust
pub struct Worker { /* store, wake, registry, clock, ids, entropy, sleeper, config */ }
impl Worker {
    pub fn new(store: Arc<dyn JournalStore>, wake: Arc<dyn WakeSignal>, registry: Arc<Registry>,
               clock: Arc<dyn Clock>, ids: Arc<dyn IdGen>, entropy: Arc<dyn Entropy>,
               sleeper: Arc<dyn Sleeper>, config: WorkerConfig) -> Result<Self, ZaaminError>;
    pub async fn run(&self, shutdown: CancelSignal) -> Result<(), ZaaminError>;
    pub async fn run_once(&self) -> Result<PassReport, ZaaminError>;  // one claim+execute+sweep pass, no waiting
    pub async fn take_over_leases(&self, previous: &[WorkerId]) -> Result<u64, ZaaminError>;      // §9.5
}
```

`run`:
1. `heartbeat_worker`. From here to the end, beside everything else, two loops that nothing in the other steps can
   delay as long as the store answers them (with a used-up connection pool it does not): other workers park the runs of
   a worker whose heartbeat lapses (§9.4). Both are timed by the sleeper, not by the worker clock.
   - Heartbeat: every `heartbeat_every_ms`. One that has not answered after half a period gets another one beside it
     (at most four; then they are given up), one that fails is sent again after at most `min(heartbeat_every_ms / 2,
     poll_interval_ms)`. So a lost call, a slow store or a long poll interval does not cost the worker its liveness.
   - Requeue: `requeue_version_missing(registry.keys())` every `heartbeat_every_ms` (after a failure at most
     `poll_interval_ms`), so a run that another worker parked while this worker's heartbeat had lapsed resumes without
     a restart. One that requeued runs wakes the loop. It is not part of the heartbeat, because it can take long; like
     the loop's other store calls it has no time limit of its own.
2. `sub = wake.subscribe()` (**listen first**), then `requeue_version_missing(registry.keys())`; shutdown ends both.
3. Loop until shutdown:
   a. `run_once()` without its heartbeat: while free slots: `claim(.., min(free, claim_batch), lease_ms)`; spawn
      `execute(claimed)` per run. Then maintenance: `sweep_expired_promises`, `mark_version_missing(registry.keys(),
      3 × heartbeat_every_ms, sweep_batch)`, `materialize_due_ticks`; every `retention_every_ms`:
      `delete_terminal_before(store_now − retention_ms)`.
   b. If the claim returned a full batch or maintenance woke runs, loop immediately.
   c. Else `wait_ms = clamp(next_due_at(began) − store_now, 0, poll_interval_ms)`, where `began` is `store_now_ms()`
      read before the pass (nothing due later → `poll_interval_ms`); `sub.wait(wait_ms)`; on any event
      (`Hint`, `Timeout`, `Gap`) go to (a). `Gap` is logged at info level. Hints are never used to pick a run.
      Due times up to `began` were the pass's business: work it could not take (slots full, rows locked elsewhere, a
      schedule left due) neither makes the loop spin nor hides a later due time. A freed slot also ends the wait.
4. Shutdown: stop claiming; give in-flight runs `shutdown_grace_ms` to reach a park/finish point; then fire their
   `CancelSignal`s, drop them and `release_lease` each; `stop_worker`.

`run_once`, for tests and tools, is one pass that awaits the runs it claimed. At its end it heartbeats and requeues,
each if it is due and also when an earlier step failed (it returns the first failure), and once all that takes longer
than a heartbeat period it heartbeats beside it. Between passes, and before the end of its first one, it has no
heartbeat: other workers may park its due runs, and a later pass requeues them. With several workers, use `run`.

`execute(claimed)`:
1. If `cancel_requested` → `finish_cancelled` (the body is not replayed; see §5.6). It comes first: a cancel that was
   accepted ends the run `cancelled`, also over the reclaim limit.
2. If `reclaim_count > max_reclaims` → `fail(code "reclaim_limit")`. If `unreadable` → `fail(code "input_decode")`.
3. `entries = load_journal(lease)`; build `WorkflowContext` (replay cursor, local buffer, lock set from journal).
4. Spawn the renewal task: every `renew_every_ms`, `renew`; on `cancel_requested` set the context flag and fire
   `StepCtx::cancel`; on `LeaseLost` fire cancel and mark the context `LeaseLost`. The lease is presumed lost (fire
   cancel, mark `LeaseLost`, stop) at the renewal deadline `last_ok + lease_ms − renew_every_ms / 2` by the worker
   clock, where `last_ok` is the start of the last successful `renew` call (initially the time `execute` began):
   each `renew` call is raced against the deadline, so a call that never answers cannot keep the closure running
   past the lease without its cancel signal, and after a failed call the task stops at once when the next call would
   start at or after the deadline (with the defaults: two failed renewals, at 10 s and 20 s). Measuring from the
   start of the call is conservative (the store extended the lease at or after it); the margin of
   `renew_every_ms / 2` keeps `renew_every_ms = lease_ms / 2` usable.
5. `handler.run_json(ctx, input)` (body wrapped in `catch_unwind`).
6. Act on the context's recorded interrupt first, else on the return value:

| outcome | worker action |
|---|---|
| `Suspended(_)` | nothing (store already parked the run) |
| `Cancelled` | `finish_cancelled` |
| `LeaseLost`, `Store(_)` | drop; no writes |
| `Blocked(v)` | `block(v)` |
| `Fatal(e)` | `fail(code from e)` |
| `Ok(v)` | trailing-entry check (§5.8) → `complete(v)` or `block` |
| `Err(Failed(f))` | `fail(f)` |
| panic in body | `fail(code "panic")` |

### 9.3 Reclaims vs step retries

`steps.attempt` counts failed attempts of one step (policy-driven); `runs.reclaim_count` counts claims of a run whose
lease had expired (crash or stall). They are separate counters [consult: codex Part 1 specs/01]; a run that kills its
worker repeatedly fails with `reclaim_limit` instead of looping.

### 9.4 Deadline sweeping and version sweeping

- Promise deadlines: a parked run with a deadline has `next_wake_at_ms = deadline`, so it is claimed when due and its
  replayed `await_promise` settles `TimedOut` atomically. `sweep_expired_promises` additionally settles every pending
  promise with `deadline_at_ms <= now` (parked or not) so that observers see `timed_out` promptly and resolvers get a
  consistent answer. Resolvers also enforce the deadline themselves (§10.6). Correctness does not depend on the sweep
  running on time [consult: codex Q1].
- Version sweep: due runs (`next_wake_at_ms <= now`, status queued/waiting/running, `cancel_requested_at_ms IS
  NULL`) whose key no live worker serves → `version_missing` (§10.7). Version availability is a property of all
  workers sharing the store, not of the sweeping one: a key is served when it is in the sweeping worker's
  `registered` or in the `registered` list (written by `heartbeat_worker`) of a `zaamin.workers` row with
  `stopped_at_ms IS NULL` and `last_seen_at_ms > now − worker_ttl_ms`; the worker passes `worker_ttl_ms = 3 ×
  heartbeat_every_ms`. A worker whose heartbeat lapsed may still see its runs swept; it requeues them at its next
  heartbeat period (§9.2 step 3a). A cancel-requested run is left to `claim` (§5.6), so its locks are released.

### 9.5 Startup lease takeover

After the daemon holds both single-instance locks (spec 09 §10 `serve` steps 3 and 6: `<data>/daemon.lock` and the
PostgreSQL advisory lock), it may call `expire_worker_leases` (through `Worker::take_over_leases`, which skips the
worker's own id) for worker ids in
`zaamin.workers` with the same `host` and `stopped_at_ms IS NULL`, so that runs of the crashed previous process are
claimable immediately instead of after `lease_ms`. It sets `lease_expires_at_ms = next_wake_at_ms = now`, both from
one clock read (a later due time than the expiry would hide the run from a claim), does not change `lease_epoch` (the
next claim increments it) and emits a wake hint per run, like every write that makes a run claimable. `JournalStore` has no method that lists workers, so the daemon
reads those ids from `zaamin.workers` itself and passes them in.

## 10. zaamin-pg

### 10.1 Migrations and DDL

```rust
// zaamin-pg
pub struct PgJournal { /* pool, ids: Arc<dyn IdGen>, publisher: Option<Arc<dyn WakeSignal>> */ }
impl PgJournal {
    pub fn new(pool: sqlx::PgPool, ids: Arc<dyn IdGen>) -> Self;     // ids: run ids the caller did not choose
    pub fn with_publisher(self, publisher: Arc<dyn WakeSignal>) -> Self; // §11
}
pub const EXPECTED_VERSION: i32 = 1;                                    // highest embedded migration
pub async fn migrate(owner: &sqlx::PgPool) -> Result<MigrationReport, MigrateError>;
pub async fn check_schema(app: &sqlx::PgPool) -> Result<SchemaStatus, MigrateError>;
pub struct MigrationReport { pub applied: Vec<i32>, pub already: Vec<i32> }
pub struct SchemaStatus { pub db_version: i32, pub expected: i32 }
#[derive(Debug, thiserror::Error)]
pub enum MigrateError {                    // each variant carries an #[error("…")] message in the style of spec 13 §3.3
    ChecksumMismatch { version: i32 }, DatabaseAhead { db: i32, binary: i32 }, Gap { missing: i32 }, Sql { version: i32, sqlstate: String }, Unavailable,
}
```

`migrate` takes ONE connection from the owner pool and runs the whole pass on it (session advisory locks belong to a
connection). The connection is marked to close when it is dropped before the lock is requested and never returns to
the pool: a `migrate` future that is cancelled at any point ends its session, and the server releases the lock with
it.
1. `SELECT pg_advisory_lock(hashtextextended('zaamin._migrations', 0))`, the per-schema key convention of spec 13
   §3.4. When daromadar's orchestrator (spec 13 §3.4, invoked by spec 10 §5) calls `migrate`, it already holds spec
   10's outer `MIGRATE_LOCK_KEY` on its own connection; the keys differ, so the per-schema lock nests inside the outer
   one and cannot self-deadlock.
2. Bootstrap, outside the numbered files and in autocommit, both statements idempotent (on a fresh database the
   migration table must exist before step 3 can read it):
   ```sql
   CREATE SCHEMA IF NOT EXISTS zaamin;
   CREATE TABLE IF NOT EXISTS zaamin._migrations (
     version INTEGER PRIMARY KEY, name TEXT NOT NULL, checksum BYTEA NOT NULL, applied_at_ms BIGINT NOT NULL);
   ```
3. Read the applied rows. Applied version > `EXPECTED_VERSION` → `DatabaseAhead`; a recorded checksum (SHA-256) ≠
   the embedded file's → `ChecksumMismatch`; non-contiguous set → `Gap`. In all three cases nothing is applied.
4. For each embedded file `crates/zaamin-pg/migrations/NNNN_<name>.sql` not yet applied, in order: `BEGIN` →
   execute the file (`sqlx::raw_sql`; same **Probe** as spec 13 §3.3) → insert `(version, name, checksum,
   applied_at_ms = zaamin.now_ms())` → `COMMIT`. A failure rolls back that file and stops; earlier files stay.
5. `pg_advisory_unlock(...)`; return the report.

`check_schema` runs as the app role (it has `SELECT` on `_migrations`) and returns `db_version = max(version)` (0 if
the schema or table is absent); the daemon compares it with `EXPECTED_VERSION` exactly as for its own schema (spec 13
§3.4: ahead → exit 78; behind → exit 78 under spec 10's default `db.migrate_on_start = "check"`, or run the
orchestrator under the opt-in `"auto"`).

No sqlx compile-time macros; runtime `sqlx::query` with binds (brief §3).

Grants (resolution A14). zaamin-pg ships no grant routine: the migrations contain no `GRANT` or `REVOKE`, and zaamin
does not rely on `ALTER DEFAULT PRIVILEGES`. The host grants its DML role with spec 13 §4.3's generic engine rule,
which daromadar's orchestrator applies to schema `zaamin` as owner after every migration pass (spec 13 §3.4 step 6),
so objects created by later migrations receive their grants on the next pass:
```sql
GRANT USAGE ON SCHEMA zaamin TO <app>;
GRANT SELECT, INSERT, UPDATE, DELETE ON ALL TABLES IN SCHEMA zaamin TO <app>;
GRANT USAGE, SELECT ON ALL SEQUENCES IN SCHEMA zaamin TO <app>;
REVOKE INSERT, UPDATE, DELETE ON zaamin._migrations FROM <app>;
```
The DDL keeps that rule sufficient: every object the DML role uses is a table, the view `zaamin.timers` (a join, not
automatically updatable, so the DML grant on it has no effect), the sequences `zaamin.lock_waiter_order` and
`zaamin.run_incarnation` (`USAGE` lets the app role's inserts take the column default), or one of
the functions `zaamin.now_ms()` and `zaamin.key_hash(text)`, which keep PostgreSQL's default `EXECUTE` for `PUBLIC`
(no migration revokes it). The app role can read `zaamin._migrations` (for `check_schema`) and cannot write it. A
migration that needs any other privilege shape (a `SECURITY DEFINER` function, a revoked default, an append-only
table) requires a matching change to spec 13 §4.3 first.

```sql
-- 0001_init.sql (schema zaamin and zaamin._migrations already exist: migrate step 2)
CREATE FUNCTION zaamin.now_ms() RETURNS BIGINT LANGUAGE sql VOLATILE
  AS $$ SELECT (extract(epoch FROM clock_timestamp()) * 1000)::bigint $$;
CREATE FUNCTION zaamin.key_hash(k TEXT) RETURNS BIGINT LANGUAGE sql IMMUTABLE
  AS $$ SELECT ('x' || substr(md5('zaamin.lock:' || k), 1, 16))::bit(64)::bigint $$;

CREATE SEQUENCE zaamin.run_incarnation;   -- never repeats: lease tokens of deleted runs stay invalid (§8)
CREATE TABLE zaamin.runs (
  run_id                 UUID PRIMARY KEY,
  workflow_name          TEXT NOT NULL CHECK (length(workflow_name) BETWEEN 1 AND 128),
  workflow_version       INTEGER NOT NULL CHECK (workflow_version >= 1),
  status                 TEXT NOT NULL CHECK (status IN ('queued','running','waiting','version_missing',
                           'nondeterministic','completed','failed','cancelled')),
  wait_kind              TEXT CHECK (wait_kind IN ('timer','promise','lock','retry')),
  wait_ref               TEXT,
  priority               SMALLINT NOT NULL DEFAULT 0,
  idempotency_key        TEXT UNIQUE CHECK (length(idempotency_key) <= 256),
  input                  JSONB NOT NULL,
  input_digest           BYTEA NOT NULL CHECK (length(input_digest) = 32),
  output                 JSONB,
  failure                JSONB,            -- {"code","message"}
  block_detail           JSONB,
  labels                 JSONB NOT NULL DEFAULT '{}'::jsonb,
  parent_run_id          UUID REFERENCES zaamin.runs(run_id) ON DELETE SET NULL,
  parent_promise         TEXT,
  cancel_with_parent     BOOLEAN NOT NULL DEFAULT TRUE,
  schedule_id            UUID,             -- no FK: schedules may be deleted
  scheduled_for_ms       BIGINT,
  next_wake_at_ms        BIGINT,
  lease_epoch            BIGINT NOT NULL DEFAULT 0,
  incarnation            BIGINT NOT NULL DEFAULT nextval('zaamin.run_incarnation'),
  lease_worker_id        TEXT,
  lease_expires_at_ms    BIGINT,
  claim_count            INTEGER NOT NULL DEFAULT 0,
  reclaim_count          INTEGER NOT NULL DEFAULT 0,
  cancel_requested_at_ms BIGINT,
  cancel_reason          TEXT,
  created_at_ms          BIGINT NOT NULL,
  updated_at_ms          BIGINT NOT NULL,
  started_at_ms          BIGINT,
  finished_at_ms         BIGINT,
  CONSTRAINT runs_lease_ck CHECK ((status = 'running') =
      (lease_worker_id IS NOT NULL AND lease_expires_at_ms IS NOT NULL)),
  CONSTRAINT runs_wait_ck CHECK ((status = 'waiting') = (wait_kind IS NOT NULL)),
  CONSTRAINT runs_terminal_ck CHECK ((status IN ('completed','failed','cancelled')) =
      (finished_at_ms IS NOT NULL)),
  CONSTRAINT runs_idle_ck CHECK (status NOT IN ('completed','failed','cancelled','version_missing',
      'nondeterministic') OR next_wake_at_ms IS NULL)
);
CREATE INDEX runs_due_idx      ON zaamin.runs (priority DESC, next_wake_at_ms ASC, run_id)
                               WHERE next_wake_at_ms IS NOT NULL;
CREATE INDEX runs_status_idx   ON zaamin.runs (status, updated_at_ms);
CREATE INDEX runs_finished_idx ON zaamin.runs (finished_at_ms)
                               WHERE status IN ('completed','failed','cancelled');
CREATE INDEX runs_parent_idx   ON zaamin.runs (parent_run_id) WHERE parent_run_id IS NOT NULL;
CREATE INDEX runs_schedule_idx ON zaamin.runs (schedule_id, scheduled_for_ms) WHERE schedule_id IS NOT NULL;
CREATE INDEX runs_worker_idx   ON zaamin.runs (lease_worker_id) WHERE status = 'running';

CREATE TABLE zaamin.steps (
  run_id         UUID NOT NULL REFERENCES zaamin.runs(run_id) ON DELETE CASCADE,
  seq            INTEGER NOT NULL CHECK (seq >= 0),
  kind           TEXT NOT NULL CHECK (kind IN ('step','step_amo','now','random','new_id','timer',
                   'promise_create','promise_await','promise_peek','lock_acquire','lock_release','child')),
  name           TEXT NOT NULL CHECK (length(name) <= 256),
  input_hash     BYTEA NOT NULL CHECK (length(input_hash) = 32),
  state          TEXT NOT NULL CHECK (state IN ('completed','failed','retry_wait','started','indeterminate',
                   'waiting','fired')),
  attempt        INTEGER NOT NULL DEFAULT 0,
  output         JSONB,
  failure        JSONB,
  retry_at_ms    BIGINT,
  wake_at_ms     BIGINT,
  started_at_ms  BIGINT,
  recorded_at_ms BIGINT NOT NULL,
  lease_epoch    BIGINT NOT NULL,          -- epoch of the last writer (forensics)
  PRIMARY KEY (run_id, seq)
);
CREATE INDEX steps_amo_open_idx ON zaamin.steps (run_id) WHERE kind = 'step_amo' AND state = 'started';

CREATE TABLE zaamin.promises (
  run_id         UUID NOT NULL REFERENCES zaamin.runs(run_id) ON DELETE CASCADE,
  name           TEXT NOT NULL CHECK (length(name) BETWEEN 1 AND 256),
  state          TEXT NOT NULL CHECK (state IN ('pending','resolved','rejected','timed_out','cancelled')),
  value          JSONB,                    -- resolved value, or {"code","message"} for rejected
  value_digest   BYTEA,                    -- canon digest of (state, value) for duplicate detection
  deadline_at_ms BIGINT,
  created_by_run BOOLEAN NOT NULL DEFAULT FALSE,
  created_at_ms  BIGINT NOT NULL,
  settled_at_ms  BIGINT,
  settled_by     TEXT CHECK (length(settled_by) <= 128),
  PRIMARY KEY (run_id, name),
  CONSTRAINT promises_settled_ck CHECK ((state = 'pending') = (settled_at_ms IS NULL))
);
CREATE INDEX promises_deadline_idx ON zaamin.promises (deadline_at_ms)
  WHERE state = 'pending' AND deadline_at_ms IS NOT NULL;

CREATE TABLE zaamin.locks (
  lock_key       TEXT PRIMARY KEY CHECK (length(lock_key) BETWEEN 1 AND 256),
  holder_run_id  UUID NOT NULL REFERENCES zaamin.runs(run_id) ON DELETE CASCADE,
  acquire_seq    INTEGER NOT NULL,
  acquired_at_ms BIGINT NOT NULL
);
CREATE INDEX locks_holder_idx ON zaamin.locks (holder_run_id);

CREATE SEQUENCE zaamin.lock_waiter_order;
CREATE TABLE zaamin.lock_waiters (
  lock_key       TEXT NOT NULL,
  waiter_run_id  UUID NOT NULL REFERENCES zaamin.runs(run_id) ON DELETE CASCADE,
  waiter_order   BIGINT NOT NULL,
  acquire_seq    INTEGER NOT NULL,
  enqueued_at_ms BIGINT NOT NULL,
  PRIMARY KEY (lock_key, waiter_run_id)
);
CREATE INDEX lock_waiters_fifo_idx ON zaamin.lock_waiters (lock_key, waiter_order);
CREATE INDEX lock_waiters_run_idx  ON zaamin.lock_waiters (waiter_run_id);

CREATE TABLE zaamin.schedules (
  schedule_id      UUID PRIMARY KEY,
  name             TEXT NOT NULL UNIQUE CHECK (length(name) BETWEEN 1 AND 256),
  cron_expr        TEXT NOT NULL,
  time_zone        TEXT NOT NULL,          -- IANA name, e.g. 'Europe/Berlin', 'UTC'
  workflow_name    TEXT NOT NULL,
  workflow_version INTEGER,                -- NULL = current version at tick time
  input            JSONB NOT NULL,
  priority         SMALLINT NOT NULL DEFAULT 0,
  misfire_policy   TEXT NOT NULL CHECK (misfire_policy IN ('skip','run_once','run_all')),
  misfire_grace_ms BIGINT NOT NULL CHECK (misfire_grace_ms >= 0),
  max_catchup      INTEGER NOT NULL CHECK (max_catchup BETWEEN 1 AND 10000),
  enabled          BOOLEAN NOT NULL DEFAULT TRUE,
  next_tick_ms     BIGINT,                 -- NULL when the expression has no future tick
  last_tick_ms     BIGINT,
  skipped_ticks    BIGINT NOT NULL DEFAULT 0,
  labels           JSONB NOT NULL DEFAULT '{}'::jsonb,
  created_at_ms    BIGINT NOT NULL,
  updated_at_ms    BIGINT NOT NULL
);
CREATE INDEX schedules_due_idx ON zaamin.schedules (next_tick_ms) WHERE enabled AND next_tick_ms IS NOT NULL;

CREATE TABLE zaamin.workers (
  worker_id       TEXT PRIMARY KEY,
  host            TEXT NOT NULL,
  pid             INTEGER NOT NULL,
  registered      JSONB NOT NULL,          -- [{"name":…,"version":…}]
  started_at_ms   BIGINT NOT NULL,
  last_seen_at_ms BIGINT NOT NULL,
  stopped_at_ms   BIGINT
);

-- Timers are journal entries + runs.next_wake_at_ms; this view keeps the canonical name zaamin.timers (brief §4b).
CREATE VIEW zaamin.timers AS
  SELECT s.run_id, s.seq, s.name, s.wake_at_ms, s.state, r.status AS run_status
  FROM zaamin.steps s JOIN zaamin.runs r USING (run_id) WHERE s.kind = 'timer';
```

### 10.2 Transactions, lock order, retries

- Isolation `READ COMMITTED`, stated explicitly: every journal transaction starts with `BEGIN ISOLATION LEVEL READ
  COMMITTED`, whatever the server, database, role or session default is. Each statement after a row lock sees rows
  committed before the lock was granted.
- The store clock is read after the run row lock, in a later statement, whenever it is compared with a lease expiry
  (fence, `renew`) or a deadline. PostgreSQL evaluates a statement's expressions before it waits for a row lock and
  does not evaluate them again when the holder releases the row unchanged, so a clock read in the locking statement
  can be older than the wait. `claim` and the version sweep use `SKIP LOCKED` and never wait.
- Canonical lock order inside one transaction: (1) `pg_advisory_xact_lock(zaamin.key_hash(key))` for every lock key
  involved, in ascending hash order; (2) `zaamin.runs` rows `FOR UPDATE` in ascending `run_id` order; (3) promise rows;
  (4) step rows. Lock keys and waiter run ids needed for (1)/(2) are read without locks first and re-verified after
  locking; a mismatch restarts the transaction. A terminal transition reads the waiters of its held keys again once
  it holds the keys' advisory locks, before it locks run rows, so that waiters which come and go meanwhile do not
  restart it; only a changed set of keys, or a change after (2), does.
- SQLSTATE `40P01` (deadlock) and `40001` (serialization) are retried up to 5 times with 10/20/40/80/160 ms backoff;
  other errors map to `StoreError`.
- Writes that make a run claimable call `pg_notify('zaamin_wake', run_id::text)` inside the same transaction.

### 10.3 Claim

```sql
WITH now AS (SELECT n.ms, LEAST(n.ms::numeric + $5, 9223372036854775807)::bigint AS lease_until
             FROM (SELECT zaamin.now_ms() AS ms) n),
due AS (
  SELECT r.run_id
  FROM zaamin.runs r, now
  WHERE r.next_wake_at_ms IS NOT NULL
    AND r.next_wake_at_ms <= now.ms
    AND r.status IN ('queued','waiting','running')
    AND ((r.workflow_name, r.workflow_version) IN (SELECT * FROM unnest($1::text[], $2::int[]))
         OR r.cancel_requested_at_ms IS NOT NULL)
  ORDER BY r.priority DESC, r.next_wake_at_ms ASC, r.run_id ASC
  LIMIT $3
  FOR UPDATE OF r SKIP LOCKED
)
UPDATE zaamin.runs r
SET status              = 'running',
    reclaim_count       = r.reclaim_count + CASE WHEN r.status = 'running' THEN 1 ELSE 0 END,
    claim_count         = r.claim_count + 1,
    lease_epoch         = r.lease_epoch + 1,
    lease_worker_id     = $4,
    lease_expires_at_ms = now.lease_until,
    next_wake_at_ms     = now.lease_until,
    wait_kind           = NULL,
    wait_ref            = NULL,
    started_at_ms       = COALESCE(r.started_at_ms, now.ms),
    updated_at_ms       = now.ms
FROM due, now
WHERE r.run_id = due.run_id
RETURNING r.run_id, r.workflow_name, r.workflow_version, r.input::text, r.labels::text, r.lease_epoch, r.incarnation,
          r.lease_expires_at_ms, r.reclaim_count, (r.cancel_requested_at_ms IS NOT NULL) AS cancel_requested,
          now.ms AS db_now_ms;
```
`$1/$2` are the registered keys, `$3` the batch size, `$4` worker id, `$5` lease ms. A cancel-requested run is
claimed whatever its key (an empty key list still claims it): `execute` step 2 finalizes it without a handler, so a
cancellation never waits for a worker of the run's version (§5.6). `SET` expressions see the old
row, so `reclaim_count` counts only claims of expired `running` rows. The statement is one short transaction; the
`SKIP LOCKED` row locks are held only for it [consult: codex Part 1 specs/01]. Expired running rows are found through
the same `next_wake_at_ms` column because claim and renew set it to the lease expiry. Input and labels are read as
text and parsed per row: a row that does not parse (only possible if it was not written through the store, §3 limits)
is returned with `unreadable = true`, so it neither rolls back the batch nor holds up its siblings, and the worker
fails it (§9.2).

Renew runs the fence of §10.4 (row lock, then the clock as `$now`), then, with `$until = $now + lease_ms` saturating
at `i64::MAX`:
```sql
UPDATE zaamin.runs SET lease_expires_at_ms = $until, next_wake_at_ms = $until, updated_at_ms = $now
WHERE run_id = $run;
```

### 10.4 Fenced write template

Every `LeaseToken` method runs:
```sql
BEGIN ISOLATION LEVEL READ COMMITTED;
-- (advisory locks first, if the operation involves lock keys and the key is valid)
SELECT status, lease_epoch, incarnation, lease_worker_id, lease_expires_at_ms,
       (cancel_requested_at_ms IS NOT NULL) AS cancel_requested FROM zaamin.runs
 WHERE run_id = $run FOR UPDATE;                 -- FOR SHARE for load_journal
SELECT zaamin.now_ms();                          -- $now: a later statement, after the row lock was granted (§10.2)
-- fence, in the adapter: status = 'running', epoch, incarnation and worker equal to the token's and
-- lease_expires_at_ms > $now; otherwise ROLLBACK, LeaseLost.
-- Then the method's argument checks (§8): a refusal → ROLLBACK, that error.
INSERT INTO zaamin.steps (run_id, seq, kind, name, input_hash, state, attempt, output, recorded_at_ms, lease_epoch)
  SELECT * FROM unnest($locals…)                 -- buffered local entries
  ON CONFLICT (run_id, seq) DO NOTHING;          -- conflicts are compared row by row afterwards
-- operation-specific statements, e.g. record_step_result for step_amo:
UPDATE zaamin.steps SET state = $state, output = $output, failure = $failure,
       recorded_at_ms = $now, lease_epoch = $epoch
 WHERE run_id = $run AND seq = $seq AND kind = 'step_amo' AND state = 'started';   -- 0 rows → JournalConflict
COMMIT;
```
Parking statements (timer, promise, lock, retry) end with:
```sql
UPDATE zaamin.runs SET status = 'waiting', wait_kind = $kind, wait_ref = $ref, next_wake_at_ms = $due,
       lease_worker_id = NULL, lease_expires_at_ms = NULL, updated_at_ms = $now
 WHERE run_id = $run AND lease_epoch = $epoch;
```
Parking statements run only when `cancel_requested` is false. Otherwise the operation commits its locals and entry,
skips the parking UPDATE and returns `Cancelled` (§5.6 cancellation fence); `lock_acquire` also skips the
`lock_waiters` insert. `record_step_started` with `cancel_requested` true commits only the locals (no `started` row)
and returns `StartOutcome::Cancelled`. `cancel_run` locks the same run row (§10.7), so a cancel and a park of one run
serialize: whichever commits second sees the first.

### 10.5 Promise await (fenced)

```sql
-- after the fence and locals:
INSERT INTO zaamin.steps (run_id, seq, kind, name, input_hash, state, recorded_at_ms, lease_epoch)
VALUES ($run, $seq, 'promise_await', $name, $hash, 'waiting', zaamin.now_ms(), $epoch)
ON CONFLICT (run_id, seq) DO NOTHING;
INSERT INTO zaamin.promises (run_id, name, state, deadline_at_ms, created_by_run, created_at_ms)
VALUES ($run, $name, 'pending', $deadline, TRUE, zaamin.now_ms())
ON CONFLICT (run_id, name) DO UPDATE
  SET deadline_at_ms = CASE
        WHEN zaamin.promises.state <> 'pending' THEN zaamin.promises.deadline_at_ms
        WHEN zaamin.promises.deadline_at_ms IS NULL THEN EXCLUDED.deadline_at_ms
        WHEN EXCLUDED.deadline_at_ms IS NULL THEN zaamin.promises.deadline_at_ms
        ELSE LEAST(zaamin.promises.deadline_at_ms, EXCLUDED.deadline_at_ms) END,
      created_by_run = TRUE
RETURNING state, value, deadline_at_ms;
-- if pending and deadline_at_ms <= zaamin.now_ms():
UPDATE zaamin.promises SET state = 'timed_out', settled_at_ms = zaamin.now_ms(), settled_by = 'zaamin:deadline',
       value_digest = $timed_out_digest
 WHERE run_id = $run AND name = $name AND state = 'pending';
-- settled → UPDATE steps SET state='completed', output=<settlement json> …; COMMIT; return Settled
-- pending and cancel_requested → COMMIT (entry `waiting`, no park); return Cancelled.
-- pending otherwise → park (wait_kind 'promise', wait_ref $name, next_wake_at_ms = deadline_at_ms); COMMIT; return Parked
```

### 10.6 Promise resolve / reject (unfenced)

```sql
BEGIN;
SELECT status, wait_kind, wait_ref FROM zaamin.runs WHERE run_id = $1 FOR UPDATE;   -- none → RunNotFound
-- run lock held: the await transaction for this run cannot interleave (G5)
INSERT INTO zaamin.promises AS p (run_id, name, state, value, value_digest, created_by_run, created_at_ms,
                                  settled_at_ms, settled_by)
SELECT $1, $2, $3, $4, $5, FALSE, zaamin.now_ms(), zaamin.now_ms(), $6
WHERE $run_status NOT IN ('completed','failed','cancelled')       -- bound from the SELECT above
ON CONFLICT (run_id, name) DO UPDATE
  SET state = EXCLUDED.state, value = EXCLUDED.value, value_digest = EXCLUDED.value_digest,
      settled_at_ms = EXCLUDED.settled_at_ms, settled_by = EXCLUDED.settled_by
  WHERE p.state = 'pending' AND (p.deadline_at_ms IS NULL OR p.deadline_at_ms > zaamin.now_ms())
RETURNING p.state;
-- 1 row → Settled. 0 rows → read the row:
--   pending with deadline passed → UPDATE … SET state='timed_out' (as in 10.5) → Conflict(TimedOut)
--   settled, same state and value_digest → Duplicate; settled, different → Conflict(existing)
--   no row (run terminal) → RunTerminal
-- if this call (or the timeout above) settled the promise:
UPDATE zaamin.runs SET status = 'queued', wait_kind = NULL, wait_ref = NULL, next_wake_at_ms = zaamin.now_ms(),
       updated_at_ms = zaamin.now_ms()
 WHERE run_id = $1 AND status = 'waiting' AND wait_kind = 'promise' AND wait_ref = $2;
SELECT pg_notify('zaamin_wake', $1::text);   -- only if the UPDATE touched a row
COMMIT;
```
`$3` is `resolved` or `rejected`; `$5 = canon::digest("settlement", state, value)`.

Deadline sweep: in batches of `sweep_batch`, `SELECT run_id, name FROM zaamin.promises WHERE state = 'pending' AND
deadline_at_ms <= zaamin.now_ms() ORDER BY deadline_at_ms LIMIT $n` and, per row, the resolve transaction above with
settlement `timed_out` and `settled_by = 'zaamin:deadline'`.

### 10.7 Locks, cancel, finalize, version sweep

- `lock_acquire`: advisory lock on key → fence → `SELECT holder_run_id, acquire_seq FROM zaamin.locks WHERE lock_key
  = $k`. None → `INSERT INTO zaamin.locks` + entry `completed` → Granted. Holder = self with `acquire_seq = seq` →
  (hand-off already happened) entry `completed` → Granted. Holder = self otherwise → `LockReentry`. Other holder and
  `cancel_requested` → entry `waiting`, no `lock_waiters` insert, no park → Cancelled. Other holder otherwise →
  `INSERT INTO zaamin.lock_waiters (…, waiter_order = nextval('zaamin.lock_waiter_order'), …) ON CONFLICT DO
  NOTHING`, entry `waiting`, park (`wait_kind 'lock'`, `next_wake_at_ms NULL`) → Parked. `nextval` is called while
  the key's advisory lock is held until commit, so waiter order per key follows commit order (the out-of-order
  sequence commit problem of [research: priorart B3c] cannot reorder waiters of one key).
- Release / hand-off (holder H, key k): advisory lock(k) → read first waiter W (`ORDER BY waiter_order LIMIT 1`) →
  lock run rows {H, W} by `run_id` → fence H → `DELETE FROM zaamin.locks WHERE lock_key = k AND holder_run_id = H`
  → if W: `INSERT INTO zaamin.locks (k, W, W.acquire_seq, now)`, `DELETE` W's waiter row, requeue W (`WHERE status =
  'waiting' AND wait_kind = 'lock' AND wait_ref = k`), `pg_notify`.
- `cancel_run(R)`: read R's held keys and waited keys → advisory locks → read the waiters of the held keys (§10.2) →
  lock R (+ waiters to hand off to, by run_id) → if status `running`: set `cancel_requested_at_ms`, `cancel_reason`, notify → `Requested` (a later fenced
  park of R sees the flag at its fence and does not park, §10.4); if terminal →
  `AlreadyTerminal`; else finalize as `cancelled` → `Finalized`.
- Finalize (complete/fail/finish_cancelled/cancel): within the same transaction, the §7.1 finalize list, including
  hand-off of every held key, `UPDATE zaamin.promises SET state = 'cancelled', settled_at_ms = now, settled_by =
  'zaamin:terminal' WHERE run_id = R AND state = 'pending'`, `UPDATE zaamin.steps SET state = 'indeterminate' WHERE
  run_id = R AND kind = 'step_amo' AND state = 'started'`, the parent promise upsert of §10.6 (parent row locked in
  run_id order with R), and for children `WHERE parent_run_id = R AND cancel_with_parent AND status NOT IN
  ('completed','failed','cancelled')`: `running` children get `cancel_requested_at_ms` and observe it at renewal or
  at their next parking transition or `record_step_started` (§5.6 cancellation fence); every other such child
  (`queued`, `waiting`, `version_missing`, `nondeterministic`) is finalized as cancelled in the same transaction,
  with `cancel_reason = 'parent_terminal'`, and so are its own non-running `cancel_with_parent` children. The plan
  read before locking includes those children: their held and waited keys get advisory locks, their rows are
  locked in `run_id` order, and the waiter rows of every run the transaction finalizes are deleted before any key
  is released, so a hand-off never picks a waiter that the same transaction cancels (a child requeued with its
  waiter row would be handed a key out of FIFO order and could hold it forever).
- `block` (fenced): the finalize plan of R is read and its locks taken as for `finish_cancelled`, then the fence; with
  `cancel_requested` the plan is re-verified and R is finalized `cancelled` (§5.6), otherwise `status =
  'nondeterministic'`, `block_detail = $reason`, wait and lease fields cleared, `next_wake_at_ms = NULL` (locks
  kept).
- `mark_version_missing` (`$3` = `worker_ttl_ms`, `$4` = limit):
  ```sql
  WITH n AS (SELECT zaamin.now_ms() AS ms),
  served AS (
    SELECT k.name, k.version FROM unnest($1::text[], $2::int[]) AS k(name, version)
    UNION
    SELECT e->>'name', (e->>'version')::int FROM zaamin.workers w, n, jsonb_array_elements(w.registered) AS e
    WHERE w.stopped_at_ms IS NULL AND w.last_seen_at_ms::numeric > n.ms::numeric - $3::numeric)
  UPDATE zaamin.runs SET status = 'version_missing', next_wake_at_ms = NULL, wait_kind = NULL, wait_ref = NULL,
         lease_worker_id = NULL, lease_expires_at_ms = NULL,
         block_detail = jsonb_build_object('reason','version_missing'), updated_at_ms = n.ms
  FROM n
  WHERE run_id IN (SELECT r.run_id FROM zaamin.runs r, n
                   WHERE r.next_wake_at_ms <= n.ms AND r.status IN ('queued','waiting','running')
                     AND r.cancel_requested_at_ms IS NULL
                     AND NOT EXISTS (SELECT 1 FROM served s
                                     WHERE s.name = r.workflow_name AND s.version = r.workflow_version)
                   ORDER BY r.next_wake_at_ms LIMIT $4 FOR UPDATE OF r SKIP LOCKED);
  ```
  (`numeric` keeps a huge TTL from overflowing `BIGINT`.)
  A version-missing run that was `waiting` loses its wait fields; replay after requeue re-derives the wait.
- `requeue_version_missing`: `UPDATE … SET status = 'queued', next_wake_at_ms = zaamin.now_ms(), block_detail = NULL
  WHERE status = 'version_missing' AND (workflow_name, workflow_version) IN (unnest …)`.
- Retention: `DELETE FROM zaamin.runs WHERE run_id IN (SELECT run_id FROM zaamin.runs WHERE status IN
  ('completed','failed','cancelled') AND finished_at_ms < $1 ORDER BY finished_at_ms LIMIT $2)`; steps, promises,
  waiters cascade; children keep running with `parent_run_id = NULL`. Idempotency keys of deleted runs can be reused,
  so the dedupe window of `enqueue` equals the retention period.

### 10.8 NOTIFY channel and listener

- Channel `zaamin_wake`; payload = the run id text (36 bytes) or empty. Payloads are diagnostic only: a receiver runs
  a claim pass and never trusts or parses the payload for correctness. NOTIFY is delivered only after commit, only
  between transactions, identical payloads in one transaction are collapsed, payloads must be shorter than 8000
  bytes, and a full queue makes NOTIFY fail at commit [research: clickstack Q6c]. Sessions that were not listening
  at commit time never see the notification.
- `PgWakeSignal::subscribe` opens a **dedicated connection outside the pool**, executes `LISTEN zaamin_wake`
  (autocommit) and returns only after it succeeded [research: clickstack Q6c]. Startup order is fixed: listen →
  scan (claim until empty, sweeps) → drain hints → loop [consult: codex Q3]. On reconnect: re-`LISTEN`, return
  `WakeEvent::Gap`, and the worker rescans.
- Implementation uses `sqlx::postgres::PgListener`. **Probe:** in sqlx 0.9, confirm the API names (`connect`,
  `listen`, `recv`, `try_recv`) and that `try_recv` reports a lost connection distinctly (e.g. `Ok(None)`) so the
  adapter can emit `Gap`; if not, the adapter reconnects itself and always emits `Gap` after reconnecting.
- `PgWakeSignal::publish` is a no-op (the store notifies inside its transactions).
- A long-running transaction in the listening session blocks queue cleanup [research: clickstack Q6c]; the
  listener connection executes nothing but `LISTEN`.

### 10.9 Enqueue (unfenced)

`$id` = `req.run_id`, or a fresh id from `PgJournal`'s `IdGen`; `$digest = canon::digest("run_input", name, input)`
computed in Rust from the in-memory value (§3).
```sql
BEGIN;
INSERT INTO zaamin.runs (run_id, workflow_name, workflow_version, status, priority, idempotency_key, input,
                         input_digest, labels, parent_run_id, parent_promise, cancel_with_parent, schedule_id,
                         scheduled_for_ms, next_wake_at_ms, created_at_ms, updated_at_ms)
VALUES ($id, $name, $version, 'queued', $priority, $key, $input, $digest, $labels, $parent, $parent_promise,
        $cancel_with_parent, $schedule_id, $tick_ms, GREATEST(zaamin.now_ms(), COALESCE($not_before, 0)),
        zaamin.now_ms(), zaamin.now_ms())
ON CONFLICT DO NOTHING          -- no target: covers both the run_id primary key and the idempotency_key unique index
RETURNING run_id;
-- 1 row  → pg_notify('zaamin_wake', $id::text); COMMIT; Created($id)
-- 0 rows → SELECT run_id, workflow_name, input_digest, idempotency_key, status FROM zaamin.runs
--          WHERE run_id = $id OR idempotency_key = $key;      -- at most 2 rows
--          apply the §8 identity table → Existing / IdempotencyConflict; COMMIT (no writes)
```
`ON CONFLICT DO NOTHING` waits for a concurrent uncommitted insert of the same id or key and then skips, and the
following `SELECT` (a new statement under `READ COMMITTED`) sees the committed row, so two concurrent starts with the
same caller-chosen id produce one row, one `Created` and one `Existing`. **Probe:** this PostgreSQL behaviour is
confirmed by the integration-tier run of the contract case `enqueue_caller_run_id_concurrent_one_row`. If the
`SELECT` finds no row that decides the identity (the conflicting run was deleted by retention in between, or a
generated id collided), the transaction restarts under the retry rule of §10.2; a generated id is drawn anew in
each attempt (`enqueue`, `enqueue_child`, cron ticks; `upsert_schedule` does the same with its schedule id, and
never overwrites a schedule of another name).
When `$id` was generated, the identity table is applied with `req.run_id = None` (only the key is compared).
`enqueue_child` runs the same statements inside its fenced transaction (§10.4) with `req.run_id` = the journaled
child id, after it found no recorded entry at its position (§8), and then inserts the entry with the child's id as
output.

## 11. zaamin-valkey

`ValkeyWakeSignal { client, channel: String /* default "zaamin:wake" */ }`:
- `subscribe`: dedicated pub/sub connection, `SUBSCRIBE <channel>`, returns after the subscription is acknowledged;
  on reconnect re-subscribes and yields `WakeEvent::Gap`.
- `publish`: `PUBLISH <channel> <run_id or "">`; errors logged and returned, never fatal to the caller.
- Composition: `PgJournal::with_publisher(Arc<dyn WakeSignal>)` makes the store call `publish` after every commit
  that made a run claimable; the worker subscribes to Valkey instead of PostgreSQL. The poll interval still runs, and
  PostgreSQL remains authoritative. Nothing in zaamin requires Valkey (brief §1). Valkey is BSD-3-Clause
  [research: clickstack Q6a]; the `redis` crate is BSD-3-Clause [research: deps Q2-fred-license].
- TLS is not used (loopback only).
- **Probe:** the `redis` crate's async pub/sub entry points and the feature name for tokio support in the version
  resolved at scaffold; reconnect detection on the pub/sub stream.

## 12. Cron schedules

```rust
pub enum MisfirePolicy { Skip, RunOnce, RunAll }
pub struct ScheduleSpec { pub name: String, pub cron_expr: String, pub time_zone: String,
    pub workflow_name: String, pub workflow_version: Option<u32>, pub input: serde_json::Value, pub priority: i16,
    pub misfire_policy: MisfirePolicy /* RunOnce */, pub misfire_grace_ms: u64 /* 60_000 */,
    pub max_catchup: u32 /* 100 */, pub enabled: bool, pub labels: serde_json::Value }
pub struct CronExpr { /* croner::Cron + jiff::tz::TimeZone */ }
impl CronExpr {
    pub fn parse(expr: &str, time_zone: &str) -> Result<Self, ZaaminError>;   // InvalidCron / InvalidTimeZone
    pub fn next_after(&self, after_ms: i64) -> Option<i64>;                  // strictly greater than after_ms
    pub fn latest_at_or_before(&self, t_ms: i64) -> Option<i64>;   // greatest tick ≤ t_ms
}
pub const TICK_WALK_CAP: u64 = 100_000;
pub struct TickPlan { pub fire: Vec<i64>, pub skipped: u64, pub next_tick_ms: Option<i64>, pub saturated: bool }
pub fn plan_ticks(expr: &CronExpr, next_tick_ms: i64, now_ms: i64, policy: MisfirePolicy,
                  grace_ms: u64, max_catchup: u32) -> TickPlan;
```
- Only `zaamin_core::cron` touches croner; croner is used with its `jiff` feature, `default-features = false`
  [research: deps Q6-chrono, Q7-support-crates]. Time zones resolve through jiff's tz database (bundled `jiff-tzdb` per [research:
  deps Q6-chrono]). **Probe:** croner 5's exact parse/next-occurrence API under the `jiff` feature, which field
  counts it accepts (5-field and optional seconds), and its behaviour on DST gaps and overlaps. zaamin's required
  behaviour, enforced by tests and by an adapter layer if croner differs: a local time that does not exist (spring
  gap) fires at the first instant after the gap; a repeated local time (autumn overlap) fires once, at its first
  occurrence.
- **Probe:** croner 5 (features `std`,`jiff`): does it have a previous-occurrence or backward-iteration API for
  finding the latest occurrence ≤ t? If so, back `CronExpr::latest_at_or_before` with it. If not, keep the bounded
  forward walk (`TICK_WALK_CAP`) as the only implementation: `latest_at_or_before(t)` probes `c = next_after(t − w)`
  for `w = 1_000 ms` doubling (at most 64 probes; none found → `None`) until `c ≤ t`, then walks `next_after` from `c`
  while the value is `≤ t`, at most `TICK_WALK_CAP` values, and returns the last value `≤ t`.
- `plan_ticks`: walk `t := next_tick_ms, next_after(t), …` while `t ≤ now`, keeping only the first `max_catchup` due
  ticks (`head`), the last due tick seen, and the count `n_due`. The walk stops after `TICK_WALK_CAP = 100_000`
  values. If it stops early, `t_latest := latest_at_or_before(now)` and `n_due` is a lower bound (logged once as
  `cron_skip_count_saturated`). Otherwise `t_latest` is the last tick walked.
  `Skip`: fire `[t_latest]` iff `now − t_latest ≤ grace`.
  `RunOnce`: fire `[t_latest]`.
  `RunAll`: fire `head`.
  `skipped = n_due − fired.len()`. `next_tick_ms = next_after(now)`. A stale tick before `t_latest` is never fired by
  Skip or RunOnce.
- Materialization (one transaction per schedule, repeated until `limit` schedules were handled or none is left):
  `SELECT … FROM zaamin.schedules WHERE enabled AND next_tick_ms <= zaamin.now_ms() AND workflow_name = ANY($names)
  AND schedule_id <> ALL($handled) ORDER BY next_tick_ms, schedule_id LIMIT 1 FOR UPDATE SKIP LOCKED` (selecting a
  batch first and locking it afterwards would let locked schedules use up the limit); compute `plan_ticks` with the
  DB `now`;
  for each fired tick insert a run with `idempotency_key = 'cron:' || schedule_id || ':' || tick_ms`,
  `schedule_id`, `scheduled_for_ms = tick_ms`, input = the schedule input (the tick is visible to the workflow via
  `RunRecord::scheduled_for_ms` and `WorkflowContext::scheduled_tick()`), `ON CONFLICT (idempotency_key) DO
  NOTHING`; then `UPDATE zaamin.schedules SET next_tick_ms = $next, last_tick_ms = COALESCE($latest_fired,
  last_tick_ms), skipped_ticks = skipped_ticks + $skipped`, where `$latest_fired` is the maximum fired tick, or NULL
  when none fired (Skip beyond grace keeps the previous `last_tick_ms`); `pg_notify`; `COMMIT`. Enqueue and tick
  advance are atomic (G9) [consult: codex Part 1 specs/01].
- Tick identity. Keys starting with `cron:` and tick links are refused from callers (§8). If a tick's key exists
  anyway, the run that has it is the tick's run only if it carries the same `schedule_id` and `scheduled_for_ms`
  (then the tick counts as fired, whatever the input is now); otherwise the whole transaction of that schedule is
  rolled back, the cursor stays, `TickReport { left_due: true, blocked_by: Some(run) }` reports it,
  `cron_tick_key_taken` is logged, and the pass goes on with the next schedule (a blocked one does not count against
  `limit`). `MemJournal` draws every run id of the call before its first write, so a call that fails changes nothing.
- The schedule input has the limit of run inputs (§3), applied at `upsert_schedule` by the store and before it by
  `RunAdmin::schedule`. `upsert_schedule` of an enabled schedule and `set_schedule_enabled(true)` that changes it
  publish a wake hint without a run id.
- A schedule row that cannot be read or that `ScheduleSpec::validate` refuses (after an upgrade or a change by direct
  SQL) is left due: `TickReport { left_due: true }`, and one log event `cron_schedule_unreadable` per process until the
  schedule is saved, switched or fires again (by schedule id, with the names of the fields). It does not count against
  `limit`, so the schedules behind it fire in the same call; each such row costs one short transaction per pass, with no
  upper bound. `list_schedules` shows it with the names of the fields in `ScheduleRecord::unreadable` (they hold
  defaults), and `set_schedule_enabled(false)`, `upsert_schedule` and `delete_schedule` work on it. A row repaired by
  any means fires at the next pass.
- A schedule whose workflow name is not in the worker's `current` keys is left due (not advanced) and logged; it
  fires according to its misfire policy once registered.
- `upsert_schedule` (and `RunAdmin::schedule`) is keyed by `name`: a new name inserts a row with a fresh
  `schedule_id` from the store's `IdGen`; an existing name updates that row in place and returns its existing
  `schedule_id`, so re-registering after a crash is idempotent and yields the same id. `set_schedule_enabled` and
  `delete_schedule` take that `ScheduleId`, not the name, so a caller that needs to disable or delete a schedule
  later stores the returned id (daromadar: `schedules.zaamin_schedule_id`, spec 13 §6.5).
- `upsert_schedule` recomputes `next_tick_ms = next_after(now)` when the expression, zone or `enabled` changes.
- Probe results (M1, croner 5.0.1): croner has a backward search (`find_previous_occurrence`), which backs
  `latest_at_or_before`; the doubling-window fallback is unused. croner's own zoned search differs from zaamin's DST
  rule for interval patterns (it fires both halves of an overlap), so the adapter layer is required: `CronExpr`
  matches on the wall clock and maps through jiff with the rule above. The rule fires each repeated local time once,
  so in America/New_York on 2026-11-01 `*/30 * * * *` fires 01:00 EDT, 01:30 EDT, then 02:00 EST (a 90-minute gap),
  and on 2026-03-08 `15,45 * * * *` fires once, at 03:00 EDT, for the gap times 02:15 and 02:45.
- `plan_ticks` details: a schedule that is not due (`next_tick_ms > now`) gets an empty plan that keeps
  `next_tick_ms`. When the walk saturates, `n_due` = the walked ticks + 1 (the due tick after them) + 1 if
  `t_latest` lies beyond that tick: a lower bound. `TickPlan::saturated` records it, and stores copy it into
  `TickReport::saturated`; `plan_ticks` logs `cron_skip_count_saturated` (once per plan). Stores build the run key
  with `cron::tick_idempotency_key` and the new `last_tick_ms` with `TickPlan::last_tick_ms(previous)`.

## 13. Testing support in zaamin-core

### 13.1 MemJournal, MemWake, SimulatedClock

```rust
pub struct SimulatedClock { /* AtomicI64 now + BTreeMap of sleepers */ }
impl SimulatedClock {
    pub fn new(start_ms: i64) -> Arc<Self>;
    pub fn advance_ms(&self, ms: u64);          // wakes sleepers whose deadline <= new now
    pub fn set_ms(&self, ms: i64) -> Result<(), ZaaminError>;   // must not go backwards
}
impl Clock for SimulatedClock { … }  impl Sleeper for SimulatedClock { … }
pub struct SeqIdGen { /* counter */ }  pub struct SeqEntropy { /* seeded counter */ }  // deterministic, for tests
pub struct MemJournal { /* Mutex<MemState>, clock: Arc<dyn Clock>, ids: Arc<dyn IdGen>, wake: MemWake */ }
impl MemJournal { pub fn new(clock: Arc<dyn Clock>, ids: Arc<dyn IdGen>) -> Arc<Self>; pub fn wake(&self) -> MemWake; }
```
`MemJournal` implements every `JournalStore` method with one `std::sync::Mutex` held for the whole operation (so each
method is atomic, matching a transaction), uses its injected clock as the store clock and its injected `IdGen` for
run ids the caller did not choose, and passes the full contract. `MemWake` delivers hints through
`tokio::sync::Notify` and supports injected `Gap` events. `MemJournal` and `MemWake` live outside `testkit` (they
contain no deterministic entropy). `SimulatedClock`, `SeqIdGen` and `SeqEntropy` are behind `testkit`; daromadar
crates enable `zaamin-core/testkit` only on dev-dependency edges, which spec 00 R8 checks.

### 13.2 Contract macro

```rust
// zaamin_core::testkit
#[async_trait::async_trait]
pub trait ContractEnv: Send + Sync {
    fn store(&self) -> Arc<dyn JournalStore>;
    async fn now_ms(&self) -> i64;
    async fn advance_ms(&self, ms: u64);       // PG: updates zaamin_test.fake_clock (see below)
    fn store_with_payload_max(&self, max_bytes: u32) -> Arc<dyn JournalStore>;   // same clock and IdGen
}
#[macro_export] macro_rules! assert_journal_contract { ($make_env:expr) => { /* one #[tokio::test] per case */ } }
```
For `zaamin-pg` integration tests, the harness migrates a fresh database, then replaces `zaamin.now_ms()` with a
version reading `zaamin_test.fake_clock`, so time-dependent cases run against PostgreSQL deterministically. Cases
(each is a separate test function generated by the macro):

| group | cases |
|---|---|
| enqueue | `enqueue_creates_queued`, `enqueue_idempotent_same_input`, `enqueue_conflict_different_input`, `enqueue_with_caller_run_id_idempotent` (same id, name and input → `Existing`, one row), `enqueue_caller_run_id_conflict` (same id, other input or other workflow name → `IdempotencyConflict`), `enqueue_caller_run_id_and_key_name_different_runs_conflict`, `enqueue_caller_run_id_with_key_already_used_conflict`, `enqueue_caller_run_id_concurrent_one_row`, `enqueue_nil_run_id_rejected`, `generated_run_id_collision_draws_fresh_id` (the ids the store's generator hands out next are taken by callers), `enqueue_not_before_not_claimable_early`, `payload_too_large_rejected`, `deep_payloads_rejected_identically`, `numbers_normalized_identically`, `failure_codes_sanitized_identically`, `payload_limit_applied_identically` (a small limit: inputs, promise values, rejections, schedule inputs, outputs, in stored form), `reserved_tick_keys_rejected` |
| claim/lease | `claim_increments_epoch`, `claim_respects_registered_keys`, `concurrent_claims_disjoint`, `claim_order_priority_then_due`, `expired_lease_reclaimed_counts_reclaim`, `renew_extends_lease`, `renew_reports_cancel`, `huge_lease_ms_saturates`, `release_lease_requeues`, `expire_worker_leases_makes_claimable`, `starvation_old_due_run_claimed_within_n_passes` |
| fencing / zombie | for **every** fenced method: `zombie_<method>_rejected_after_reclaim` (stale epoch → `LeaseLost`, store unchanged) and `expired_lease_<method>_rejected`; `same_worker_id_old_epoch_rejected`; `lease_token_not_reused_after_retention` (worker 1's epoch-1 token of a run that worker 2 reclaimed and finished, retention deleted and the same id re-enqueued and claimed by worker 1 at epoch 1 again → `LeaseLost{EpochMismatch}` for renew, a write and `complete`, store unchanged); `stale_lease_fenced_before_argument_checks` (zombie and expired lease with refused arguments → `LeaseLost`), `invalid_arguments_rejected_identically` (valid lease, same arguments → the same error in every store, nothing written); `zombie_park_rejected_without_locks`, `expired_lease_park_rejected_without_locks` (timer, promise and retry park of a run without locks → `LeaseLost`, store unchanged, and the owner's same call parks), `fenced_calls_succeed_under_a_valid_lease` (the control: the calls of the zombie and expiry cases succeed under a valid lease) |
| steps | `step_result_replayed_not_rerun`, `step_terminal_failure_replayed`, `retry_wait_parks_and_wakes_at_retry_at`, `retry_attempt_counter_persists`, `locals_flushed_atomically_with_write`, `journal_conflict_on_different_entry`, `identical_reinsert_idempotent`, `step_failure_retry_must_match` |
| at-most-once | `amo_marker_then_result`, `amo_marker_without_result_becomes_indeterminate`, `amo_marker_requires_valid_lease`, `amo_started_marked_indeterminate_on_cancel`, `amo_second_start_never_invokes` (same lease and after a reclaim with the marker still `started`) |
| promises | `resolve_before_create`, `resolve_before_await`, `resolve_while_parked_wakes`, `resolve_while_running_does_not_requeue`, `reject_wins_over_later_resolve`, `identical_resolve_duplicate`, `different_resolve_conflict`, `await_returns_settled_immediately`, `deadline_shrinks_only`, `promise_create_reports_effective_deadline`, `promise_create_retry_returns_recorded`, `await_after_deadline_times_out`, `resolve_after_deadline_unswept_gets_timed_out`, `sweep_times_out_and_wakes`, `deadline_race_resolve_first`, `deadline_race_sweep_first`, `resolve_unknown_run_not_found`, `resolve_terminal_run_rejected`, `pending_promises_cancelled_on_terminal`, `peek_never_parks` |
| timers | `timer_parks_until_wake_at`, `timer_due_by_store_clock`, `timer_wake_at_journaled_once`, `sleep_with_lock_rejected` |
| locks | `lock_free_granted`, `lock_contended_parks`, `lock_fifo_three_waiters`, `release_hands_off_and_wakes`, `release_on_complete`, `release_on_fail`, `release_on_cancel`, `waiter_cancel_removed`, `reentry_rejected`, `release_not_held_rejected`, `await_with_lock_rejected`, `lock_survives_reclaim` |
| cancellation | `cancel_queued_finalizes`, `cancel_waiting_finalizes_cancels_promises`, `cancel_running_sets_flag`, `cancel_terminal_noop`, `cancel_cascades_to_children`, `cancel_then_promise_park_no_deadline_returns_cancelled`, `cancel_then_timer_park_returns_cancelled`, `cancel_then_lock_contended_returns_cancelled_no_waiter`, `cancel_then_retry_park_returns_cancelled`, `park_then_cancel_finalizes_directly`, `cancel_then_amo_start_not_started`, `complete_after_cancel_request_completes`, `parent_terminal_child_lock_waiter_removed` (a `cancel_with_parent` child that is a key's first waiter is finalized with its parent; the holder's release hands the key to the second waiter), `cancel_then_block_finalizes_cancelled`, `cancel_requested_run_claimed_whatever_its_version` (cancel of a running run of an unregistered version, worker dead: the sweep leaves it, a worker without the version claims and finalizes it, its key is handed on) |
| versions | `unregistered_due_run_marked_version_missing`, `version_missing_not_replayed`, `requeue_version_missing_on_register`, `requeue_blocked_nondeterministic`, `version_served_by_live_worker_not_marked_missing` (live, stopped and stale worker rows), `workflow_version_above_i32_max_rejected` (enqueue, every key-list method and schedules refuse `i32::MAX + 1`; `i32::MAX` round-trips) |
| children | `enqueue_child_idempotent_on_replay`, `child_completion_settles_parent_promise`, `child_failure_rejects_parent_promise`, `enqueue_child_retry_returns_recorded_child` (no id and no key; after retention deleted the child), `enqueue_child_records_the_child_it_returns`, `external_child_links_rejected`, `child_links_name_the_leased_run` |
| cron | `upsert_same_name_returns_same_id`, `set_enabled_false_stops_ticks`, `tick_materialized_once`, `concurrent_materializers_one_run_per_tick`, `misfire_skip_within_grace`, `misfire_skip_beyond_grace`, `misfire_skip_beyond_grace_keeps_last_tick_ms`, `misfire_run_once`, `misfire_run_all_capped`, `disabled_schedule_not_fired`, `unregistered_workflow_tick_left_due`, `dst_gap_and_overlap` (America/New_York, 2026-03-08 and 2026-11-01), `schedule_input_payload_limit`, `schedule_changes_publish_a_hint` |
| maintenance | `retention_deletes_only_old_terminal`, `retention_detaches_children`, `next_due_at_reports_min`, `next_due_at_includes_schedules` |
| worker scenarios (full `Worker` over the store, test workflows from `testkit`) | `replay_after_crash_between_steps`, `determinism_violation_by_name`, `determinism_violation_by_input_hash`, `determinism_violation_by_kind`, `trailing_entries_violation`, `at_most_once_crash_after_effect_indeterminate` (fake recipient counter = 1), `at_most_once_crash_before_marker_reexecutes_once`, `approval_flow_resolve_after_restart`, `quota_sleep_until_survives_restart`, `lock_held_across_await_fails_run`, `reclaim_limit_fails_run`, `panic_in_body_fails_run`, `panic_in_step_retried`, `cancel_signal_reaches_step_closure`, `amo_cancel_during_closure_records_result` (cancel requested while the closure runs; the closure returns `Ok` after the signal fires → entry `completed` with that value, then the run is `cancelled`), `amo_cancel_then_crash_finalizes_indeterminate` (cancel requested, worker killed before the closure returns → after restart the run is `cancelled` without replay and the entry is `indeterminate`), `cancel_between_renewal_and_park_finalizes` (a `Deadline::None` promise that is never resolved, all hints dropped, `renew_every_ms` longer than the test; cancel requested after the claim and before the await → the run is `cancelled` after one claim pass with no Resolve), `graceful_shutdown_releases_leases`, `cancel_of_unregistered_version_finalized_by_worker` (run_once passes only, no hints), `version_missing_requeued_by_running_worker` (a worker without the version parks the run while no live worker has it; the worker that has it requeues it at its first heartbeat period and runs it; while that worker is live the other one sweeps nothing), `step_numbers_replay_identically`, `undecodable_step_output_is_a_step_failure`, `journal_hole_blocks_before_running_code`, `determinism_checked_before_lock_misuse` |

### 13.3 Crash fuzzer (proptest)

`testkit::sim` runs N simulated workers (default 3) over one `MemJournal` wrapped in `FaultyStore`, on a
single-threaded executor. Every store call of every worker, the drain's included, passes through a gate; the
generated schedule decides which worker's call proceeds next and injects faults. Generated inputs:
- Programs: each run is a list of `Op::{Step{fail_first: u8}, StepAmo, Sleep{ms}, AwaitPromise{deadline: Option},
  Lock{key: 0..3}, Unlock, Now, Random, Child}` (lock ops well-nested and ordered).
- Schedule actions: `Advance(worker)`, `Crash(worker)` (drop all its futures; restart with a new `WorkerId`),
  `Stall(worker, ms)` (zombie: holds futures while the clock passes its lease; the clock stops at every sleeper
  deadline on the way, and the other workers' renewals go through there, so only this worker's leases expire),
  `CrashAfterEffect(worker)` (after a step closure's effect, before its commit), `AdvanceClock(ms)`, `Resolve(run, name)`, `Reject(run, name)`,
  `Cancel(run)`, `DropHint`, `Gap`. The generator also draws a jump past the lease (`AdvanceClock(lease_ms + 1)`), which
  expires every lease at once, more often than it draws a `Stall`: a stall alone makes fewer zombies.
Invariants checked after every store call that can affect them, every action and at quiescence (drain phase: resolve
all promises of runs that received no `Cancel`, advance past all deadlines, run workers until idle; the drain never
settles a promise of a run whose cancel was requested):
1. Per (run, seq) of `step`: at most one committed result; every replay observed that result.
2. Per (run, seq) of `step_amo`: the external effect counter ≤ 1, ever.
3. Accepted writes per run carry non-decreasing epochs; no write accepted from an epoch lower than the current one,
   counting from the claim that granted it (not from the new owner's first write).
4. Lock keys have at most one holder at any time; grant order per key equals waiter enqueue order: no run that did
   not wait takes a key that others wait for, and a key with waiters has a holder.
5. A promise's settlement never changes after the first.
6. Liveness: after the drain phase every run is terminal, and each output equals the model's expected output for
   the settlements and indeterminate outcomes that occurred.
7. Every run that received `Cancel` becomes terminal in a drain phase that issues no `Resolve`/`Reject` for that run.
Fast tier: 64 cases, ≤ 30 actions. Slow tier (`::slow::` module, brief §11): 2,304 cases (spec 11 §3.3: ≥ 2,048), ≤ 300
actions, 5 workers.

## Tests

Fast tier (`cargo nextest run -p zaamin-core --lib`, no I/O, `SimulatedClock`):
- `assert_journal_contract!(MemEnv::new())`: every case of §13.2.
- Unit: `canon` (key order independence, distinct encodings for `"1"` vs `1`, array vs object), `RetryPolicy`
  (table of `delay_ms` for attempts 1–10 with defaults, saturation at `u64::MAX` initial, jitter bounds and
  determinism, `retry_after_ms` capping, `validate` rejects `max_attempts = 0` and `multiplier_x100 < 100`),
  `plan_ticks` (every policy × {no misfire, inside grace, beyond grace, > max_catchup ticks}; RunOnce and Skip after
  250 missed minutely ticks fire the true latest tick ≤ now, not t_100; Skip with 250 missed ticks where only the
  latest is within grace fires it; RunAll fires exactly the first `max_catchup`; `skipped = due − fired`; a walk that
  hits `TICK_WALK_CAP` uses `latest_at_or_before(now)` and saturates `n_due`), `CronExpr::latest_at_or_before`
  (greatest tick ≤ t, exact-tick input returns itself, DST gap and overlap zones), `CronExpr` parse
  errors and time-zone errors, `Registry` (duplicate, current version selection), `WorkerConfig` validation (each
  zero field, `renew_every_ms = lease_ms / 2 + 1`, `retention_ms = Some(0)` → `InvalidConfig` naming the field;
  the §9.1 defaults pass), context poisoning after an
  interrupt, lock-order violation, reserved promise names, name/size limits, `WorkflowContext` replay cursor.
- Crash fuzzer, 64 cases.
- Worker engine: a `renew` call that never answers (`FaultyStore` stall, `SimulatedClock`) presumes the lease lost at
  the renewal deadline (claim + 25 s with the defaults) without a write; a cancel observed by the renewal ends a 60 s
  inline retry backoff of a run that holds a lock at once (the run is `cancelled` at 10 s and the key is free).
- Cron: with a 60 s poll interval and every hint dropped, a schedule that fires every second skips no tick, on an idle
  worker next to a schedule left due and on a worker whose slots are all taken. `MemJournal`: a materialization that
  runs out of ids on a later tick or schedule changes nothing; an existing run with a tick's key is accepted only with
  that schedule and tick.
- Spec 14 rows served by this suite: SEC-APR-02 = contract case `resolve_before_await`; SEC-EFF-04 = contract case
  `amo_marker_without_result_becomes_indeterminate`.

Slow tier (same binaries, `slow` profile): crash fuzzer 2,000 cases; a 10,000-run claim fairness simulation over
`MemJournal`.

Integration tier (`crates/zaamin-pg/tests/`, gated by `DAROMADAR_IT_PG_URL`; PostgreSQL ≥ 16):
- `assert_journal_contract!(create())` (`async fn create() -> Option<PgContractEnv>`) with the fake-clock function.
- Migrations: `migrate` on a database without schema `zaamin` succeeds (bootstrap step 2 before the first read);
  a second `migrate` applies nothing; checksum mismatch, `Gap` and `DatabaseAhead` refuse without applying;
  two concurrent `migrate` calls serialize on the per-schema advisory lock; with spec 10's outer `MIGRATE_LOCK_KEY`
  held by another session of the same test, `migrate` still completes (different keys); `check_schema` as the app
  role reports 0 before `migrate` and `EXPECTED_VERSION` after `migrate` plus the grant rule; a `migrate` future
  aborted while it holds the migration lock leaves the lock free for another session.
- Grants: the four statements of spec 13 §4.3's generic rule (a test constant copied from spec 13, schema `zaamin`)
  applied twice for a test DML role (idempotent); the whole `assert_journal_contract!` suite passes with the
  `PgJournal` pool connecting as that role (the fake-clock helper keeps its owner connection); `nextval('zaamin.lock_waiter_order')`, `nextval('zaamin.run_incarnation')`, `zaamin.now_ms()` and `zaamin.key_hash('k')` work as
  that role; `SELECT` on `zaamin._migrations` works and `INSERT`/`UPDATE`/`DELETE` on it fail with SQLSTATE 42501;
  no file under `crates/zaamin-pg/migrations/` contains `GRANT`, `REVOKE` or `SECURITY DEFINER`.
- Lock-order stress: 8 tasks × 1,500 random acquire/release/cancel operations on 4 keys (also cancels of parked
  waiters, takeovers of a run whose old owner is writing, and promises that resolvers, the sweep and the run's end
  race for), no deadlock surviving the retry loop, invariants 3–5 of §13.3 checked from the tables and from a history
  that triggers record at write time: the run row each journal write was made under, every grant, wait and hand-off
  in order, every settlement.
- Cancel racing park: `cancel_run` and a parking write (`promise_await` pending, `park_timer` not due,
  `lock_acquire` contended, `record_step_retry(park)`) of the same run on two connections, in both commit orders
  (forced with a row lock held by a third connection, for each of the four) → the run ends `cancelled`, never
  `waiting` with `cancel_requested_at_ms` set.
- Resolve racing the deadline: a resolver that decided before the deadline and commits while the sweep, after the
  deadline, waits behind it wins; a resolver that gets the run row only after the deadline records the timeout; in
  every order there is one settlement and it never changes.
- Fence clock: a `renew` and a fenced write that wait for the run row (held `FOR SHARE` by another session) across
  the lease expiry, without a reclaim, return `LeaseLost{Expired}` and write nothing.
- Isolation: with sessions that default to `REPEATABLE READ`, a lock waiter that commits while the holder's
  `lock_release` or `complete` waits for the key's advisory lock still receives the key.
- Unreadable rows: a due run whose input or labels were nested too deep by direct SQL is claimed `unreadable` together
  with its healthy siblings; a worker pass fails it (`input_decode`) and runs the sibling.
- `normalize_json` against the server: for floats of every magnitude, the value `JSONB` gives back is the normalized
  one, whether or not it was normalized before it was stored.
- `expire_worker_leases` with a clock that advances at every read sets equal expiry and due times; a generated
  schedule id that collides leaves both schedules intact.
- Cron: with `limit` due schedules locked by another session, the pass fires the unlocked one behind them; a run that
  has a tick's key without being its run blocks that schedule only, and its transaction is rolled back.
- LISTEN/NOTIFY: hint delivered after commit only; listener restart produces `Gap` and a rescan claims the run;
  worker liveness with notifications disabled (poll only).
- Claim fairness: 1,000 due runs, all claimed in due order within ⌈1000 / claim_batch⌉ passes.
- `crates/zaamin-valkey/tests/` (gated by `DAROMADAR_IT_VALKEY_URL`): publish/subscribe round trip, `Gap` after a
  forced reconnect, worker over `PgJournal` + Valkey wake with Valkey stopped mid-test still completes runs via polling.

## Out of scope for v1

- Concurrency inside one workflow body (`join!` of context operations); use child runs.
- Lock-wait timeouts, read/write (shared) locks, and any API to acquire or release a lock from outside a workflow
  body or from inside a step closure.
- Automatic migration of in-flight runs across workflow versions; patch markers.
- Multi-host worker fleets and any tailing of journal tables by sequence number [research: priorart B3c].
- A Restate (or any external orchestrator) backend.

## Decisions taken in this spec

- One crate feature `testkit` in `zaamin-core` for the contract macro, `FaultyStore`, the simulator,
  `SimulatedClock`, `SeqIdGen` and `SeqEntropy`; it is in spec 00 R8's test-feature set, so only dev-dependency edges
  enable it. Feature `system` (default) for `SystemClock`/`UuidV7Gen`/`OsEntropy`/`TokioSleeper`. `MemJournal` and
  `MemWake` stay outside `testkit`. No new crates.
- Callers may choose the run id: `EnqueueRequest::run_id` and `StartOptions::run_id`. `enqueue` is idempotent on
  `run_id` with the same name + input-digest check as `idempotency_key`; a `run_id` and a key that name different
  runs conflict. The workflow version is not compared. This lets daromadar use its `RunId` as the zaamin run id and
  create its own row before starting the run (spec 12 D-2, spec 13 §10). Stores take an injected `IdGen` for ids the
  caller did not choose. Child runs pass their journaled id through the same field.
- `StartOptions` is defined here (`run_id`, `idempotency_key`, `priority`, `not_before_ms`, `labels`, with `Default`);
  `RunAdmin::start::<W>` always starts `registry.current_version(W::NAME)`.
- Retrying after `Indeterminate` is an application decision expressed as a new at-most-once step name; for
  daromadar either owner approval or a durable ledger record proving the effect never started (spec 12 §7.4).
- Keyed locks are workflow-body operations only, with no external API and no wait timeout. daromadar's sandbox
  exclusion is the in-process `SandboxLocks` in `daromadar-sandbox` (module `locks`, spec 06 §12.1, resolution A8)
  and does not use them.
- `Sleeper` trait added to the core's injected traits (needed for attempt timeouts and inline backoff under a
  simulated clock).
- Step functions take an explicit `input: &I` argument so the determinism check can hash it; context operations are
  `&mut self` (sequential); results use a nested `Result<Result<T, StepFailure>, Interrupt>` so engine control flow
  propagates with `?` while step outcomes stay data.
- At-most-once steps never retry automatically; any closure error is recorded as `failed`; a timeout or panic
  during the closure is recorded as `indeterminate`. A cancel request only fires `StepCtx::cancel`; the engine keeps
  awaiting the closure and records what it returns. Lease loss and shutdown past the grace period drop the future
  with no write; the `started` marker becomes `indeterminate` at replay or finalize. Applications reconcile their
  own records of effects after a run is cancelled without replay (daromadar: spec 12 §10.3). A cancel requested
  before the marker commits means no marker is written and the closure is never invoked (`StartOutcome::Cancelled`).
- Cancellation fence (§5.6): every fenced write's fence SELECT also reads `cancel_requested_at_ms` under the run row
  lock that `cancel_run` takes. A parking transition (`park_timer`, `promise_await`, `lock_acquire`,
  `record_step_retry(park = true)`) on a run whose cancel was requested commits its locals and entry, does not park,
  inserts no lock waiter and returns `Cancelled` (`TimerOutcome`, `AwaitOutcome`, `LockOutcome`, `RetryOutcome`,
  `StartOutcome` all carry a `Cancelled` variant); the worker then calls `finish_cancelled`. So a run whose cancel was
  requested is never parked, including on a `Deadline::None` promise that is never resolved. `complete` and `fail`
  still commit after a cancel request: the first terminal transition wins and `CancelOutcome::Requested` does not
  promise final status `cancelled`.
- `step` takes an `Fn` closure called once per attempt; closures clone owned captures inside the body before
  building an `async move` future. `step_at_most_once` takes `FnOnce`. The signatures are unchanged.
- Determinism violations park the run as `nondeterministic` (operator requeue or cancel) instead of failing it.
- Statuses `version_missing` and `nondeterministic` are explicit run statuses; `waiting` carries a `wait_kind`.
- `next_wake_at_ms` doubles as lease expiry for running rows, so one partial index serves claim and reclaim.
- No separate `zaamin.timers` table: timers are journal entries plus `runs.next_wake_at_ms`; a `zaamin.timers` view
  keeps the canonical name.
- Promise deadlines only shrink (min of all given); resolvers enforce deadlines themselves.
- Lock-order rule (new keys must sort after held keys) to exclude cross-run deadlocks; locks belong to runs.
- Retry jitter derived from SHA-256(run_id, seq, attempt): reproducible without journaling entropy.
- Local journaled values (`now`, `random`, `new_id`) are buffered and flushed with the next write and before any
  step closure.
- Defaults: lease 30 s, renew 10 s, poll 1 s, max 8 concurrent runs, inline backoff ≤ 2 s, `max_reclaims` 20,
  payload ≤ 1 MiB, retention 30 days, misfire `RunOnce` with 60 s grace, `max_catchup` 100.
- Cron catch-up (§12): `plan_ticks` walks due ticks forward, keeping only the first `max_catchup` (`head`), the last
  due tick and a count, and stops after `TICK_WALK_CAP = 100_000` values; on early stop the latest due tick comes from
  `CronExpr::latest_at_or_before(now)` and the skip count is a logged lower bound (`cron_skip_count_saturated`). Skip
  and RunOnce always fire the true latest due tick, never a stale one. `latest_at_or_before` uses croner's backward
  search if the probe finds one, else a doubling-window probe plus a bounded forward walk. Materialization writes
  `last_tick_ms = COALESCE($latest_fired, last_tick_ms)`, so a Skip beyond grace keeps the previous value.
- daromadar configures the worker through a `[zaamin]` table in `daromadar.toml` whose keys are the `WorkerConfig`
  field names without unit suffixes and whose durations and sizes are unit strings (`lease = "30s"`,
  `retention = "30d"`, `payload_max = "1MiB"`), per spec 10 §9.2's value rule; this spec owns their semantics and
  defaults (§9.1). `retention = "0"` means keep forever. `poll_interval` lives in `[zaamin]`, not `[wake]`;
  `[wake]` only selects the backend. `[zaamin] max_concurrent_runs` (default 8) is the single run-concurrency
  setting; `[daemon]` has no `max_concurrent_runs`, and turn concurrency is spec 12's `[daemon]
  max_concurrent_turns` (default 2), which zaamin does not read.
  `Worker::new` validates the struct and returns `ZaaminError::InvalidConfig { field }`.
- zaamin has no workspace/tenant column; the embedding application namespaces idempotency keys, lock keys and
  schedule names (daromadar: prefix with the workspace id) and uses `labels` for its own ids.
- Schedules are upserted by `name` and return a stable `ScheduleId`; disabling and deleting take that id. An
  embedding application that cancels schedules stores the returned id itself (daromadar:
  `schedules.zaamin_schedule_id`, spec 13 §6.5, spec 12 §15) rather than scanning `list_schedules` by name.
- zaamin-pg has no grant routine (resolution A14): no `GRANT`/`REVOKE` in migrations, no `ALTER DEFAULT
  PRIVILEGES`; the host applies spec 13 §4.3's generic engine rule to schema `zaamin` after every migration pass. The
  DDL keeps that rule sufficient (tables, one non-updatable view, one sequence, two functions with PUBLIC's default
  `EXECUTE`); the app role reads but cannot write `zaamin._migrations`.
- Own migration runner with `zaamin._migrations` (name, SHA-256 checksum) under the per-schema advisory lock
  `hashtextextended('zaamin._migrations', 0)` (spec 13 §3.4 convention), nested inside spec 10's outer migration
  lock when daromadar runs it. The runner creates schema `zaamin` and `zaamin._migrations` itself, idempotently,
  before reading applied rows; `0001_init.sql` no longer contains them. `check_schema` and `EXPECTED_VERSION` let the
  daemon apply spec 10's `db.migrate_on_start` rule (default `"check"`, `"auto"` opt-in) to the zaamin schema.
- Startup lease takeover (`expire_worker_leases`) is allowed only after the daemon holds both single-instance locks
  (spec 09 §10 `serve` steps 3 and 6).
- Terminal zaamin runs are deleted after `retention` (default 30 days; resolution B2). daromadar copies everything
  the console and audit need into its own schema at run termination (spec 12, spec 13), so nothing in `daromadar.*`
  depends on zaamin rows after termination. Retention also bounds the dedupe window of a caller-chosen `run_id` (§8);
  this is safe because daromadar only (re)starts runs whose own row is non-terminal and has no engine start recorded
  (spec 13 §10.2), and treats a missing zaamin row as terminal only for runs whose engine start is recorded (spec 12
  §10.3), since `get_run` returns `None` both before enqueue and after retention deletes the row.
- Integration tests replace `zaamin.now_ms()` with a fake-clock function in the test database.
- M1 integration (choices where this spec was silent; the public API of `zaamin-core` follows them):
  - `WorkflowContext::step`, `step_at_most_once` and `enqueue_child` are `fn … -> impl Future<Output = …> + Send`
    instead of `async fn` (call sites are unchanged): the input is encoded when the operation is called, so the
    future does not borrow `input` and is `Send` without `I: Sync`.
  - `Worker::run_once` returns `PassReport` (claimed, full batch, promises timed out, version-missing, ticks fired,
    deleted); `TickReport` is the per-schedule result of `materialize_due_ticks`. `Worker::take_over_leases` wraps
    `expire_worker_leases` for §9.5. `ClaimedRun` carries `claim_count`, `labels` and `schedule` for the §5 accessors.
  - Records the trait names without defining them follow the §10.1 columns: `RunRecord`, `PromiseRecord`,
    `ScheduleRecord`, `WorkerInfo`; `RunFilter` = statuses, workflow name, parent, schedule and an optional limit,
    ordered by `(created_at_ms, run_id)`. `RunAdmin::count_runs_by_version` counts non-terminal runs via `list_runs`.
  - `canon` nodes are `tag:u8, len:u32 BE, payload` with `count:u32 BE` first in array and object payloads; `kind`,
    `name` and object keys are string nodes. The settlement digest is `canon::digest("settlement", state, value)`
    with `value = null` for `timed_out` and `cancelled` and `{"code","message"}` for rejections.
  - Journal outputs written by stores: `promise_await` completed → the `PromiseSettlement` as JSON
    (`{"state", "value"}`); `promise_create` / `promise_peek` → `Option<PromiseSettlement>` (`null` while
    pending); `timer` → the `wake_at_ms` column only; `lock_acquire` → no output. Engine-written outputs: `now` i64,
    `random` u64, `new_id` and `child` the UUID string.
  - Stores settle a parent's `child:{name}` promise with `settled_by = "zaamin:child"`; deadline and terminal
    settlements use `zaamin:deadline` and `zaamin:terminal`. Resolvers are refused reserved names (`zaamin:`,
    `child:`) and rejection codes outside `[a-z0-9_]{1,64}`; a settled row created by a resolver keeps
    `created_by_run = false` until the run creates or awaits it. `requeue_blocked` accepts `nondeterministic` and
    `version_missing` runs. `RetryPolicy::validate` also rejects `jitter_x100 > 100`; `delay_ms` treats attempt 0
    as 1. `OsEntropy::next_u64` panics if the OS random source fails (the trait is infallible).
  - A contended `lock_acquire` while holding lower keys parks the run with its keys (§5.5, §8); only promise and
    timer suspends with held locks are `LockHeldAcrossSuspend` (contract case `lock_wait_while_holding_lower_key`).
  - `zaamin-pg` exports, beyond §10.1: `Migration`, `MIGRATIONS`, `plan` (the step-3 checks as a pure function),
    `migrate_with` (an explicit migration list, for tests), `PgJournal::pool`, `PgWakeSignal::{new, from_pool}`,
    `PgWakeSubscription`, `LISTENER_APPLICATION_NAME` (`zaamin-listener`) and `WAKE_CHANNEL` (`zaamin_wake`).
    `PgWakeSignal` turns sqlx's automatic reconnect off and reconnects itself, so every lost listener connection is
    reported as `WakeEvent::Gap`.
  - `testkit` also exports `FaultyStore` (armed faults before a call or after its commit, a shared `CallLog`, a
    scheduling `Gate`) and `testkit::sim` (§13.3). The simulator's workers drive `run_once` passes, which never
    read wake events, so the `DropHint` and `Gap` actions of §13.3 have no observable effect there and are not
    generated; wake-hint loss is covered by the worker-loop scenarios with all hints dropped and by the
    integration tests of §10.8. The fast tier's 64 cases are split over seven tests of 16 or 8 cases (per-test
    budget, spec 11 §5.1).
  - U+0000 (M1 review): PostgreSQL `JSONB` rejects `\u0000` (SQLSTATE 22P05) and `TEXT` the NUL byte (22021),
    so a payload with it would be a deterministic store failure that the worker treats as a backend error (a
    reclaim loop into `reclaim_limit`). zaamin-core therefore refuses it for every store alike:
    `limits::check_payload` (and `check_storable`, used for labels and schedule input/labels) returns
    `ZaaminError::NulCharacter { what }` (code `nul_character`) for a string or object key containing U+0000 in
    run inputs and labels, child inputs, promise values, schedules, step outputs (`record_step_result`) and run
    outputs (`complete`); a step output with it becomes the terminal step failure `output_encode`, a run output
    fails the run `nul_character`. Lock keys, idempotency keys, schedule names and `by` labels with it are
    `InvalidName`. Free text is cleaned instead: `limits::truncate_message` removes U+0000 from failure and
    rejection messages, `StepFailure::storable` / `RunFailure::storable` also from codes, which they sanitize to
    the rule of §4 (the worker applies them to failures the body built, stores to every failure they write), and stores strip it from cancel
    reasons. zaamin-pg maps SQLSTATE 22P05 / 22021 to `NulCharacter` as a backstop. Contract cases
    `nul_in_payload_handled_identically` and `nul_outputs_fail_cleanly`.
  - One payload limit (M1 review): `PgJournal::with_payload_max`, `MemJournal::new_with_payload_max`,
    `RunAdmin::with_payload_max` and `PromiseResolver::with_payload_max` set the limit their checks use
    (default `DEFAULT_PAYLOAD_MAX_BYTES`); the embedding application passes the worker's `payload_max_bytes`
    (daromadar: `[zaamin] payload_max`) to all of them. Both stores check run inputs, promise values and
    `complete` outputs against it. When `complete` is refused with an error other than `LeaseLost` or `Store`
    (for example `PayloadTooLarge` because the store's limit is lower), the worker calls `fail` with the
    refusal's code (`failure_for_fatal`, no locals) instead of leaving the run to lease expiry, since every
    replay would be refused the same way (contract case `store_refused_output_fails_run`).
  - `materialize_due_ticks` applies `limit` separately to schedules whose workflow is in `current` (fired in
    `next_tick_ms` order) and to schedules left due (reported with `TickReport::left_due`, after the fired
    ones). Left-due schedules are never advanced, so in one shared batch they would always sort first and starve
    every registered schedule once `limit` of them exist (contract case
    `left_due_schedules_do_not_starve_registered`).
  - A child's terminal transition settles the parent's `child:{name}` promise with
    `zaamin_core::child_settlement` in every store: `Resolved(output)`, `Rejected{code: "child_failed", message:
    "child run failed: <child failure code>"}` (the child's free-text message is not copied) or
    `Rejected{code: "child_cancelled", message: "child run cancelled"}`. The settlement is journaled and digested
    by the parent, so it must be identical on every backend (`child_failure_rejects_parent_promise` pins it).
- M1 external review (codex and agy, consult round of 2026-11-30); numbered for reference, the guarantees of §2
  are unchanged:
  1. Cancellation and versions (codex Part 1 #5, agy Part 1 #2). `claim` takes a due run whose cancel was requested
     whatever its key, and the version sweep skips such runs, so a cancel of a run whose worker died is finalized
     by any worker (`execute` step 2 needs no handler) and its locks are released; before, the claim filter skipped
     it and the sweep parked it `version_missing` with its locks held. `block` gets the cancellation fence: with a
     cancel requested it finalizes the run `cancelled` (§5.6, §10.7) instead of parking it without a wake time.
     Contract cases `cancel_requested_run_claimed_whatever_its_version`, `cancel_then_block_finalizes_cancelled`,
     `cancel_of_unregistered_version_finalized_by_worker`.
  2. Parent termination (agy Part 1 #1). §10.7 used to requeue `queued`/`waiting` `cancel_with_parent` children
     while their `lock_waiters` rows stayed, so a release could hand a key to a cancelled child out of FIFO order
     and, for a child of an unregistered version, hold it forever. Every non-running such child is now finalized
     `cancelled` in the parent's transaction, with its waiter rows deleted before any hand-off (§5.7, §7.1, §10.7);
     only `running` children get a cancel request. Contract cases `parent_terminal_child_lock_waiter_removed` and
     the changed `cancel_cascades_to_children`.
  3. Run incarnation (codex Part 1 #2). Retention frees a run id for reuse (§8), and the epoch restarts at 1, so a
     zombie's token `(run_id, worker, epoch)` could equal the new run's token. Every run row gets a never-repeating
     incarnation (`zaamin.run_incarnation`, a counter in `MemJournal`), `LeaseToken` and `RunRecord` carry it, and
     every fence (including `renew`) compares it (§3, §8, §10.1, §10.3, §10.4). Contract case
     `lease_token_not_reused_after_retention`.
  4. Renewal deadline (codex Part 1 #9). The presumed-lost rule of §9.2 step 4 was checked only after a `renew`
     returned an error, so a call that never answered kept the closure running past the lease. Each `renew` is now
     raced against `last_ok + lease_ms − renew_every_ms / 2` (worker clock, `last_ok` = start of the last successful
     call); the half-period margin keeps `renew_every_ms = lease_ms / 2` valid, and the default timing of failed
     renewals is unchanged (lost after two failures, at 20 s). An inline retry backoff ends at once when a cancel or
     lease loss is observed (§5.6), so a run holding a lock does not keep it for a whole backoff. `FaultyStore`
     gains `FaultKind::Stall` (`stall_next`) for the test.
  5. Shared version availability (codex Part 2). A worker's own registry decided the sweep, so one worker could park
     a run that another live worker serves, and only a worker restart requeued it. `mark_version_missing` gains
     `worker_ttl_ms` and treats a key as served when a live `zaamin.workers` row (not stopped, heartbeat younger
     than the TTL; the worker passes 3 × `heartbeat_every_ms`) lists it, and a running worker requeues
     `version_missing` runs of its keys every heartbeat period (§4, §8, §9.2, §9.4, §10.7). `PassReport::requeued`
     counts them. Contract cases `version_served_by_live_worker_not_marked_missing`,
     `version_missing_requeued_by_running_worker`.
  6. Version range (codex Part 2). Versions are `1..=i32::MAX` (`WorkflowKey::MAX_VERSION`), checked by
     `WorkflowKey::validate` and `ScheduleSpec::validate`, and both stores validate every key list they receive, so
     a registered version can no longer break PostgreSQL's `INTEGER` binding at startup (§3). Narrowing was chosen
     over `BIGINT` columns: no workflow needs more than two billion versions, and the type stays `u32`. Contract case
     `workflow_version_above_i32_max_rejected`.
  7. Fence clock (codex Part 1 #1). The fence and `renew` read the clock in the statement that takes the row lock, so
     a write or renewal that waited for the row across the lease expiry was accepted when nobody had changed the row.
     The row is locked first and the clock is read in a later statement; `renew` is the fence plus an update (§10.2,
     §10.3, §10.4). `upsert_schedule` reads the clock after its row lock too.
  8. Isolation (codex Part 1 #4). `READ COMMITTED` was inherited from the session default; under `REPEATABLE READ` a
     release or finalize that waited for a key's advisory lock did not see the waiter that committed meanwhile and
     freed the key without handing it on. Every journal transaction now names its isolation level (§10.2).
  9. Fence before arguments (agy Part 1 #3). Some methods refused arguments before the fence, in one store or both,
     so a zombie could get a refusal (and the worker would then try to fail the run) instead of `LeaseLost`. All
     `LeaseToken` methods fence first, and the stores agree on the refusal: a wrong entry kind or state is
     `InvalidEntryTransition` in both (PostgreSQL returned `JournalConflict`, which now means only that the journal
     holds something else), and `MemJournal` checks local entries like PostgreSQL (§8). Contract cases
     `stale_lease_fenced_before_argument_checks`, `invalid_arguments_rejected_identically`.
  10. Generated ids (agy Part 1 #4.1). PostgreSQL drew a run id once before its retry loop, so every retry after a
      collision used the same id. It is drawn per attempt, also for schedule ids, where a collision used to overwrite
      the other schedule's row (§10.9). Contract case `generated_run_id_collision_draws_fresh_id`.
  11. Lease arithmetic (agy Part 1 #5c, #5d). `expire_worker_leases` uses one clock read and hints in both stores
      (§9.5). `now + lease_ms` saturates in both stores instead of overflowing `BIGINT`, and a `lease_ms` above
      `i64::MAX` is `InvalidConfig` in `WorkerConfig::validate`, `claim` and `renew` (§8, §9.1). Contract case
      `huge_lease_ms_saturates`.
  12. Migration lock (codex Part 1 #12, agy Part 1 #5f). A cancelled `migrate` returned its connection to the owner
      pool with the session advisory lock held. The connection now closes on drop (§10.1).
  13. At-most-once start (codex Part 1 #3). `record_step_started` answered `Started`, the permission to invoke, for a
      marker that another call had inserted, so the store API authorized two invocations (the context never did). It
      answers the new `StartOutcome::AlreadyStarted`, and the context reconciles the entry to `Indeterminate` (§5.1,
      §8). Contract case `amo_second_start_never_invokes`.
  14. Live and replayed values (codex Part 1 #6). A step returned its original value live and a decoded one on replay,
      so a NaN was committed as a success that could not be replayed, and `JSONB` number rewriting (or `serde_json`'s
      inexact float parser) changed a value between the first execution and its replay. Every store keeps the stored
      form of §3, the engine decodes it before it commits a success and returns the decoded value, and an output that
      does not decode is the step failure `output_encode` (§3, §5.1, §8). A normalized `JSONB` column was preferred
      over a text column: the form is the same in both stores and stays queryable. Contract cases
      `step_numbers_replay_identically`, `undecodable_step_output_is_a_step_failure`,
      `numbers_normalized_identically`.
  15. Journal holes and lock misuse (codex Part 1 #7). §5.8 treated every missing position as the end of the history,
      so an interior hole ran new code before recorded operations; and the lock-misuse checks came before the
      determinism check, so changed code failed the run and released its locks instead of blocking it (G10). Both now
      block (§5.8). Contract cases `journal_hole_blocks_before_running_code`, `determinism_checked_before_lock_misuse`.
  16. Nesting (codex Part 1 #8). A value nested deeper than `serde_json` parses was accepted, and one such run input
      then failed the decode, and rolled back, every claim batch it was in. Nesting is bounded at every boundary (§3,
      §8), and `claim` parses input and labels per row and returns an unreadable one to the worker, which fails it
      (§9.2, §10.3). Contract case `deep_payloads_rejected_identically`; integration tests of §Tests.
  17. Step failures (agy Part 1 #5b). `MemJournal` ignored the failure when it compared a repeated `failed` result;
      another failure is `JournalConflict` in both stores (a `failed` result without a failure is refused since
      entry 9). Contract case `step_failure_retry_must_match`.
  18. Child names and failure codes (agy Part 1 #7). A child name of 214 to 250 bytes passed the name check and failed
      on the idempotency key after a `new_id` was taken; `limits::validate_child_name` checks all three derived names
      first (§5.7). Failure codes of run and step failures are sanitized to `[a-z0-9_]{1,64}` (§4): refusing a code
      that a closure built through public fields would turn a step failure into a run failure. Contract case
      `failure_codes_sanitized_identically`.
  19. Effective deadline (agy Part 2 #2, agy Part 1 #5a). `PromiseHandle::deadline_at_ms` reported the deadline of its
      own call. `promise_create` returns and journals the effective one (§5.2, §8): the minimum of the row's and the
      call's, also when the promise is already settled (a settled row itself never changes). A repeated
      `promise_create` returns what its entry recorded in both stores; `MemJournal` used to evaluate it again. Contract
      case `promise_create_reports_effective_deadline`.
  20. Cron tick identity and input size (codex Part 1 #10, agy Part 1 #7). `enqueue` took the engine's key
      `cron:{schedule_id}:{tick_ms}` from callers, and materialization counted whatever run had it as the fired tick
      and advanced. Keys starting with `cron:` and tick links are refused from callers, an existing run is the tick's
      only if it carries the schedule and the tick, and any other one blocks the schedule without advancing it (§8,
      §12; `TickReport::blocked_by`). A prefix was preferred over a second unique index: the key stays the only
      identity, and `runs.schedule_id` / `scheduled_for_ms` already hold the provenance. `upsert_schedule` applies
      the payload limit of run inputs. Contract cases `reserved_tick_keys_rejected`, `schedule_input_payload_limit`.
  21. `MemJournal` materialization (codex Part 1 #11). Ticks were inserted one by one before later fallible id draws,
      so a failing call left runs behind an unmoved cursor. All ids are drawn before the first write, over all
      schedules of the call (§12). `upsert_schedule` no longer asks a colliding generator for ever (`Corrupt`).
  22. Cron wake-up and batch selection (agy Part 1 #6). `next_due_at` ignored schedules, so an idle worker slept past
      ticks; it covers enabled schedules and takes `after_ms`, the store time before the pass (§8, §9.2). Without
      that bound a schedule left due, or a due run while all slots are taken, would keep the minimum in the past and
      every wait at the poll interval. Changes of enabled schedules publish a hint. §12's batch `SELECT … LIMIT $n`
      was run without `SKIP LOCKED`, so locked schedules used up the limit; each transaction now selects and locks one
      schedule. Contract cases `next_due_at_includes_schedules`, `schedule_changes_publish_a_hint`.
  23. `enqueue_child` retries (agy Part 1 #4.2). A retry after an ambiguous commit evaluated the run identity again and
      inserted a second child when the request had no id and no key, or when retention had deleted the first. It
      returns the id that the entry records, and the store, not the caller, writes that id (§8). Contract cases
      `enqueue_child_retry_returns_recorded_child`, `enqueue_child_records_the_child_it_returns`.
  24. Payload limit of settlements (codex Part 2, agy Part 1 #5e). `MemJournal` applied the limit to rejections,
      PostgreSQL and `PromiseResolver` did not, and PostgreSQL measured promise values before normalization, so the
      same call settled in one store and was refused in the other. One check (`PromiseSettlement::validate`) is used
      by all three; worker, resolver and `RunAdmin` measure the stored form too (§3, §8). A repeated `promise_create`
      (agy Part 1 #5a) was fixed with entry 19. Contract cases `payload_limit_applied_identically`,
      `promise_create_retry_returns_recorded`.
  25. Vacuous race and stress tests (codex Part 2, agy Part 1 #8). The lock-order stress test compared final epochs
      and final table counts only, never reclaimed a run and never cancelled a parked waiter; the resolve/timeout race
      always started after the deadline; only the promise park was raced in both commit orders; the fencing cases of
      the parking calls used a run whose lock refuses the park anyway. §Tests and §13.2 now say what each must show.
      Contract cases `zombie_park_rejected_without_locks`, `expired_lease_park_rejected_without_locks`,
      `fenced_calls_succeed_under_a_valid_lease`.
  26. Simulator (agy Part 1 #8, agy Part 2 #4). Invariants 3 and 4 missed a stale write before the new owner's first
      write, a run that takes a key past its waiters and a free key with waiters, and did not check the order in the
      drain; `Stall` expired every worker's lease. §13.3 states both. `CallRecord` gains `claimed`, `Gate` gains
      `open_method`, `SimReport` gains `effect_crashes`.
  27. Plan restarts (found by the extended stress test). The plan of a terminal transition lists the waiters of its
      held keys, so a waiter that came or went between the reads restarted the transaction, and a `cancel_run` of a
      holder of contended keys could use up the retries and fail with a transient `StoreError`. The waiters are read
      again under the keys' advisory locks (§10.2, §10.7).
  28. Integration harness (agy Part 2 #3). The crash test no longer uses an environment variable that spec 11 §5.3 does
      not list or a helper that looks like a passing test; role URLs drop identity in query parameters; the DDL check
      of spec 11 §5.4 is part of the harness that the other adapters copy.
  29. Child links from outside (found while checking entry 20). `enqueue` accepted a `parent` link and a child's
      idempotency key. A forged child was not in the parent's journal and, inserted while the parent ended, outlived
      it; a taken key made the real `enqueue_child` fail. Both stores refuse them (§8, `validate_external`). Contract
      case `external_child_links_rejected`.
  30. Heartbeats (three code reviews of these fixes). Entry 5 made the heartbeat decide whether a version is served,
      but the heartbeat was the last step of a pass: an earlier step that failed skipped it, one that took long or did
      not answer delayed it, nothing woke an idle worker for it, `run_once` had none while its runs executed, and a
      worker clock that was set back stopped it. A live worker could so be taken for dead and its runs parked
      `version_missing`. The first fix patched each of these in the pass and left gaps; the second gave the heartbeat
      its own loop but tied the requeue to it, so that a long requeue could never finish and one lost call could cost
      the worker its liveness. §9.2 now has two loops, one for each, from the startup to the last run, and a slow store
      is not mistaken for a lost call. Not taken from the reviews: a time limit for the requeue, because no other store
      call of the loop has one and a hung connection is the store's to end (TCP keepalive, `statement_timeout`). `run_once` keeps
      its call order (a heartbeat at its start cost the simulator more than half of its zombie writes in the fast
      tier), so its limits are stated instead. Tests of `worker::tests_engine` with `heartbeat`, `requeue` or
      `long_pass` in their names.
  31. Cancel before the reclaim limit (code review). `execute` checked the limit first, so a crash-looping run whose
      cancel had been accepted ended `failed`. Test `a_cancelled_run_over_the_reclaim_limit_ends_cancelled`.
  32. Foreign child links (code reviews). Entry 29 left `enqueue_child` open: it took a parent link or a child's key of
      a run that the lease does not name, or of another child of the same run. Contract case
      `child_links_name_the_leased_run`.
  33. Unreadable schedules (code reviews). One schedule row that does not parse ended every materialization, and with
      it cron for every schedule; it also failed `list_schedules`, and could not be switched off. §12 says what happens
      now. A version that remembered such rows, so as not to read them again, was dropped: a repair that did not touch
      `updated_at_ms` went unnoticed, and the owner could not see the rows. Not taken from the reviews: a bound on such
      rows per pass, because both bounds that were tried delayed healthy schedules or missed repairs. Integration tests
      `unreadable_schedules_do_not_block_the_others`, `unreadable_schedules_do_not_use_up_the_batch`.
  34. Child inputs (code review). `enqueue_child` measured the input before normalization, so it refused one that fits
      in stored form (entry 24). Test `a_child_input_is_measured_in_stored_form`.
  35. Inline backoff (code review). After a wake-up that was neither a cancel nor a lease loss, the rest of the
      backoff was computed from the wall clock, so a clock that was set back made it longer. The original sleep is
      waited for instead. Test `a_backoff_sleeps_its_time_whatever_the_wall_clock_does`.
  36. Listener exit test (CI). `listen_drop_reconnects_rescans_and_loses_no_wake` failed once on CI and once in 60 local
      runs. The end of an execution starts one more pass, which the test did not wait for; that pass could claim the
      run, or hang on a connection and claim it later, although only the gap's rescan should. With a pause of 400 ms
      planted in the pass the old test failed 15 times in 15. The test now watches the loop's waits: it goes on once
      the loop has waited for a second without a break, and asserts that this wait lasted until connections were
      allowed again. Every assertion is kept. 15 of 15 with the planted pause, 60 of 60 without.
- M1 changed expectations, approved by the owner on 2026-11-30 (spec 11 G3). Each question named the test and the old
  and new behaviour; the answers are quoted. An approval covers the tests it names and nothing else.
  1. `cancel_cascades_to_children` (contract) and `children_settle_parent_and_cascade` (PostgreSQL): a terminal
     parent's queued and waiting `cancel_with_parent` children end `cancelled` in its transaction instead of being
     requeued with a cancel flag (entry 2 above). Answer: "Approve the new rule (Recommended)".
  2. `replayed_writes_are_idempotent` (`MemJournal` unit test): the second start of the same at-most-once step answers
     `AlreadyStarted` instead of `Started` (entry 13). Answer: "Approve the change (Recommended)".
  3. `steps_results_retries_and_conflicts` and `kind_check` (PostgreSQL): a wrong entry kind or state is
     `InvalidEntryTransition` instead of `JournalConflict`; `require_rule` is removed with the helper it tested
     (entry 9). Answer: "Use InvalidEntryTransition (Recommended)".
  4. `lock_order_stress_no_surviving_deadlock` (PostgreSQL exit test): the workload of entry 25, at 1,500 operations
     per task. Every old assertion is kept. Measured before the question, old test (500 operations, 3 runs) against
     new (1,500, 3 runs): lock grants 410 to 426 against 654 to 711, parked acquires 857 to 873 against 2,609 to 2,721,
     releases 903 against 1,176 to 1,245, cancels of the running run 419 against 625 to 634. With 500 or 1,000
     operations the new mix made fewer releases than the old test. Answer: "Approve the workload (Recommended)".
  5. `testkit::sim` (crash/replay exit test): the single-worker `Stall` and the checks of entry 26. A first version
     replaced the old whole-system stall and made 38 % fewer rejected zombie writes in the slow shape (5,518 against
     8,865 in 1,024 cases), so the old clock jump stays beside it (weight 60, it was 40; `Advance` 500, it was 560; all
     other weights unchanged): 2,909 against 2,125 and 4,893 against 4,111 in two fast shapes (8,192 cases each), 14,058
     against 13,301 in the slow shape (1,536 cases). The slow tier runs 2,304 cases (it was 2,048); the fast tier's 64
     cases are seven tests (they were four). Answer: "Approve the simulator (Recommended)".
  6. `kill_9_mid_step_then_second_worker_completes` (PostgreSQL exit test): it starts itself as the process it kills;
     the pseudo-test `helper_worker_process` is gone (entry 28). Its assertions are unchanged. Answer: "Approve the
     change (Recommended)".
  7. `listen_drop_reconnects_rescans_and_loses_no_wake` (PostgreSQL exit test): it waits until the worker loop is idle
     before it cuts the listener's connection (entry 36). Every old assertion is kept, one is added. Answer: "Approve
     the change (Recommended)".

## Changes from the Gemini draft

- `ctx.awakeable()` returned the id only together with the value, so the id could never be sent before suspension;
  replaced by named, run-scoped promises (`promise` / `await_promise`, resolvable before creation, first write wins)
  [consult: codex Q1, agy Q1; research: priorart B1b, B3b].
- `AwakeableId` with an HMAC tag removed: promises are addressed by (run_id, name) and resolvers are authenticated
  application services (brief §6.3).
- No fencing in the draft (zombie workers could write after reclaim); every mutating store call now takes a
  `LeaseToken` with an epoch incremented on claim, checked with the database clock [consult: codex Q1, agy Q1;
  research: priorart B3d].
- "Previously committed steps replay instantly without re-executing Playwright clicks" overstated the guarantee:
  attempts are at-least-once; `step_at_most_once` with a start marker and `Indeterminate` added [consult: codex Q2,
  agy Q2; research: priorart B3b].
- Determinism check compared step names only; it now compares kind, name and input hash, and detects trailing
  entries (DBOS compares names only [research: priorart B3b]).
- Awakeable timeouts were never claimed (`SuspendedAwakeable` absent from the claim query); deadlines now drive
  `next_wake_at_ms`, are enforced at await and at resolve, and are swept [consult: agy Part 1 specs/01, codex Part 1
  specs/01].
- Early-resolve lost wake-up fixed by serializing await and resolve on the run row [consult: agy Part 1 specs/01].
- `sleep_ms` recomputed its wake time on replay; wake time is now journaled once [consult: agy Part 1 specs/01].
- Lock release, FIFO hand-off, orphan release on terminal states, re-entry/order rules and the rule against
  suspending while holding a lock added; `LockGuard` drop semantics removed [consult: agy Part 1 specs/01, codex Q1;
  research: priorart B1b].
- The draft's motivating lock keys (`browser_profile:github`, `cli_slot:claude_primary`) are no longer zaamin locks
  in daromadar: sandbox exclusion must be taken from tool handlers inside a turn step with a wait timeout, which a
  workflow-body lock cannot do, so spec 06 §12.1 implements it in-process (one daemon per user, brief §1).
- The draft enqueued runs only with engine-generated ids; a caller-chosen `run_id` with idempotent enqueue was added
  so the application's own run row can be written before the engine run and share its id (spec 12, spec 13).
- `cancel_run`, workflow `(name, version)` registry with `version_missing` parking, reclaim counting separate from
  retries, child runs, retention of terminal runs and the cron misfire policy with atomic tick materialization added
  [consult: codex Part 1 specs/01, agy Q1].
- Valkey (`zaamin:wake` publish as the wake path) replaced by PostgreSQL LISTEN/NOTIFY as a hint plus a 1 s poll;
  Valkey is an optional `zaamin-valkey` adapter (brief §1) [research: clickstack Q6c; consult: codex Q3, agy Q3].
- Tables moved from `zaamin_*` prefixes in the public schema into schema `zaamin` with its own migration table
  (brief §3); `workspace_id` and `trace_id` columns removed from the engine (generic `labels` instead);
  `idempotency_key` unique globally with an input digest conflict check.
- Removed "~900 lines of safe Rust": unsupported by any measurement; reviewers estimate the engine with fenced SQL,
  cron, the in-memory store, contract macro and property tests at several thousand lines (agy Q18: "~3.5k–4.5k LoC
  for `zaamin` alone", an estimate) [consult: agy Q18, codex Part 1 specs/01].
- Removed "resumes execution in `<2ms`": latency is never a guarantee (brief §0 rule 6); a wake signal is a hint and
  correctness rests on the store and polling [consult: codex Part 1 specs/01].
- Removed the README's optional `--features engine-restate`: no such adapter existed in the manifest
  [consult: agy Part 1 README], restate-server is BSL 1.1 [research: priorart B1a] which CLAUDE.md 1.1 excludes, and
  its semantics differ (a Virtual Object "will be blocked while waiting on the awakeable to be resolved"
  [research: priorart B1b]).
- "0 bytes RAM / 0% CPU while waiting" restated as: the run's future is dropped and its lease released while parked.
- `multiplier_x100` integer retry math kept; jitter added deterministically.
- Worker settings are no longer described as `[zaamin]` keys with the struct's `_ms` names: the TOML keys use unit
  strings without suffixes (spec 10 §9.2 value rule), with an explicit key-to-field table and validation rules (§9.1).

## Open questions

None. (Retention of terminal runs was decided by resolution B2; see Decisions.)
