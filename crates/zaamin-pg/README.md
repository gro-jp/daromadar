# zaamin-pg

The PostgreSQL store for [zaamin](../zaamin-core/README.md), the durable-execution engine. `PgJournal` implements
`zaamin_core::JournalStore` in the database schema `zaamin`; `PgWakeSignal` implements `zaamin_core::WakeSignal`
with `LISTEN`/`NOTIFY` on a dedicated connection; `migrate` and `check_schema` own the schema's migrations and its
`zaamin._migrations` table. Everything about workflows (how to write them, the guarantees, the worker) is in the
[zaamin-core README](../zaamin-core/README.md); this page covers what PostgreSQL adds.

- **Status:** implemented (milestone M1, [spec 11 §3.3](../../specs/11-BUILD-PLAN-AND-QUALITY-GATES.md)). Passes the
  full `assert_journal_contract!` suite on PostgreSQL 16 and 18. Pre-1.0.
- **Defined by:** [spec 01 §10](../../specs/01-ZAAMIN-DURABLE-ENGINE.md#10-zaamin-pg).
- **Requires:** PostgreSQL ≥ 16. **Licence:** MIT OR Apache-2.0. **MSRV:** Rust 1.94.
- **Dependencies:** `zaamin-core`, `sqlx` 0.9 (`runtime-tokio`, `postgres`, `uuid`, `json`, rustls with ring and
  native roots), `tokio`, `tracing`. No compile-time query macros: every statement is a runtime query with binds.

## What PostgreSQL gives you

- **Durability:** the guarantees G1–G11 of zaamin-core hold across process crashes, machine reboots and deploys.
- **The database clock decides.** Leases and due times are compared with `zaamin.now_ms()` (`clock_timestamp()`
  in ms) inside each transaction, never with a worker's clock, so a slow or skewed worker cannot extend its lease.
  The clock is read after the run row is locked, in a later statement, so a write or renewal that waited for the row
  past the lease expiry is refused.
- **`READ COMMITTED`, always.** Every journal transaction starts with `BEGIN ISOLATION LEVEL READ COMMITTED`,
  whatever `default_transaction_isolation` is for your server, database, role or pool.
- **Fenced writes.** Every worker write locks the run row (`SELECT … FOR UPDATE`) and checks status, lease epoch,
  the row's incarnation (from the sequence `zaamin.run_incarnation`, so a run id reused after retention is a new
  row to the fence), worker id and expiry before writing; a stale writer gets `LeaseLost` (before any
  other argument is checked) and changes nothing. The same row lock
  serializes promise resolution, lock hand-off, cancellation and parking, which is what makes wake-ups impossible to
  lose.
- **Claims with `FOR UPDATE SKIP LOCKED`**, ordered by priority, due time and run id, in one short transaction.
- **Wake hints by `NOTIFY zaamin_wake`** inside the transactions that make a run claimable; a hint is delivered only
  after commit. Hints are hints: workers also poll, and a lost listener connection is reported as a gap after which
  the worker rescans.
- **Retries of deadlocks and serialization failures** (SQLSTATE `40P01`, `40001`) up to 5 times with 10–160 ms
  backoff. Other errors become `ZaaminError::Store`; an error during `COMMIT` is ambiguous, so the worker abandons
  the run in memory and lets lease expiry and replay find out what happened.

## Setup

### 1. Roles and database

zaamin-pg creates no roles and issues no grants. Use two roles: an **owner** that runs migrations (DDL) and an
**app** role for the workers (DML only). For example, as a superuser:

```sql
CREATE ROLE myapp_owner LOGIN PASSWORD '…';
CREATE ROLE myapp_app   LOGIN PASSWORD '…';
CREATE DATABASE myapp OWNER myapp_owner;
```

### 2. Migrate (as the owner), then grant (as the owner)

`migrate` takes one connection from the owner pool, holds the advisory lock
`hashtextextended('zaamin._migrations', 0)` for the whole pass, creates schema `zaamin` and `zaamin._migrations` if
needed, refuses to touch a database that is ahead of the binary (`DatabaseAhead`), whose applied files changed
(`ChecksumMismatch`) or that has a hole in its history (`Gap`), and applies each missing file in its own
transaction. Running it twice applies nothing the second time. Its connection is closed afterwards and never returns
to the pool, so cancelling the `migrate` future releases the lock. After every migration pass apply this grant rule
(it is idempotent; objects created by later migrations get their grants on the next pass):

