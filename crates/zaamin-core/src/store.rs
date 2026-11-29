//! The `JournalStore` trait and its record types (spec 01 §8).
//!
//! `MemJournal` (this crate) and `PgJournal` (`zaamin-pg`) implement the trait; both must pass
//! `assert_journal_contract!` (spec 01 §13.2). The decisions inside each method are the pure functions of
//! [`crate::state`], so the two stores agree.
//!
//! Rules for every implementation (spec 01 §8):
//! - **Run identity at `enqueue` / `enqueue_child`**: [`crate::state::decide_enqueue_identity`] over the run with
//!   `run_id = req.run_id` and the run with `idempotency_key = req.idempotency_key`, evaluated atomically with the
//!   insert; `input_digest = canon::digest("run_input", workflow.name, input)` ([`run_input_digest`]); the
//!   workflow version is not compared; a nil `run_id` is `ZaaminError::InvalidRunId`. The dedupe window is the
//!   retention period.
//! - **Fencing**: every method taking a [`LeaseToken`] verifies, inside its transaction and before any write, that
//!   the run row has `status = running`, `lease_epoch = lease.epoch`, `lease_worker_id = lease.worker_id` and
//!   `lease_expires_at_ms > store now`; otherwise it writes nothing and returns
//!   `LeaseLost { reason: EpochMismatch | Expired | NotRunning }`. The same check reads whether a cancel was
//!   requested; the parking methods and `record_step_started` apply the cancellation fence of spec 01 §5.6 with it.
//! - **Locals**: `locals` (buffered `now` / `random` / `new_id` entries) are inserted in the same transaction before
//!   the main write. A conflicting existing row at the same seq is `JournalConflict` unless identical
//!   ([`NewEntry::matches`]: idempotent retry after an ambiguous commit).
//! - **Suspending with locks**: `promise_await` and `park_timer` on a run that holds locks are
//!   `LockHeldAcrossSuspend`. A contended `lock_acquire` parks the run while it keeps the (lower) keys it holds;
//!   the context's lock-order rule (spec 01 §5.5) rules out deadlocks between such waiters.
//! - **Errors**: transient backend errors are `ZaaminError::Store(StoreError { transient: true, .. })`. An error
//!   during COMMIT is ambiguous: the worker abandons the run in memory and lets lease expiry and replay establish
//!   the truth.
//! - **Clock**: lease expiry and due-ness use the store's clock (`zaamin.now_ms()` / `MemJournal`'s `Clock`).

use serde::{Deserialize, Serialize};

use crate::canon;
use crate::cron::{ScheduleRecord, ScheduleSpec, TickReport};
use crate::error::ZaaminError;
use crate::ids::{LeaseToken, RunId, ScheduleId, WorkerId, WorkflowKey};
use crate::interrupt::{BlockReason, EntryFingerprint};
use crate::promise::{PromiseSettlement, Rejection};
use crate::state::{EntryKind, EntryState, PromiseState, RunStatus, WaitKind};
use crate::step::StepFailure;
use crate::workflow::RunFailure;

/// `canon::digest("run_input", workflow_name, input)`: the `input_digest` compared by the identity rules.
#[must_use]
pub fn run_input_digest(workflow_name: &str, input: &serde_json::Value) -> [u8; 32] {
    canon::digest("run_input", workflow_name, input)
}

/// A request to create a run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EnqueueRequest {
    /// (name, version) to run under.
    pub workflow: WorkflowKey,
    /// Run input.
    pub input: serde_json::Value,
    /// Caller-chosen id; `None` = the store's injected `IdGen` picks one.
    pub run_id: Option<RunId>,
    /// At most 256 bytes; unique across the store.
    pub idempotency_key: Option<String>,
    /// Claim priority (higher first).
    pub priority: i16,
    /// Not claimable before this time.
    pub not_before_ms: Option<i64>,
    /// Free-form labels of the embedding application.
    pub labels: serde_json::Value,
    /// Set only by `enqueue_child`.
    pub parent: Option<ParentLink>,
    /// Set only by cron materialization.
    pub schedule: Option<ScheduledTick>,
}

/// Link from a child run to its parent's promise.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct ParentLink {
    /// The parent run.
    pub parent_run_id: RunId,
    /// The parent's promise settled at the child's terminal transition (`child:{name}`).
    pub promise_name: String,
    /// Request cancel of the child when the parent becomes terminal.
    pub cancel_with_parent: bool,
}

