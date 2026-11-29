# 01 — `zaamin`: Standalone Pure-Rust Durable Execution Engine

`zaamin` (ضامن — Guarantor) is a standalone `MIT OR Apache-2.0` durable execution engine providing Restate/Temporal-grade semantics in ~900 lines of safe Rust with **zero external BSL orchestrator**.

---

## 1. Core Guarantees

1. **Deterministic Step Memoization (`ctx.step`):** Every side-effecting step is uniquely keyed by `(run_id, step_seq, step_name)`. If a worker crashes mid-run and another worker claims the run, previously committed steps replay instantly from the journal without re-executing Playwright clicks or re-burning LLM tokens.
2. **Non-Determinism Detection:** On replay, if recorded `step_name` at `step_seq` differs from the code's requested `step_name`, `zaamin` immediately aborts with `ZaaminError::DeterminismViolation { step_seq, expected, actual }`.
3. **Zero-Compute Human-Approval Promises (`Awakeable`):** When `ctx.awakeable::<ApprovalVerdict>("policy_gate")` is awaited and unresolved, `zaamin` writes a pending promise row, transitions the run to `SuspendedAwakeable`, releases the worker lease, and drops the Rust future (**0 bytes RAM / 0% CPU** while waiting minutes or days). Resolving the awakeable transitions the run back to `Queued` and publishes a Valkey wake notification (`zaamin:wake`) so a worker resumes execution in `<2ms`.
4. **Durable Timers & Cron Schedules:** `ctx.sleep_until(epoch_ms)` suspends execution cleanly (used for `claude` / `codex` 5-hour subscription rate-limit cooldowns and scheduled agent follow-ups). Built-in cron scheduler materializes idempotent `workflow_runs` using deterministic `(schedule_id, tick_epoch_ms)` idempotency keys.
5. **Single-Writer Virtual-Object Locks (`KeyedLock`):** Prevents concurrent workflow runs from mutating the same `browser_profile:github` or `cli_slot:claude_primary` simultaneously; contending runs park cleanly in `WaitingLock` state without busy-polling.

---

## 2. Public Rust API (`crates/zaamin-core`)

```rust
#![forbid(unsafe_code)]

use serde::{de::DeserializeOwned, Serialize};
use std::future::Future;

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct RunId(pub uuid::Uuid);

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct AwakeableId(pub String); // Format: "awk_<run_id>_<step_seq>_<hmac_tag>"

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum RunStatus {
    Queued,
    Running,
    SuspendedAwakeable,
    SuspendedTimer,
    WaitingLock,
    Completed,
    FailedTerminal,
    Cancelled,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RetryPolicy {
    pub max_attempts: u32,
    pub initial_backoff_ms: u64,
    pub max_backoff_ms: u64,
    pub multiplier_x100: u32, // e.g., 200 = 2.0x (integer math for determinism)
}

#[async_trait::async_trait]
pub trait JournalStore: Send + Sync + 'static {
    async fn enqueue_run(&self, spec: EnqueueSpec) -> Result<RunId, ZaaminError>;
    async fn claim_next_run(&self, worker_id: &str, lease_ms: u64, now_ms: i64) -> Result<Option<ClaimedRun>, ZaaminError>;
    async fn renew_lease(&self, run_id: &RunId, worker_id: &str, lease_ms: u64, now_ms: i64) -> Result<(), ZaaminError>;
    async fn load_steps(&self, run_id: &RunId) -> Result<Vec<JournalEntry>, ZaaminError>;
    async fn record_step(&self, entry: JournalEntry) -> Result<(), ZaaminError>;
    async fn create_awakeable(&self, run_id: &RunId, step_seq: u32, id: &AwakeableId, timeout_at_ms: Option<i64>) -> Result<AwakeableState, ZaaminError>;
    async fn resolve_awakeable(&self, id: &AwakeableId, payload_json: serde_json::Value, now_ms: i64) -> Result<RunId, ZaaminError>;
    async fn reject_awakeable(&self, id: &AwakeableId, reason: &str, now_ms: i64) -> Result<RunId, ZaaminError>;
    async fn suspend_until(&self, run_id: &RunId, step_seq: u32, wake_at_ms: i64) -> Result<(), ZaaminError>;
    async fn acquire_object_lock(&self, run_id: &RunId, lock_key: &str, now_ms: i64) -> Result<bool, ZaaminError>;
    async fn complete_run(&self, run_id: &RunId, output_json: serde_json::Value, now_ms: i64) -> Result<(), ZaaminError>;
    async fn fail_run(&self, run_id: &RunId, error: &str, retry_at_ms: Option<i64>, now_ms: i64) -> Result<(), ZaaminError>;
}

#[async_trait::async_trait]
pub trait WakeSignal: Send + Sync + 'static {
    async fn notify_ready(&self, run_id: &RunId) -> Result<(), ZaaminError>;
    async fn wait_for_ready(&self, max_wait_ms: u64) -> Result<(), ZaaminError>;
}
```

