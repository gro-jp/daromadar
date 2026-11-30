# zaamin: durable execution (developer guide, chapter 6a)

zaamin (ضامن, "guarantor") is the engine that makes daromadar's long jobs survive crashes: an agent run, an approval
that waits for days, a quota sleep, a nightly schedule. It is also a standalone library (`MIT OR Apache-2.0`) that
any Rust program can use. This chapter is for two readers:

- **people embedding zaamin** in their own project: read [What you get](#1-what-you-get), [The mental
  model](#2-the-mental-model), [Getting started](#3-getting-started) and [Pitfalls](#9-pitfalls-and-how-to-spot-them);
- **contributors** changing zaamin itself: read everything, then [spec 01](../../specs/01-ZAAMIN-DURABLE-ENGINE.md)
  in full before touching code.

> **Status:** available from milestone M1. Every command and code sample here works on the M1 code. The crate
> READMEs are the reference for the API: [zaamin-core](../../crates/zaamin-core/README.md) (workflows, worker,
> testing) and [zaamin-pg](../../crates/zaamin-pg/README.md) (PostgreSQL setup and operation). Spec 01 is the
> normative text when anything here disagrees.

## 1. What you get

| crate | what it is | I/O |
|---|---|---|
| `zaamin-core` | the model, the `Worker`, the `JournalStore` / `WakeSignal` traits, `MemJournal`, cron, and (feature `testkit`) the contract macro, `FaultyStore`, the simulator and deterministic clock/ids | none |
| `zaamin-pg` | `PgJournal` and `PgWakeSignal` (LISTEN/NOTIFY) over schema `zaamin`, plus its migrator | PostgreSQL |
| `zaamin-valkey` | an optional Valkey wake signal (milestone M8) | Valkey |

zaamin never depends on daromadar or on another engine; daromadar depends on zaamin. `zaamin-core` must stay free of
network, database, process and file I/O (spec 00 R2/R3, checked by `cargo xtask dag`), which is why everything that
touches the outside world is injected: `Clock`, `IdGen`, `Entropy`, `Sleeper`, and the store and wake signal.

The guarantees in one paragraph (the full list with ids G1–G11 is in the [zaamin-core
README](../../crates/zaamin-core/README.md#guarantees-and-non-guarantees)): a step whose result is committed never
runs again; a step's attempts are at-least-once with a stable idempotency key; at-most-once steps really run at most
once and report `Indeterminate` when a crash leaves the outcome unknown; the first settlement of a promise wins;
wake-ups are never lost; a stale worker can never write; timers fire no earlier than their journaled time; locks are
exclusive and FIFO; cron ticks become runs at most once; replay detects changed code; a run replays only under the
version it started with. What it does not give you: exactly-once effects on remote systems, latency bounds,
ordering between runs, preemption, compensation, secrecy of stored payloads.

## 2. The mental model

### 2.1 A run is a journal plus a replayable body

```text
 workflow body (your code)                     journal (the store)
 ───────────────────────────                   ──────────────────────────────────────────────
 ctx.step("render", …)          ── seq 0 ──▶    step      render   completed  "inv-7.pdf"
 ctx.await_promise("approval")  ── seq 1 ──▶    now                completed  1767225600123
                                ── seq 2 ──▶    promise_await approval completed {"state":"resolved","value":true}
 ctx.step_at_most_once("send")  ── seq 3 ──▶    step_amo  send     started → completed
 ctx.sleep("cool_down", 50)     ── seq 4 ──▶    now                completed  1767225600456
                                ── seq 5 ──▶    timer     cool_down fired     wake_at 1767225600506
```

Every context operation takes the next sequence number **at call time**. On replay, the operation at `seq` looks
up the recorded entry: if `(kind, name, input hash)` match, it returns the recorded result; if they differ, it is a
determinism violation; if there is no entry and none later, execution is live from here on. A missing entry with
later ones recorded (a hole) is a violation too, and the check runs before the lock-misuse checks, so changed code
blocks the run instead of failing it. Some operations record more than one
entry: a relative deadline (`Deadline::After`) and `sleep` journal a `now` first, `enqueue_child` journals the
child's id (`new_id`) before the `child` entry.

`now_ms`, `random_u64` and `new_id` are **local entries**: they are buffered in memory and written in the same
transaction as the next store write, and always before a step closure runs. A crash before that write discards
values nobody outside the process saw; a value that reached a step closure is always durable.

A step result is encoded, brought to its **stored form** (`limits::normalize_json`: the numbers PostgreSQL `JSONB`
rewrites, such as `1e18` or `-0.0`, are rewritten before they are stored), decoded again, and only then committed; the
decoded value is what the body gets, so live execution and replay see the same value on every store. A value that does
not decode back (a NaN) is recorded as the step failure `output_encode`. A new store must keep and return values in
that form and refuse values nested deeper than `limits::MAX_JSON_DEPTH`; the contract checks both.

An at-most-once closure runs only if `record_step_started` answers `Started`, which it does only in the call that
inserted the marker; `AlreadyStarted` means the closure may have run, and the entry is marked `indeterminate`.

### 2.2 Status machine of a run

```text
             enqueue                       claim (epoch+1)
  (none) ───────────────▶ queued ─────────────────────────────▶ running ──▶ completed | failed | cancelled
                            ▲  ▲                                 │   ▲
                            │  │ promise settled / lock handed    │   │ claim when due (timer, retry,
                            │  │ / timer or retry due (by store   │   │ deadline) or lease expired
                            │  │   clock, claim picks it up)      ▼   │ (reclaim_count+1)
                            │  └──────────────────────────────  waiting (timer | promise | lock | retry)
                            │ requeue / version registered again
                  version_missing, nondeterministic  (no due time; an operator or a new worker version acts)
```

- A parked (`waiting`) run holds no lease, no task and no memory in any worker.
- `running` with an expired lease is claimable again; the new claim increments the epoch, so every write the old
  worker still attempts is rejected.
- Terminal transitions run **finalize** in the same transaction: release held locks with hand-off, delete the run's
  lock waits, cancel its pending promises, mark `started` at-most-once entries `indeterminate`, settle the parent's
  `child:{name}` promise, request cancel of running `cancel_with_parent` children and finalize the other
  non-terminal ones `cancelled` in the same transaction (their lock waits go with them, so no key is handed to a
  cancelled child).

### 2.3 The worker loop

```text
 run(shutdown):  heartbeat → subscribe (listen BEFORE the first scan) → requeue version_missing
   loop:
     pass:  claim ≤ min(free slots, claim_batch)  →  spawn execute(run) per claim
            maintenance: sweep expired promises, mark version_missing (keys no live worker serves),
                         materialize cron ticks, retention (every retention_every_ms),
            then, also when one of these failed: heartbeat + requeue version_missing (every heartbeat_every_ms)
     if full batch or maintenance woke runs: pass again
     else wait for: hint | slot freed | min(next due time − store now, next heartbeat, poll_interval)
                    (next due time of a run or an enabled schedule, later than the start of the pass)
   shutdown: stop claiming → grace → fire cancel signals → release leases → stop_worker

 execute(run):
     cancel requested             → finish_cancelled (no replay)
     reclaim_count > max_reclaims → fail("reclaim_limit")
     load journal → build context → run body ‖ renewal task (every renew_every_ms; lease presumed
                                               lost at last success + lease_ms − renew_every_ms / 2)
     act on the recorded interrupt, else on the return value:
        Suspended → nothing   Cancelled → finish_cancelled   LeaseLost/Store → nothing (lease expiry decides)
        Blocked → block       Fatal → fail(code)             Ok → trailing check → complete or block
        Err(Failed) → fail    panic in body → fail("panic")
```

### 2.4 Two clocks

The **store clock** decides everything about safety: lease expiry, whether a timer or a retry is due, whether a
promise deadline passed. In `zaamin-pg` it is the database (`zaamin.now_ms()`), in `MemJournal` the clock you pass
in. The **worker clock** produces the values a workflow observes (`ctx.now_ms()`, the wake time of `sleep`, the base
of `Deadline::After`); those are journaled. Skew between them can shift when a timer fires, never who owns a run.

### 2.5 Fencing and the cancellation fence

Every worker write carries a `LeaseToken { run_id, worker_id, epoch, incarnation }`. The incarnation is a store-wide
number of the run row that never repeats, so a token of a run deleted by retention does not match a new run that
reuses its id. Inside the store's transaction, before writing anything, the store checks that the run is `running`
with that epoch, incarnation and worker and an unexpired lease by the store clock; otherwise it writes nothing and returns `LeaseLost`.
The store locks the run row first and reads its clock after that, and it checks the other arguments only after the
fence, so a stale worker always gets `LeaseLost`. The same check reads the cancel flag under the
same row lock. That is the **cancellation fence**: a parking operation (timer not due, promise pending, contended
lock, retry park) that finds the flag set commits its entry but does not park and returns `Cancelled`; the worker
then finalizes the run as cancelled. A `block` (determinism violation) that finds the flag finalizes the run
`cancelled` instead of parking it. `cancel_run` and parking lock the same row, so whichever commits second sees
the first: a run whose cancel was requested is never left parked, even on a promise without a deadline that nobody
will ever resolve. If its worker died, any worker claims the run whatever versions it registers, and the version
sweep never touches it.

## 3. Getting started

1. Add `zaamin-core` (and `zaamin-pg` for production) to your crate; in this workspace use `{ workspace = true }`
   and enable `zaamin-core/testkit` only under `[dev-dependencies]` (spec 00 R8).
2. Write a workflow: the [complete example](../../crates/zaamin-core/README.md#a-complete-example-on-memjournal) in
   the zaamin-core README defines one with a step, a promise, an at-most-once step and a timer and runs it on
   `MemJournal`. It is a doctest: `cargo test -p zaamin-core --doc` runs it.
3. Move to PostgreSQL: [zaamin-pg setup](../../crates/zaamin-pg/README.md#setup) (roles, `migrate`, the grant rule,
   `check_schema`, `PgJournal` + `PgWakeSignal`, `Worker::run`).
4. Test your workflows on `MemJournal` with `SimulatedClock` ([testing](../../crates/zaamin-core/README.md#testing)),
   and against PostgreSQL in the integration tier.

## 4. Code map (`crates/zaamin-core/src`)

| path | contents |
|---|---|
| `ids.rs`, `inject.rs`, `system.rs` | ids and newtypes; the injected traits; the only code allowed to read the OS clock and randomness (`#[allow(clippy::disallowed_methods)]` with a `// SYSTEM:` comment) |
| `canon.rs`, `limits.rs` | the canonical digest used for input hashes and identity checks (never hash serde output); name, key, nesting and payload limits, and the stored form of JSON values (`normalize_json`) |
| `state/` | pure decision functions shared by every store: `run_transition`, `decide_enqueue_identity`, `decide_resolve`, `decide_await`, `decide_acquire`, `decide_release`, entry-state transitions. Stores call these instead of re-deriving rules |
| `store.rs`, `wake.rs` | the `JournalStore` and `WakeSignal` traits with their record and outcome types; the doc comment of every method states its contract |
| `context/` | `WorkflowContext`: the replay cursor (`replay.rs`), the per-run runtime and signals (`runtime.rs`), every §5 operation (`mod.rs`); `test_support.rs` and `tests.rs` are the engine harness and tests |
| `worker/` | the loop and passes (`mod.rs`), one execution with renewal and the decision table (`execute.rs`), engine tests and the end-to-end exit scenarios (`tests_engine.rs`, `tests_scenarios.rs`) |
| `admin.rs` | `RunAdmin`, `PromiseResolver`, `StartOptions` |
| `cron.rs` | `ScheduleSpec`, `CronExpr` (croner on the wall clock, mapped through jiff with zaamin's DST rule), `plan_ticks` |
| `mem/` | `MemJournal` (every trait method under one mutex, so each is atomic like a transaction) and `MemWake` |
| `testkit/` | `SimulatedClock`, `SeqIdGen`, `SeqEntropy` (`clock.rs`); the contract (`contract/`, one file per case group, `assert_journal_contract!` in `contract/mod.rs`); `FaultyStore`, `CallLog`, `Gate` (`faulty.rs`); the crash simulator (`sim.rs`); the scripted test workflows of the worker scenarios (`workflows.rs`) |

`crates/zaamin-pg/src`: `journal/` (one file per area: `runs`, `steps`, `promises`, `locks`, `finalize`,
`schedules`, `maintenance`, shared fence and helpers in `common.rs`), `tx.rs` (one `READ COMMITTED` transaction, its
NOTIFYs and the deadlock/serialization retry loop), `rows.rs` (row decoding), `wake.rs` (the listener), `migrate.rs`
and `migrations/0001_init.sql`.

## 5. Writing a new store

A store is correct when it passes the contract. The path that `zaamin-pg` took:

1. Implement every `JournalStore` method. Reuse the decision functions in `zaamin_core::state` and the helpers
   `run_input_digest`, `cron::tick_idempotency_key`, `TickPlan::last_tick_ms`, `TickReport::not_fired`,
   `PromiseSettlement::{digest, stored_value, from_stored}`, the argument checks (`EnqueueRequest::validate`,
   `PromiseSettlement::validate`, `ScheduleSpec::validate_for`, after `normalized`), `NewEntry::{with_child_id,
   recorded_child}` and the `as_str` / `parse` of the enum columns, so the rules live in one place.
2. Make each method atomic (a transaction), fence every `LeaseToken` method before any write and before
   any argument check (read the store clock after the run row lock is granted), insert `locals` first
   (an identical existing row is fine, a different one is `JournalConflict`), and serialize resolve / park / cancel /
   hand-off on the run.
3. Give the store a test clock you can move (`zaamin-pg` swaps `zaamin.now_ms()` for a function reading
   `zaamin_test.fake_clock`), starting at `testkit::CONTRACT_START_MS`.
4. Implement `testkit::ContractEnv` and invoke `zaamin_core::assert_journal_contract!(create())`. The macro
   generates one test per case (about 170) in a module `journal_contract`.
5. Add the store-specific tests the contract cannot express (races on separate connections, crash of a real process,
   connection loss), modelled on `crates/zaamin-pg/tests/integration/pg/`.

## 6. Testing zaamin itself

| tier | command | what runs |
|---|---|---|
| fast | `cargo nextest run -p zaamin-core --lib` | unit tests; the contract on `MemJournal`; engine tests; the M1 exit scenarios (worker loop, hints dropped); 64 simulator cases |
| slow | `cargo nextest run -p zaamin-core --lib --profile slow` | 2,304 simulator cases (≤ 300 actions, 5 workers); the 10,000-run claim fairness simulation; the full 100,000-tick cron walk |
| integration | `DAROMADAR_IT_REQUIRED=1 cargo nextest run -p zaamin-pg --all-features --profile integration --test integration` | the contract on PostgreSQL; migrations and grants; races; lock-order stress; `kill -9` crash; LISTEN loss |
| doc | `cargo test -p zaamin-core --doc`, `cargo test -p zaamin-pg --doc` | the README examples |
| coverage | `cargo xtask coverage fast`, `cargo xtask coverage merged` | `zaamin-core` ≥ 95 % from the fast tier (Fast95); `zaamin-pg` ≥ its ratchet floor merged |

Where each spec 11 §3.3 exit criterion is tested is listed at the top of
`crates/zaamin-core/src/worker/tests_scenarios.rs`.

How to add a test:

- A rule every store must follow → a contract case in `src/testkit/contract/<group>.rs`, listed in
  `assert_journal_contract!`. It then runs on `MemJournal` and on PostgreSQL.
- Engine behaviour (replay, retries, the worker loop) → `context/tests.rs` or `worker/tests_engine.rs`, using the
  `Harness` of `context/test_support.rs` (`MemJournal` + `SimulatedClock`, `drive` to move time when everything
  waits, `Harness::flaky` for a `FaultyStore`-wrapped store).
- A new kind of operation or failure → teach the simulator: an `Op`, its expected output in `check_output`, and if
  needed an `Action`. Run the slow profile before you push.
- A concurrency property that the final tables cannot show (a stale write accepted in between, a key handed on out of
  order, a settlement overwritten) → `pg/history.rs` in zaamin-pg's integration tests: triggers record every change
  as it happens, and the checks replay them. For a fixed commit order, queue both calls on a row lock that a third
  connection holds (`in_commit_order` in `pg/races.rs`).
- Never sleep in fast tests: move a `SimulatedClock`. A fast test must stay under 100 ms (`cargo xtask
  test-budget`); bigger work goes into a module named `slow`.

The simulator is also the quickest way to check a risky engine change: break something on purpose (skip the fence
in `MemJournal`, ignore a committed step in replay) and the fast proptests fail within seconds with a minimal case.

## 7. Operating zaamin on PostgreSQL

- **Migrations:** run `zaamin_pg::migrate` as the owner role at deploy time (or let the embedding application's
  orchestrator do it), then apply the grant rule; at start-up the app compares `check_schema` with
  `EXPECTED_VERSION` and refuses to run against a newer or older schema.
- **Rolling out a new workflow version:** register the new version next to the old one (`Registry::register` both;
  `set_current` or the highest version is used for new runs). Remove the old version only when
  `RunAdmin::count_runs_by_version` shows no live run of it. A run parks `version_missing` only when no live worker
  (not stopped, heartbeat younger than three heartbeat periods) has its version, and resumes automatically when a
  worker that has the version starts or, if it is already running, at its next heartbeat period. Versions are
  1..=`i32::MAX`.
- **Runs that need a person:** `nondeterministic` (the code changed incompatibly: fix it or start a new version,
  then `requeue`, or cancel) and `version_missing`. Both keep their locks.
- **Restart after a crash:** call `Worker::take_over_leases` with the ids of your previous workers on this host
  (from `zaamin.workers`, `stopped_at_ms IS NULL`) once you hold your single-instance lock, so their runs do not wait
  for lease expiry.
- **Retention:** terminal runs are deleted after `retention_ms` (default 30 days), which is also how long a
  `run_id` or `idempotency_key` deduplicates. Copy anything you need to keep into your own tables when a run ends.

## 8. Design decisions worth knowing

- Named promises instead of opaque "awakeable" ids: a promise can be resolved before the workflow even reaches it,
  and resolvers address `(run_id, name)` (authentication is the application's job).
- Leases with epochs and the database clock (fencing) instead of trusting workers; `next_wake_at_ms` doubles as the
  lease expiry so one index serves claims and reclaims.
- Locks belong to runs and must be taken in ascending key order; a run may wait for a key while holding lower keys,
  but it may never sleep or await a promise while holding any.
- Retry jitter is derived from `SHA-256(run, seq, attempt)`, so backoffs are reproducible without journaling
  randomness.
- Determinism violations park the run instead of failing it, so a code fix can save it.
- The full list, with reasons, is "Decisions taken in this spec" at the end of spec 01.

## 9. Pitfalls and how to spot them

| symptom | likely cause | fix |
|---|---|---|
| run parks `nondeterministic` after a deploy | the body's operations changed (order, names, kinds or step inputs) for an existing version | restore the old code as version N, ship the new code as N+1, `requeue` |
| a step's side effect happened twice | steps are at-least-once before commit (crash between effect and commit) | make the callee deduplicate on `StepCtx::idempotency_key`, or use `step_at_most_once` |
| `Fatal(LockHeldAcrossSuspend)` | `sleep` / `await_promise` while holding a lock | unlock before suspending; locks are for short critical sections around steps |
| `Fatal(LockOrderViolation)` | keys taken out of ascending order | sort keys before locking |
| run never resumes after `resolve` | the promise name differs (names are exact) or the run is waiting on another promise | `RunAdmin::journal` shows the awaited name; `PromiseResolver::get` shows the stored state |
| a run "hangs" in `running` | its worker died; the lease has not expired yet | wait `lease_ms`, or `take_over_leases` at start-up |
| run failed with `reclaim_limit` | the body keeps killing its worker (OOM, abort) | fix the crash; the counter stops a crash loop |
| run failed with `promise_decode` | a resolver sent a value that does not decode into the awaited type | use typed `PromiseResolver::resolve::<T>` with the same `T` |
| clippy rejects `SystemTime::now` in a body | non-journaled time | use `ctx.now_ms()` |

## 10. Where to read next

- [zaamin-core README](../../crates/zaamin-core/README.md): API guide, configuration, testing your own store.
- [zaamin-pg README](../../crates/zaamin-pg/README.md): PostgreSQL setup, schema, operations queries, test tier.
- [spec 01](../../specs/01-ZAAMIN-DURABLE-ENGINE.md): the normative definition, including the SQL of every
  transaction.
- [spec 11 §3.3, §5–§7](../../specs/11-BUILD-PLAN-AND-QUALITY-GATES.md): the M1 exit criteria, test tiers and gates.