/// The cron tick that created a run.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct ScheduledTick {
    /// The schedule.
    pub schedule_id: ScheduleId,
    /// The tick time (`scheduled_for_ms`).
    pub tick_ms: i64,
}

/// Result of a successful enqueue.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum EnqueueOutcome {
    /// A new run was inserted.
    Created(RunId),
    /// An existing run with the same identity, name and input digest.
    Existing {
        /// The existing run.
        run_id: RunId,
        /// Its status.
        status: RunStatus,
    },
}

impl EnqueueOutcome {
    /// The run id in either case.
    #[must_use]
    pub fn run_id(&self) -> RunId {
        match self {
            Self::Created(id) | Self::Existing { run_id: id, .. } => *id,
        }
    }
}

/// A run handed to a worker by `claim`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClaimedRun {
    /// The new lease (epoch incremented by this claim).
    pub lease: LeaseToken,
    /// (name, version) the run executes under.
    pub workflow: WorkflowKey,
    /// Run input.
    pub input: serde_json::Value,
    /// Lease expiry by the store clock.
    pub lease_expires_at_ms: i64,
    /// The store clock at claim time.
    pub db_now_ms: i64,
    /// Claims that took over an expired lease, including this one.
    pub reclaim_count: u32,
    /// Whether a cancel was requested.
    pub cancel_requested: bool,
    /// Claims of this run, including this one (`WorkflowContext::attempt_info`).
    pub claim_count: u32,
    /// The run's labels (`WorkflowContext::labels`).
    pub labels: serde_json::Value,
    /// The cron tick that created the run (`WorkflowContext::scheduled_tick`).
    pub schedule: Option<ScheduledTick>,
}

/// Result of a successful `renew`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct RenewOutcome {
    /// New lease expiry by the store clock.
    pub lease_expires_at_ms: i64,
    /// Whether a cancel was requested.
    pub cancel_requested: bool,
}

/// A journal row to insert (or, for results, the new state of an existing row).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewEntry {
    /// Journal position (0-based).
    pub seq: u32,
    /// Entry kind.
    pub kind: EntryKind,
    /// Operation name (`""` for now/random/new_id).
    pub name: String,
    /// `canon::digest(kind, name, input)`.
    pub input_hash: [u8; 32],
    /// Entry state.
    pub state: EntryState,
    /// Recorded value (step result, journaled value, settlement, child id …).
    pub output: Option<serde_json::Value>,
    /// Failed attempts so far (steps), else 0.
    pub attempt: u32,
}

impl NewEntry {
    /// The determinism-check identity of this entry.
    #[must_use]
    pub fn fingerprint(&self) -> EntryFingerprint {
        EntryFingerprint {
            kind: self.kind,
            name: self.name.clone(),
            input_hash: self.input_hash,
        }
    }

    /// True if `existing` is the same row (kind, name, input hash, state, output, attempt), so re-inserting it is
    /// an idempotent retry rather than a `JournalConflict`.
    #[must_use]
    pub fn matches(&self, existing: &JournalEntry) -> bool {
        self.seq == existing.seq
            && self.kind == existing.kind
            && self.name == existing.name
            && self.input_hash == existing.input_hash
            && self.state == existing.state
            && self.output == existing.output
            && self.attempt == existing.attempt
    }
}

/// A stored journal row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JournalEntry {
    /// Journal position (0-based).
    pub seq: u32,
    /// Entry kind.
    pub kind: EntryKind,
    /// Operation name.
    pub name: String,
    /// `canon::digest(kind, name, input)`.
    pub input_hash: [u8; 32],
    /// Entry state.
    pub state: EntryState,
    /// Recorded value.
    pub output: Option<serde_json::Value>,
    /// Failed attempts so far (steps).
    pub attempt: u32,
    /// Step failure (`failed`, and the last error of `retry_wait`).
    pub failure: Option<StepFailure>,
    /// When the next step attempt is due (`retry_wait`).
    pub retry_at_ms: Option<i64>,
    /// Timer wake time, fixed on first entry.
    pub wake_at_ms: Option<i64>,
    /// When the at-most-once start marker was committed.
    pub started_at_ms: Option<i64>,
    /// Store time of the last write.
    pub recorded_at_ms: i64,
    /// Lease epoch of the last writer (forensics).
    pub lease_epoch: i64,
}