### `WorkflowContext` Ergonomics
Inside any registered workflow handler, when `ctx.awakeable` or `ctx.sleep_until` finds an unresolved state, it returns `Err(ZaaminControl::Suspend(SuspendReason))`, which the worker catches cleanly to park the run without treating suspension as an error:

```rust
impl WorkflowContext {
    pub async fn step<T, F, Fut>(&mut self, name: &'static str, f: F) -> Result<T, ZaaminControl>
    where
        T: Serialize + DeserializeOwned,
        F: FnOnce() -> Fut,
        Fut: Future<Output = Result<T, StepError>>;

    pub async fn awakeable<T: DeserializeOwned>(
        &mut self,
        name: &'static str,
        timeout_ms: Option<u64>,
    ) -> Result<(AwakeableId, T), ZaaminControl>;

    pub async fn sleep_ms(&mut self, name: &'static str, duration_ms: u64) -> Result<(), ZaaminControl>;

    pub async fn with_lock(&mut self, lock_key: &str) -> Result<LockGuard, ZaaminControl>;
}
```

---

## 3. PostgreSQL Schema (`migrations/postgres/0001_zaamin_durable.sql`)

```sql
CREATE TABLE zaamin_runs (
    run_id              UUID PRIMARY KEY,
    workspace_id        UUID NOT NULL,
    workflow_name       TEXT NOT NULL,
    idempotency_key     TEXT NOT NULL,
    status              TEXT NOT NULL CHECK (status IN (
                            'Queued','Running','SuspendedAwakeable','SuspendedTimer',
                            'WaitingLock','Completed','FailedTerminal','Cancelled'
                        )),
    priority            SMALLINT NOT NULL DEFAULT 0,
    input_json          JSONB NOT NULL,
    output_json         JSONB,
    last_error          TEXT,
    attempt             INTEGER NOT NULL DEFAULT 0,
    max_attempts        INTEGER NOT NULL DEFAULT 5,
    next_poll_at_ms     BIGINT NOT NULL,
    lease_owner         TEXT,
    lease_expires_at_ms BIGINT,
    trace_id            TEXT NOT NULL,
    created_at_ms       BIGINT NOT NULL,
    updated_at_ms       BIGINT NOT NULL,
    UNIQUE (workspace_id, idempotency_key)
);

CREATE INDEX idx_zaamin_runs_claim
    ON zaamin_runs (priority DESC, next_poll_at_ms ASC)
    WHERE status IN ('Queued', 'Running', 'SuspendedTimer');

CREATE TABLE zaamin_steps (
    run_id          UUID NOT NULL REFERENCES zaamin_runs(run_id) ON DELETE CASCADE,
    step_seq        INTEGER NOT NULL,
    step_name       TEXT NOT NULL,
    outcome         TEXT NOT NULL CHECK (outcome IN ('Ok', 'TerminalErr')),
    payload_json    JSONB NOT NULL,
    duration_ms     BIGINT NOT NULL,
    recorded_at_ms  BIGINT NOT NULL,
    PRIMARY KEY (run_id, step_seq)
);

CREATE TABLE zaamin_awakeables (
    awakeable_id    TEXT PRIMARY KEY,
    run_id          UUID NOT NULL REFERENCES zaamin_runs(run_id) ON DELETE CASCADE,
    step_seq        INTEGER NOT NULL,
    status          TEXT NOT NULL CHECK (status IN ('Pending', 'Resolved', 'Rejected', 'TimedOut')),
    payload_json    JSONB,
    error_reason    TEXT,
    timeout_at_ms   BIGINT,
    created_at_ms   BIGINT NOT NULL,
    resolved_at_ms  BIGINT,
    UNIQUE (run_id, step_seq)
);

CREATE TABLE zaamin_object_locks (
    lock_key        TEXT PRIMARY KEY,
    holder_run_id   UUID NOT NULL REFERENCES zaamin_runs(run_id) ON DELETE CASCADE,
    acquired_at_ms  BIGINT NOT NULL
);

CREATE TABLE zaamin_lock_waiters (
    lock_key        TEXT NOT NULL,
    waiter_run_id   UUID NOT NULL REFERENCES zaamin_runs(run_id) ON DELETE CASCADE,
    enqueued_at_ms  BIGINT NOT NULL,
    PRIMARY KEY (lock_key, waiter_run_id)
);

CREATE TABLE zaamin_cron_schedules (
    schedule_id     UUID PRIMARY KEY,
    workspace_id    UUID NOT NULL,
    name            TEXT NOT NULL,
    cron_expr       TEXT NOT NULL,
    timezone        TEXT NOT NULL DEFAULT 'UTC',
    workflow_name   TEXT NOT NULL,
    payload_json    JSONB NOT NULL,
    enabled         BOOLEAN NOT NULL DEFAULT TRUE,
    last_tick_ms    BIGINT,
    next_tick_ms    BIGINT NOT NULL,
    UNIQUE (workspace_id, name)
);
```