```sql
GRANT USAGE ON SCHEMA zaamin TO myapp_app;
GRANT SELECT, INSERT, UPDATE, DELETE ON ALL TABLES IN SCHEMA zaamin TO myapp_app;
GRANT USAGE, SELECT ON ALL SEQUENCES IN SCHEMA zaamin TO myapp_app;
REVOKE INSERT, UPDATE, DELETE ON zaamin._migrations FROM myapp_app;
```

The app role can read `zaamin._migrations` (for `check_schema`) but not write it, and cannot run DDL in the schema.
The functions `zaamin.now_ms()` and `zaamin.key_hash(text)` keep PostgreSQL's default `EXECUTE` for `PUBLIC`.

### 3. Run workers (as the app role)

The example below migrates, checks the schema version, starts a run and runs a worker until it is stopped. It is
compiled by `cargo test --doc` but not run there (it needs a server); the integration tier runs the same code paths.

```rust,no_run
use std::sync::Arc;

use serde_json::{Value, json};
use sqlx::postgres::PgPoolOptions;
use zaamin_core::system::{OsEntropy, SystemClock, TokioSleeper, UuidV7Gen};
use zaamin_core::{
    AttemptError, CancelSignal, Deadline, Registry, RunAdmin, Settlement, StartOptions, StepOptions, Worker,
    WorkerConfig, WorkerId, Workflow, WorkflowContext, WorkflowError,
};
use zaamin_pg::{EXPECTED_VERSION, PgJournal, PgWakeSignal, check_schema, migrate};

/// Waits for an approval, then does the work in a step.
struct Approve;

#[async_trait::async_trait]
impl Workflow for Approve {
    type Input = Value;
    type Output = Value;
    const NAME: &'static str = "approve";
    const VERSION: u32 = 1;

    async fn run(&self, ctx: &mut WorkflowContext, input: Value) -> Result<Value, WorkflowError> {
        let Settlement::Resolved(true) = ctx.await_promise::<bool>("approval", Deadline::None).await? else {
            return Ok(json!("declined"));
        };
        let done = ctx
            .step("work", &input, StepOptions::default(), |_s| async { Ok::<_, AttemptError>(json!("done")) })
            .await?;
        Ok(done.unwrap_or_else(|f| json!({ "failed": f.code })))
    }
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    // Owner: migrate (then apply the grant rule above, as the owner, after every migration pass).
    let owner = PgPoolOptions::new().max_connections(1).connect("postgres://myapp_owner:…@127.0.0.1/myapp").await?;
    let report = migrate(&owner).await?;
    println!("applied {:?}, already {:?}", report.applied, report.already);
    owner.close().await;

    // App role: refuse to run against a schema of another version.
    let pool = PgPoolOptions::new().max_connections(16).connect("postgres://myapp_app:…@127.0.0.1/myapp").await?;
    let status = check_schema(&pool).await?;
    if status.db_version != EXPECTED_VERSION {
        return Err(format!("zaamin schema {} but this binary needs {EXPECTED_VERSION}", status.db_version).into());
    }

    let store = Arc::new(PgJournal::new(pool.clone(), Arc::new(UuidV7Gen)));
    let wake = Arc::new(PgWakeSignal::from_pool(&pool)); // its own connection, outside the pool
    let mut registry = Registry::new();
    registry.register(Approve)?;
    let registry = Arc::new(registry);

    let admin = RunAdmin::new(store.clone(), registry.clone(), Some(wake.clone()));
    let run = admin
        .start::<Approve>(&json!({ "ticket": 7 }), StartOptions {
            idempotency_key: Some("ticket:7".into()), // starting twice returns the same run
            ..StartOptions::default()
        })
        .await?
        .run_id();
    println!("started {run}");

    let config = WorkerConfig::new(WorkerId::new(format!("myhost-{}", std::process::id()))?, "myhost", std::process::id());
    let worker = Arc::new(Worker::new(
        store,
        wake,
        registry,
        Arc::new(SystemClock),
        Arc::new(UuidV7Gen),
        Arc::new(OsEntropy),
        Arc::new(TokioSleeper),
        config,
    )?);
    let (stop, shutdown) = CancelSignal::pair();
    let loop_task = tokio::spawn({
        let worker = Arc::clone(&worker);
        async move { worker.run(shutdown).await }
    });
    // … elsewhere, an authenticated handler resolves the approval:
    // PromiseResolver::new(store, Some(wake)).resolve(&run, "approval", &true, "console:alice").await?;
    // … and on SIGTERM:
    stop.fire();
    loop_task.await??;
    Ok(())
}
```