impl JournalEntry {
    /// The determinism-check identity of this entry.
    #[must_use]
    pub fn fingerprint(&self) -> EntryFingerprint {
        EntryFingerprint {
            kind: self.kind,
            name: self.name.clone(),
            input_hash: self.input_hash,
        }
    }
}

// `Cancelled`: the fence found a cancel request; locals (and the entry, except for StartOutcome) were committed,
// the run was not parked and keeps its lease (spec 01 §5.6 cancellation fence).

/// Result of `park_timer`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TimerOutcome {
    /// Store clock ≥ wake time; entry `fired`.
    Elapsed,
    /// Run parked `waiting/timer` with `next_wake_at_ms = wake_at`.
    Parked,
    /// Cancellation fence: entry stays `waiting`, run not parked.
    Cancelled,
}

/// Result of `promise_await`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AwaitOutcome {
    /// Already settled (or timed out now); the settlement is recorded in the entry.
    Settled(PromiseSettlement),
    /// Run parked `waiting/promise` with `next_wake_at_ms = deadline`.
    Parked,
    /// Cancellation fence: entry `waiting`, run not parked.
    Cancelled,
}

/// Result of `lock_acquire`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum LockOutcome {
    /// The run holds the key; entry `completed`.
    Granted,
    /// Waiter appended (FIFO), run parked `waiting/lock`.
    Parked,
    /// Cancellation fence: entry `waiting`, no waiter row, run not parked.
    Cancelled,
}

/// Result of `record_step_retry`: `park = false` → always `Recorded`; `park = true` → `Parked` or `Cancelled`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum RetryOutcome {
    /// `retry_wait` recorded, run keeps its lease (inline backoff).
    Recorded,
    /// `retry_wait` recorded, run parked `waiting/retry` with `next_wake_at_ms = retry_at`.
    Parked,
    /// Cancellation fence: `retry_wait` recorded, run not parked.
    Cancelled,
}

/// Result of `record_step_started`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum StartOutcome {
    /// The `started` marker is committed; the closure may be invoked.
    Started,
    /// A cancel was requested: only the locals were committed, no marker exists, the closure must not run.
    Cancelled,
}

/// Result of an external resolve or reject.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ResolveOutcome {
    /// This call settled the promise.
    Settled,
    /// The promise was already settled identically (same state and value digest).
    Duplicate,
    /// The promise was already settled differently (including `TimedOut` by its deadline).
    Conflict(PromiseSettlement),
}

/// Result of `cancel_run`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum CancelOutcome {
    /// The run was not running and is now `cancelled`.
    Finalized,
    /// The run is running; `cancel_requested_at_ms` is set. Does not promise final status `cancelled`
    /// (`complete`/`fail` still commit; first terminal transition wins).
    Requested,
    /// The run was already terminal.
    AlreadyTerminal(RunStatus),
}

/// A run row (inspection and admin).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunRecord {
    /// Run id.
    pub run_id: RunId,
    /// (name, version) recorded at enqueue.
    pub workflow: WorkflowKey,
    /// Status.
    pub status: RunStatus,
    /// Set iff `status == Waiting`.
    pub wait_kind: Option<WaitKind>,
    /// Promise name or lock key of the wait.
    pub wait_ref: Option<String>,
    /// Claim priority.
    pub priority: i16,
    /// Idempotency key.
    pub idempotency_key: Option<String>,
    /// Run input.
    pub input: serde_json::Value,
    /// `canon::digest("run_input", name, input)`.
    pub input_digest: [u8; 32],
    /// Output of a completed run.
    pub output: Option<serde_json::Value>,
    /// Failure of a failed run.
    pub failure: Option<RunFailure>,
    /// Why a run is `nondeterministic` (a serialized [`BlockReason`]) or `version_missing`
    /// (`{"reason": "version_missing"}`).
    pub block_detail: Option<serde_json::Value>,
    /// Labels.
    pub labels: serde_json::Value,
    /// Parent run (`None` also after the parent was deleted by retention).
    pub parent_run_id: Option<RunId>,
    /// The parent's promise name (`child:{name}`).
    pub parent_promise: Option<String>,
    /// Cancel with parent.
    pub cancel_with_parent: bool,
    /// The schedule that created the run.
    pub schedule_id: Option<ScheduleId>,
    /// The cron tick that created the run.
    pub scheduled_for_ms: Option<i64>,
    /// When the run next needs attention (spec 01 §7.1).
    pub next_wake_at_ms: Option<i64>,
    /// Lease epoch (claims so far; never reset).
    pub lease_epoch: i64,
    /// Lease holder while running.
    pub lease_worker_id: Option<WorkerId>,
    /// Lease expiry while running.
    pub lease_expires_at_ms: Option<i64>,
    /// Claims.
    pub claim_count: u32,
    /// Claims of an expired lease.
    pub reclaim_count: u32,
    /// When a cancel was requested.
    pub cancel_requested_at_ms: Option<i64>,
    /// Reason given to `cancel_run`.
    pub cancel_reason: Option<String>,
    /// Store time of the insert.
    pub created_at_ms: i64,
    /// Store time of the last update.
    pub updated_at_ms: i64,
    /// First claim.
    pub started_at_ms: Option<i64>,
    /// Terminal transition.
    pub finished_at_ms: Option<i64>,
}