### Worker Claim Query (`zaamin-pg`)
Claims queued runs, expired worker leases (crashed pods), and matured timers in a single lock-free `SKIP LOCKED` round-trip:
```sql
UPDATE zaamin_runs
SET status = 'Running',
    lease_owner = $1,
    lease_expires_at_ms = $2 + $3,
    attempt = CASE WHEN status = 'Running' THEN attempt + 1 ELSE attempt END,
    updated_at_ms = $2
WHERE run_id = (
    SELECT run_id FROM zaamin_runs
    WHERE (
        (status = 'Queued' AND next_poll_at_ms <= $2)
        OR (status = 'SuspendedTimer' AND next_poll_at_ms <= $2)
        OR (status = 'Running' AND lease_expires_at_ms <= $2)
    )
    ORDER BY priority DESC, next_poll_at_ms ASC
    FOR UPDATE SKIP LOCKED
    LIMIT 1
)
RETURNING *;
```

---

## 4. Unit & Property Test Requirements (95%+ Coverage)

1. **`MemJournal` in `zaamin-core`:** Full in-memory implementation of `JournalStore` + `WakeSignal`.
2. **`assert_journal_contract!` Macro:** Verifies idempotent enqueue, exactly-once step memoization across 10 simulated worker crashes (`SIGKILL` between every step), non-determinism detection when step order mutates, awakeable resolution/rejection/timeout, and FIFO fairness on `KeyedLock` release.
3. **`proptest` Crash-Fuzzer:** Generates random sequences of `[StepOk, StepTransientErr, Sleep, Awakeable, CrashLeaseExpire, ConcurrentLockContention]` across 4 simulated workers with `SimulatedClock` and proves that every side-effect counter increments **at most once** per committed step.