The pool's `search_path` does not matter: every statement uses schema-qualified names (the integration tests run
with `search_path = ''`).

## Configuration

zaamin-pg itself has nothing to configure beyond the pool you pass in and the payload limit. The worker settings are `WorkerConfig`
([zaamin-core README](../zaamin-core/README.md#configuration)). Things to size:

| what | guidance |
|---|---|
| pool size | at least `max_concurrent_runs + 2` connections: each executing run holds a connection only while one of its statements runs, plus the claim and maintenance passes |
| listener | `PgWakeSignal` opens **one extra connection** outside the pool (`application_name = zaamin-listener` unless your options set one) that executes nothing but `LISTEN zaamin_wake` |
| out-of-band wake | `PgJournal::with_publisher(signal)` makes the store also call `signal.publish` after commits (for example a Valkey signal); PostgreSQL stays authoritative |
| payload limit | `PgJournal::with_payload_max(bytes)` sets the limit for run and schedule inputs, promise values and rejections, and run outputs, measured in stored form (default 1 MiB); pass the worker's `payload_max_bytes` |
| `lease_ms` | longer than any pause you expect in a worker (GC, swap, a laptop lid); renewals keep it alive |
| retention | `WorkerConfig::retention_ms` deletes terminal runs (steps, promises and waiters cascade; children are detached) |

## Schema overview

| object | contents |
|---|---|
| `zaamin.runs` | one row per run: status and wait kind, input and output JSONB, lease (epoch, incarnation, worker, expiry), `next_wake_at_ms` (due time, lease expiry or deadline), counters, cancel flag, parent and schedule links |
| `zaamin.steps` | the journal: `(run_id, seq)`, kind, name, input hash, state, output, failure, retry and wake times, writer epoch |
| `zaamin.promises` | `(run_id, name)`, state, value, value digest, deadline, `settled_by` (`zaamin:deadline`, `zaamin:terminal`, `zaamin:child` or the resolver's label) |
| `zaamin.locks`, `zaamin.lock_waiters` | key holders and FIFO waiters (`lock_waiter_order` sequence) |
| `zaamin.schedules` | cron schedules with `next_tick_ms`, `last_tick_ms`, `skipped_ticks`; a row that cannot be read does not fire, is logged once (`cron_schedule_unreadable`) and is listed with the names of the bad fields |
| `zaamin.workers` | heartbeats (`host`, `pid`, registered keys, `stopped_at_ms`); the version sweep reads the registered keys of live rows |
| `zaamin.timers` | a view: the timer entries of `zaamin.steps` with their run status |
| `zaamin._migrations` | `(version, name, checksum, applied_at_ms)` |

Useful queries for an operator (read-only):

```sql
SELECT status, wait_kind, count(*) FROM zaamin.runs GROUP BY 1, 2;            -- what is going on
SELECT run_id, workflow_name, block_detail FROM zaamin.runs
 WHERE status IN ('nondeterministic', 'version_missing');                       -- runs that need a person
SELECT seq, kind, name, state, attempt, failure FROM zaamin.steps
 WHERE run_id = '…' ORDER BY seq;                                               -- one run's journal
SELECT lock_key, holder_run_id FROM zaamin.locks;                                -- who holds what
```

Numbers in `JSONB` columns are in the form PostgreSQL gives back (`limits::normalize_json` in zaamin-core), so a
replay reads exactly the value the first execution saw. A run whose input or labels cannot be decoded, which only a
direct SQL write can cause, is failed with `input_decode` when it is claimed; it does not hold up other runs.

Change rows only through the API (`RunAdmin`, `PromiseResolver`): the invariants live in the transactions.

## Testing

### Your workflows against PostgreSQL

Point the integration tier at a server (spec 11 §5.3). Locally the variables can live in `.config/it.env`
(git-ignored):

```bash
# a role that can CREATE DATABASE; `cargo xtask it-setup` creates the daromadar_owner / daromadar_app test roles
echo 'DAROMADAR_IT_PG_URL=postgres://postgres@127.0.0.1:5432/postgres' > .config/it.env
cargo xtask it-setup
set -a; . .config/it.env; set +a
DAROMADAR_IT_REQUIRED=1 cargo nextest run -p zaamin-pg --all-features --profile integration --test integration
cargo xtask it-clean        # drops leftover it_zaamin_pg_<pid>_<n> databases
```

`ZAAMIN_IT_*` names (`…_PG_URL`, `…_PG_APP_URL`, `…_REQUIRED`, `…_KEEP`) take precedence over the `DAROMADAR_IT_*`
names; `DAROMADAR_IT_PG_APP_URL` is not used when `ZAAMIN_IT_PG_URL` names another server. With no URL set the tests
print `SKIP pg: … unset` and pass; with `…_REQUIRED=1` a missing URL fails them.

The harness (`tests/support/mod.rs`, the reference copied by other adapters) gives every test its own database
`it_zaamin_pg_<pid>_<n>` owned by `daromadar_owner`, migrates it, applies the grant rule for `daromadar_app`, connects
the store as the app role with `search_path = ''`, and replaces `zaamin.now_ms()` with a function that reads
`zaamin_test.fake_clock`, so time-dependent cases are deterministic.

What the integration tier covers:

- `assert_journal_contract!` against `PgJournal` (every contract case, including the full worker scenarios);
- migrations (fresh database, idempotent re-run, checksum mismatch, gap, database ahead, concurrent `migrate`,
  nesting inside an outer advisory lock, an aborted `migrate`, `check_schema` as the app role) and the grant rule;
- a write and a renewal that wait for the run row across the lease expiry, and the lock hand-off with sessions that
  default to `REPEATABLE READ`;
- the number form of zaamin-core against the server's `JSONB`, and a claim batch with an unreadable row;
- races on separate connections: concurrent claims have exactly one owner; concurrent cron materializers create
  one run per tick; schedules whose rows are locked do not hold up the others; a resolve racing the deadline sweep
  gives one terminal settlement, before and after the deadline; a cancel racing a promise, timer, lock or retry park
  ends `cancelled` in both commit orders (forced with a row lock held by a third connection);
- a lock-order stress test (8 tasks × 1,500 operations on 4 keys, with cancelled waiters, takeovers and contended
  promises) whose writes are checked from a history that triggers record as they happen (`pg/history.rs`), and a
  1,000-run claim fairness check;
- `kill -9` of a helper worker process inside a step: a second worker completes the run and the committed step is
  not re-run;
- LISTEN/NOTIFY: hints only after commit, a gap after the listener's connection is killed, a wake whose NOTIFY was
  lost while the listener was down still runs after the reconnect's rescan, and a worker with no notifications at
  all keeps runs moving by polling.

### Your own store

To check another back end, implement `zaamin_core::testkit::ContractEnv` for it and invoke
`zaamin_core::assert_journal_contract!` (see the [zaamin-core README](../zaamin-core/README.md#your-own-store-the-contract-macro));
`tests/integration/pg/contract.rs` is a complete example.

## Limitations

- PostgreSQL ≥ 16 only; one schema (`zaamin`) per database. There is no multi-tenant column: namespace keys, lock
  keys and schedule names yourself.
- `NOTIFY` payloads are diagnostic (the run id); a full notification queue makes `NOTIFY` fail at commit, which
  surfaces as a store error and a retry by lease expiry.
- `LISTEN` belongs to one server session, so the listener needs a connection that keeps its session: do not route
  it through a pooler that hands server sessions to other clients between transactions.
- No compile-time checked queries; the integration tier is what keeps the SQL honest.

## Working on this crate

Read [spec 01](../../specs/01-ZAAMIN-DURABLE-ENGINE.md) completely first (§10 is this crate), then
[CLAUDE.md](../../CLAUDE.md), [CONTRIBUTING.md](../../CONTRIBUTING.md) and the developer guide chapter
[zaamin](../../docs/developer-guide/zaamin.md). Unit tests: `cargo nextest run -p zaamin-pg --lib`; integration
tier as above; merged coverage: `cargo xtask coverage merged` (the crate's ratchet floor is in
`xtask/coverage-ratchet.toml`).