impl RunRecord {
    /// The parsed block reason, when `block_detail` holds a determinism violation.
    #[must_use]
    pub fn block_reason(&self) -> Option<BlockReason> {
        self.block_detail
            .as_ref()
            .and_then(|v| serde_json::from_value(v.clone()).ok())
    }
}

/// Selection for `list_runs`. Results are ordered by `(created_at_ms, run_id)` ascending.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct RunFilter {
    /// Only these statuses (empty = all).
    pub statuses: Vec<RunStatus>,
    /// Only this workflow name.
    pub workflow_name: Option<String>,
    /// Only children of this run.
    pub parent_run_id: Option<RunId>,
    /// Only runs created by this schedule.
    pub schedule_id: Option<ScheduleId>,
    /// At most this many rows (`None` = all).
    pub limit: Option<u32>,
}

impl RunFilter {
    /// True if `r` passes every criterion except `limit`.
    #[must_use]
    pub fn matches(&self, r: &RunRecord) -> bool {
        (self.statuses.is_empty() || self.statuses.contains(&r.status))
            && self
                .workflow_name
                .as_ref()
                .is_none_or(|n| *n == r.workflow.name)
            && self
                .parent_run_id
                .is_none_or(|p| r.parent_run_id == Some(p))
            && self.schedule_id.is_none_or(|s| r.schedule_id == Some(s))
    }
}

/// A promise row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PromiseRecord {
    /// Owning run.
    pub run_id: RunId,
    /// Promise name.
    pub name: String,
    /// State.
    pub state: PromiseState,
    /// The settlement (`None` iff pending).
    pub settlement: Option<PromiseSettlement>,
    /// Effective deadline.
    pub deadline_at_ms: Option<i64>,
    /// Whether the workflow created it (`false` when a resolve arrived first).
    pub created_by_run: bool,
    /// Store time of creation.
    pub created_at_ms: i64,
    /// Store time of settlement.
    pub settled_at_ms: Option<i64>,
    /// Resolver label (`zaamin:deadline`, `zaamin:terminal` for engine settlements).
    pub settled_by: Option<String>,
}

/// A worker's row in `zaamin.workers` (`heartbeat_worker`). The store sets `started_at_ms` on first sight and
/// `last_seen_at_ms` on every heartbeat from its own clock.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkerInfo {
    /// Worker id.
    pub worker_id: WorkerId,
    /// Host name.
    pub host: String,
    /// Process id.
    pub pid: u32,
    /// Registered workflow keys.
    pub registered: Vec<WorkflowKey>,
}

/// Durable storage of runs, journals, promises, locks, schedules and workers.
#[async_trait::async_trait]
pub trait JournalStore: Send + Sync + 'static {
    // ---- external, unfenced ----

    /// Creates a run, or returns the existing one under the identity rules (module docs): `Created` inserts
    /// `queued` with `next_wake_at = max(now, not_before)` and emits a hint; `Existing` writes nothing;
    /// `IdempotencyConflict` when the identity matches a different run, name or input; `InvalidRunId` for nil;
    /// `PayloadTooLarge` / `InvalidName` for limits.
    async fn enqueue(&self, req: EnqueueRequest) -> Result<EnqueueOutcome, ZaaminError>;

    /// The run row, or `None` (never enqueued, or terminal and deleted by retention).
    async fn get_run(&self, run_id: &RunId) -> Result<Option<RunRecord>, ZaaminError>;

    /// Runs matching `filter`, ordered by `(created_at_ms, run_id)`.
    async fn list_runs(&self, filter: &RunFilter) -> Result<Vec<RunRecord>, ZaaminError>;

    /// The journal of a run ordered by `seq`, without a lease (inspection only).
    async fn load_journal_unfenced(&self, run_id: &RunId)
    -> Result<Vec<JournalEntry>, ZaaminError>;

    /// Cancels a run: `running` → sets `cancel_requested_at_ms` and `cancel_reason`, emits a hint, `Requested`
    /// (a later park returns `Cancelled`); `queued` / `waiting` / `version_missing` / `nondeterministic` →
    /// finalizes as `cancelled` (spec 01 §7.1 finalize list), `Finalized`; terminal → `AlreadyTerminal`. Missing
    /// run → `RunNotFound`.
    async fn cancel_run(&self, run_id: &RunId, reason: &str) -> Result<CancelOutcome, ZaaminError>;

    /// Operator requeue of a `nondeterministic` or `version_missing` run: `queued`, `next_wake_at = now`,
    /// `block_detail` cleared. Other statuses → `InvalidTransition`; missing → `RunNotFound`.
    async fn requeue_blocked(&self, run_id: &RunId) -> Result<(), ZaaminError>;

    /// Requeues every `version_missing` run whose key is in `registered` (worker start). Returns the count.
    async fn requeue_version_missing(&self, registered: &[WorkflowKey])
    -> Result<u64, ZaaminError>;

    /// Resolves the promise `(run_id, name)` with `value` (first write wins, G4): see
    /// [`crate::state::decide_resolve`]. A resolve may arrive before the workflow creates the promise. If the run
    /// is parked on it, the same transaction requeues the run and emits a hint. A pending promise past its
    /// deadline is settled `timed_out` and the answer is `Conflict(TimedOut)`. Missing run → `RunNotFound`;
    /// terminal run without a matching settled row → `RunTerminal`. `by` (≤ 128 bytes) is stored as `settled_by`.
    async fn resolve_promise(
        &self,
        run_id: &RunId,
        name: &str,
        value: serde_json::Value,
        by: &str,
    ) -> Result<ResolveOutcome, ZaaminError>;

    /// Rejects the promise; same rules as [`JournalStore::resolve_promise`].
    async fn reject_promise(
        &self,
        run_id: &RunId,
        name: &str,
        rejection: Rejection,
        by: &str,
    ) -> Result<ResolveOutcome, ZaaminError>;

    /// The promise row, if any.
    async fn get_promise(
        &self,
        run_id: &RunId,
        name: &str,
    ) -> Result<Option<PromiseRecord>, ZaaminError>;

    // ---- worker: claim and lease ----

    /// Claims up to `max` due runs whose key is in `registered` (`queued`/`waiting` with `next_wake_at_ms <= now`,
    /// or `running` with an expired lease), ordered by priority DESC, `next_wake_at_ms` ASC, `run_id` ASC; skips
    /// rows locked by a concurrent claimer. Each claim: `running`, `epoch += 1`, lease for `lease_ms`,
    /// `claim_count += 1`, `reclaim_count += 1` if the lease had expired, wait fields cleared.
    async fn claim(
        &self,
        worker: &WorkerId,
        registered: &[WorkflowKey],
        max: u32,
        lease_ms: u64,
    ) -> Result<Vec<ClaimedRun>, ZaaminError>;

    /// Fenced: extends the lease by `lease_ms` from store now and reports the cancel flag.
    async fn renew(&self, lease: &LeaseToken, lease_ms: u64) -> Result<RenewOutcome, ZaaminError>;

    /// Fenced: the run's journal ordered by `seq`.
    async fn load_journal(&self, lease: &LeaseToken) -> Result<Vec<JournalEntry>, ZaaminError>;

    /// Fenced: graceful shutdown; `running` → `queued`, lease cleared, `next_wake_at = now`.
    async fn release_lease(&self, lease: &LeaseToken) -> Result<(), ZaaminError>;

    /// Startup takeover (spec 01 §9.5): for `running` runs leased by `workers`, sets
    /// `lease_expires_at_ms = next_wake_at_ms = now` without changing the epoch. Returns the count.
    async fn expire_worker_leases(&self, workers: &[WorkerId]) -> Result<u64, ZaaminError>;

    // ---- worker: fenced journal writes; `locals` are buffered local entries flushed first ----

    /// Fenced: commits buffered local entries only.
    async fn commit_entries(
        &self,
        lease: &LeaseToken,
        locals: &[NewEntry],
    ) -> Result<(), ZaaminError>;

    /// Fenced: writes the `step_amo` start marker (`started`, `started_at_ms = now`), unique per (run, seq).
    /// Cancellation fence: commits only the locals and returns `StartOutcome::Cancelled`.
    async fn record_step_started(
        &self,
        lease: &LeaseToken,
        locals: &[NewEntry],
        entry: NewEntry,
    ) -> Result<StartOutcome, ZaaminError>;

    /// Fenced: records a step result, `completed` (output) or `failed` (`failure`). For `step` the row is inserted
    /// or replaces a `retry_wait` row; for `step_amo` it updates the `started` row (no `started` row →
    /// `JournalConflict`).
    async fn record_step_result(
        &self,
        lease: &LeaseToken,
        locals: &[NewEntry],
        entry: NewEntry,
        failure: Option<StepFailure>,
    ) -> Result<(), ZaaminError>;

    /// Fenced: records `retry_wait` (attempt counter, `last_error`, `retry_at_ms`). `park = false` → `Recorded`
    /// (inline backoff, lease kept). `park = true` → parks `waiting/retry` with `next_wake_at = retry_at`
    /// (`Parked`), or under the cancellation fence records without parking (`Cancelled`).
    async fn record_step_retry(
        &self,
        lease: &LeaseToken,
        locals: &[NewEntry],
        entry: NewEntry,
        last_error: StepFailure,
        retry_at_ms: i64,
        park: bool,
    ) -> Result<RetryOutcome, ZaaminError>;

    /// Fenced: marks the `step_amo` entry at `seq` `indeterminate` (no result). Not `started` → `JournalConflict`.
    async fn mark_indeterminate(
        &self,
        lease: &LeaseToken,
        locals: &[NewEntry],
        seq: u32,
    ) -> Result<(), ZaaminError>;

    /// Fenced: writes the `timer` entry with `wake_at_ms` (first entry only; replay passes the journaled value)
    /// and, in the same transaction: store clock ≥ `wake_at_ms` → entry `fired`, `Elapsed`; else parks
    /// `waiting/timer` with `next_wake_at = wake_at` (`Parked`), or under the cancellation fence leaves the entry
    /// `waiting` and returns `Cancelled`. Holding locks → `LockHeldAcrossSuspend`.
    async fn park_timer(
        &self,
        lease: &LeaseToken,
        locals: &[NewEntry],
        entry: NewEntry,
        wake_at_ms: i64,
    ) -> Result<TimerOutcome, ZaaminError>;

    /// Fenced: writes the `promise_create` entry and upserts the promise `pending` (`created_by_run = true`) with
    /// the shrunk deadline ([`crate::state::decide_await`]). Returns the settlement if already settled (a due
    /// pending promise is settled `TimedOut` first), else `None`. Never parks.
    async fn promise_create(
        &self,
        lease: &LeaseToken,
        locals: &[NewEntry],
        entry: NewEntry,
        deadline_at_ms: Option<i64>,
    ) -> Result<Option<PromiseSettlement>, ZaaminError>;

    /// Fenced: writes the `promise_await` entry (`waiting`), upserts the promise like `promise_create`; settled
    /// (or timed out now) → entry `completed` with the settlement, `Settled`; pending → parks `waiting/promise`
    /// (`wait_ref = name`, `next_wake_at = deadline`), `Parked`; pending under the cancellation fence →
    /// `Cancelled`. Holding locks → `LockHeldAcrossSuspend`.
    async fn promise_await(
        &self,
        lease: &LeaseToken,
        locals: &[NewEntry],
        entry: NewEntry,
        deadline_at_ms: Option<i64>,
    ) -> Result<AwaitOutcome, ZaaminError>;

    /// Fenced: writes the `promise_peek` entry with the current settlement (a due pending promise is settled
    /// `TimedOut` first). Never parks and never creates the promise.
    async fn promise_peek(
        &self,
        lease: &LeaseToken,
        locals: &[NewEntry],
        entry: NewEntry,
    ) -> Result<Option<PromiseSettlement>, ZaaminError>;

    /// Fenced: [`crate::state::decide_acquire`] for `key`: free → granted (entry `completed`); already handed to
    /// this run at this seq → granted; held by this run otherwise → `LockReentry`; held by another run → FIFO
    /// waiter, entry `waiting`, park `waiting/lock` (`Parked`), or under the cancellation fence no waiter row and
    /// `Cancelled`. A run that waits keeps the keys it already holds (the context enforces ascending key order).
    async fn lock_acquire(
        &self,
        lease: &LeaseToken,
        locals: &[NewEntry],
        entry: NewEntry,
        key: &str,
    ) -> Result<LockOutcome, ZaaminError>;

    /// Fenced: writes the `lock_release` entry and releases `key` with hand-off to the oldest waiter (requeued,
    /// hint). Not held → `LockNotHeld`.
    async fn lock_release(
        &self,
        lease: &LeaseToken,
        locals: &[NewEntry],
        entry: NewEntry,
        key: &str,
    ) -> Result<(), ZaaminError>;

    /// Fenced: writes the `child` entry and enqueues `req` (with `req.run_id` = the journaled child id and
    /// idempotency key `child:{parent}:{name}`) in the same transaction, under the identity rules. Returns the
    /// child's run id (created or existing).
    async fn enqueue_child(
        &self,
        lease: &LeaseToken,
        locals: &[NewEntry],
        entry: NewEntry,
        req: EnqueueRequest,
    ) -> Result<RunId, ZaaminError>;

    /// Fenced: `completed` with `output`, then the finalize list of spec 01 §7.1 (also after a cancel request).
    async fn complete(
        &self,
        lease: &LeaseToken,
        locals: &[NewEntry],
        output: serde_json::Value,
    ) -> Result<(), ZaaminError>;

    /// Fenced: `failed` with `failure`, then the finalize list (also after a cancel request).
    async fn fail(
        &self,
        lease: &LeaseToken,
        locals: &[NewEntry],
        failure: RunFailure,
    ) -> Result<(), ZaaminError>;

    /// Fenced: `cancelled`, then the finalize list.
    async fn finish_cancelled(
        &self,
        lease: &LeaseToken,
        locals: &[NewEntry],
    ) -> Result<(), ZaaminError>;

    /// Fenced: parks the run `nondeterministic` with `block_detail = reason` (keeps its locks).
    async fn block(&self, lease: &LeaseToken, reason: &BlockReason) -> Result<(), ZaaminError>;

    // ---- maintenance ----

    /// Settles up to `limit` pending promises with `deadline_at_ms <= now` as `timed_out`
    /// (`settled_by = "zaamin:deadline"`), requeueing runs parked on them. Returns the count.
    async fn sweep_expired_promises(&self, limit: u32) -> Result<u64, ZaaminError>;

    /// Moves up to `limit` due runs (`next_wake_at_ms <= now`, status queued/waiting/running) whose key is not in
    /// `registered` to `version_missing` (lease and wait fields cleared). Returns the count.
    async fn mark_version_missing(
        &self,
        registered: &[WorkflowKey],
        limit: u32,
    ) -> Result<u64, ZaaminError>;

    /// The smallest `next_wake_at_ms` of any run (includes running lease expiries), or `None`.
    async fn next_due_at(&self) -> Result<Option<i64>, ZaaminError>;

    /// The store clock.
    async fn store_now_ms(&self) -> Result<i64, ZaaminError>;

    /// Inserts or updates the schedule keyed by `spec.name`; a new name gets a fresh id from the store's `IdGen`,
    /// an existing name keeps its id. Recomputes `next_tick_ms = next_after(now)` when the expression, zone or
    /// `enabled` changes.
    async fn upsert_schedule(&self, spec: ScheduleSpec) -> Result<ScheduleId, ZaaminError>;

    /// Enables or disables a schedule (missing → `ScheduleNotFound`).
    async fn set_schedule_enabled(&self, id: &ScheduleId, enabled: bool)
    -> Result<(), ZaaminError>;

    /// Deletes a schedule (missing → `ScheduleNotFound`). Runs it created keep their `schedule_id`.
    async fn delete_schedule(&self, id: &ScheduleId) -> Result<(), ZaaminError>;

    /// Every schedule, ordered by name.
    async fn list_schedules(&self) -> Result<Vec<ScheduleRecord>, ZaaminError>;

    /// Materializes due ticks of up to `limit` enabled schedules (`next_tick_ms <= now`), one transaction per
    /// schedule: `plan_ticks` with the store now; one run per fired tick with idempotency key
    /// `cron:{schedule_id}:{tick_ms}` (at most once per tick, G9); `next_tick_ms`, `last_tick_ms` (max fired, else
    /// unchanged) and `skipped_ticks` advanced atomically. A schedule whose workflow name has no key in `current`
    /// is left due.
    async fn materialize_due_ticks(
        &self,
        current: &[WorkflowKey],
        limit: u32,
    ) -> Result<Vec<TickReport>, ZaaminError>;

    /// Deletes up to `limit` terminal runs with `finished_at_ms < cutoff_ms` (journal, promises and waiters
    /// cascade; children keep running with no parent). Returns the count.
    async fn delete_terminal_before(&self, cutoff_ms: i64, limit: u32) -> Result<u64, ZaaminError>;

    /// Upserts the worker row (`last_seen_at_ms = now`, `stopped_at_ms` cleared).
    async fn heartbeat_worker(&self, info: &WorkerInfo) -> Result<(), ZaaminError>;

    /// Sets the worker's `stopped_at_ms = now`.
    async fn stop_worker(&self, worker: &WorkerId) -> Result<(), ZaaminError>;
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn entry() -> NewEntry {
        NewEntry {
            seq: 1,
            kind: EntryKind::Now,
            name: String::new(),
            input_hash: canon::digest("now", "", &json!(null)),
            state: EntryState::Completed,
            output: Some(json!(5)),
            attempt: 0,
        }
    }

    fn stored(e: &NewEntry) -> JournalEntry {
        JournalEntry {
            seq: e.seq,
            kind: e.kind,
            name: e.name.clone(),
            input_hash: e.input_hash,
            state: e.state,
            output: e.output.clone(),
            attempt: e.attempt,
            failure: None,
            retry_at_ms: None,
            wake_at_ms: None,
            started_at_ms: None,
            recorded_at_ms: 9,
            lease_epoch: 2,
        }
    }

    #[test]
    fn entry_identity() {
        let e = entry();
        let s = stored(&e);
        assert!(e.matches(&s));
        assert_eq!(e.fingerprint(), s.fingerprint());
        let mut other = e.clone();
        other.output = Some(json!(6));
        assert!(!other.matches(&s));
    }

    #[test]
    fn outcomes_and_filters() {
        let id = RunId(uuid::Uuid::from_u128(3));
        assert_eq!(EnqueueOutcome::Created(id).run_id(), id);
        assert_eq!(
            EnqueueOutcome::Existing {
                run_id: id,
                status: RunStatus::Queued
            }
            .run_id(),
            id
        );
        assert_ne!(
            run_input_digest("a", &json!(1)),
            run_input_digest("b", &json!(1))
        );

        let mut r = RunRecord {
            run_id: id,
            workflow: WorkflowKey::new("w", 1).unwrap(),
            status: RunStatus::Queued,
            wait_kind: None,
            wait_ref: None,
            priority: 0,
            idempotency_key: None,
            input: json!(null),
            input_digest: [0; 32],
            output: None,
            failure: None,
            block_detail: Some(json!({"reason": "version_missing"})),
            labels: json!({}),
            parent_run_id: None,
            parent_promise: None,
            cancel_with_parent: true,
            schedule_id: None,
            scheduled_for_ms: None,
            next_wake_at_ms: Some(0),
            lease_epoch: 0,
            lease_worker_id: None,
            lease_expires_at_ms: None,
            claim_count: 0,
            reclaim_count: 0,
            cancel_requested_at_ms: None,
            cancel_reason: None,
            created_at_ms: 0,
            updated_at_ms: 0,
            started_at_ms: None,
            finished_at_ms: None,
        };
        assert_eq!(r.block_reason(), None);
        assert!(RunFilter::default().matches(&r));
        let f = RunFilter {
            statuses: vec![RunStatus::Running],
            ..RunFilter::default()
        };
        assert!(!f.matches(&r));
        let f = RunFilter {
            workflow_name: Some("w".into()),
            ..RunFilter::default()
        };
        assert!(f.matches(&r));
        let f = RunFilter {
            parent_run_id: Some(id),
            ..RunFilter::default()
        };
        assert!(!f.matches(&r));
        r.parent_run_id = Some(id);
        assert!(f.matches(&r));
        let sid = ScheduleId(uuid::Uuid::from_u128(4));
        let f = RunFilter {
            schedule_id: Some(sid),
            ..RunFilter::default()
        };
        assert!(!f.matches(&r));
    }
}
