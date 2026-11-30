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
//!   the run row has `status = running`, `lease_epoch = lease.epoch`, `incarnation = lease.incarnation`,
//!   `lease_worker_id = lease.worker_id` and `lease_expires_at_ms > store now`; otherwise it writes nothing and
//!   returns `LeaseLost { reason: EpochMismatch | Expired | NotRunning }` (another incarnation is
//!   `EpochMismatch`). The same check reads whether a cancel was
//!   requested; the parking methods and `record_step_started` apply the cancellation fence of spec 01 §5.6 with it.
//! - **Fence first**: every other argument of such a method is checked after the fence, so a stale lease is
//!   `LeaseLost` whatever the arguments. With a valid lease a refused argument writes nothing, not even the locals:
//!   an entry whose kind or state the method cannot write is `InvalidEntryTransition`, a local entry that is not a
//!   legal first write is `JournalConflict`, and names, keys and payloads give the errors of [`crate::limits`].
//! - **Locals**: `locals` (buffered `now` / `random` / `new_id` entries) are inserted in the same transaction before
//!   the main write. A conflicting existing row at the same seq is `JournalConflict` unless identical
//!   ([`NewEntry::matches`]: idempotent retry after an ambiguous commit).
//! - **Suspending with locks**: `promise_await` and `park_timer` on a run that holds locks are
//!   `LockHeldAcrossSuspend`. A contended `lock_acquire` parks the run while it keeps the (lower) keys it holds;
//!   the context's lock-order rule (spec 01 §5.5) rules out deadlocks between such waiters.
//! - **Errors**: transient backend errors are `ZaaminError::Store(StoreError { transient: true, .. })`. An error
//!   during COMMIT is ambiguous: the worker abandons the run in memory and lets lease expiry and replay establish
//!   the truth.
//! - **JSON values**: inputs, labels, promise values, entry and run outputs and schedule payloads are written in
//!   normalized form ([`limits::normalize_json`]), so what a method returns or a replay reads is the same in every
//!   store, and digests and idempotency checks compare normalized values. U+0000 is `NulCharacter`, nesting deeper
//!   than [`limits::MAX_JSON_DEPTH`] is `PayloadTooDeep`. Failure codes are sanitized
//!   ([`limits::sanitize_failure_code`]) and messages truncated.
//! - **Clock**: lease expiry and due-ness use the store's clock (`zaamin.now_ms()` / `MemJournal`'s `Clock`).

use serde::{Deserialize, Serialize};

use crate::canon;
use crate::cron::{ScheduleRecord, ScheduleSpec, TickReport};
use crate::error::ZaaminError;
use crate::ids::{LeaseToken, RunId, ScheduleId, WorkerId, WorkflowKey};
use crate::interrupt::{BlockReason, EntryFingerprint};
use crate::limits;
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
    /// At most 256 bytes; unique across the store. Keys starting with `cron:` are reserved for cron ticks.
    pub idempotency_key: Option<String>,
    /// Claim priority (higher first).
    pub priority: i16,
    /// Not claimable before this time.
    pub not_before_ms: Option<i64>,
    /// Free-form labels of the embedding application.
    pub labels: serde_json::Value,
    /// Set only by `enqueue_child`.
    pub parent: Option<ParentLink>,
    /// Set only by cron materialization; `enqueue` and `enqueue_child` refuse it.
    pub schedule: Option<ScheduledTick>,
}

impl EnqueueRequest {
    /// The request with its input and labels in stored form ([`limits::normalize_json`]).
    #[must_use]
    pub fn normalized(mut self) -> Self {
        limits::normalize_json(&mut self.input);
        limits::normalize_json(&mut self.labels);
        self
    }

    /// The store's checks of a request of a caller (`enqueue`, `enqueue_child`), given in stored form: the workflow
    /// key, the run id, the idempotency key (not a cron tick's, `ReservedName`), no tick link
    /// (`InvalidSchedule { field: "schedule" }`), the input against `payload_max`, and storable labels. Cron
    /// materialization builds its requests itself and does not use it.
    pub fn validate(&self, payload_max: u32) -> Result<(), ZaaminError> {
        self.workflow.validate()?;
        if let Some(id) = &self.run_id {
            id.validate()?;
        }
        if let Some(k) = &self.idempotency_key {
            limits::validate_user_idempotency_key(k)?;
        }
        if self.schedule.is_some() {
            return Err(ZaaminError::InvalidSchedule { field: "schedule" });
        }
        limits::check_payload("input", &self.input, payload_max)?;
        limits::check_storable("labels", &self.labels)
    }

    /// The store's checks of an `enqueue_child` under a lease of `parent` with the entry name `name`:
    /// [`Self::validate`], and links that are those of that child. A parent link must name that run and the promise
    /// `child:{name}` (`InvalidName { what: "parent" }`); an idempotency key that starts with `child:` must be this
    /// child's (`ReservedName`) and needs the link. Any other would settle a promise, or take a key, of another child
    /// or another run.
    pub fn validate_child(
        &self,
        parent: &RunId,
        name: &str,
        payload_max: u32,
    ) -> Result<(), ZaaminError> {
        self.validate(payload_max)?;
        let child_key = self
            .idempotency_key
            .as_ref()
            .filter(|k| k.starts_with(limits::CHILD_KEY_PREFIX));
        if child_key.is_some_and(|k| *k != crate::handles::child_idempotency_key(parent, name)) {
            return Err(ZaaminError::ReservedName);
        }
        let linked = match &self.parent {
            Some(link) => {
                link.parent_run_id == *parent
                    && link.promise_name == crate::handles::child_promise_name(name)
            }
            None => child_key.is_none(),
        };
        if linked {
            Ok(())
        } else {
            Err(ZaaminError::InvalidName { what: "parent" })
        }
    }

    /// The store's checks of an `enqueue` from outside a run: [`Self::validate`], and nothing that makes the run a
    /// child: no parent link (`InvalidName { what: "parent" }`) and no child's idempotency key (`ReservedName`). Only
    /// `enqueue_child`, fenced by the parent's lease and recorded in its journal, makes a child.
    pub fn validate_external(&self, payload_max: u32) -> Result<(), ZaaminError> {
        self.validate(payload_max)?;
        if self.parent.is_some() {
            return Err(ZaaminError::InvalidName { what: "parent" });
        }
        if let Some(k) = &self.idempotency_key
            && k.starts_with(limits::CHILD_KEY_PREFIX)
        {
            return Err(ZaaminError::ReservedName);
        }
        Ok(())
    }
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
    /// Run input (`null` if the stored one does not decode, see [`ClaimedRun::unreadable`]).
    pub input: serde_json::Value,
    /// The stored input or labels cannot be decoded (a row written by other means than the store). The run is
    /// claimed like any other, so that it does not hold up the rest of the batch; the worker fails it with
    /// `input_decode`.
    pub unreadable: bool,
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

    /// The entry with its output in stored form ([`limits::normalize_json`]).
    #[must_use]
    pub fn normalized(mut self) -> Self {
        if let Some(v) = &mut self.output {
            limits::normalize_json(v);
        }
        self
    }

    /// The store's checks of a local entry: a legal first write (else `JournalConflict`) whose output every store
    /// can hold and read back.
    pub fn check_local(&self) -> Result<(), ZaaminError> {
        crate::state::validate_entry_transition(self.kind, None, self.state)
            .map_err(|_| ZaaminError::JournalConflict { seq: self.seq })?;
        limits::check_entry_output(self.output.as_ref())
    }

    /// The `child` entry with its output, the child's id, which the store writes. An output given by the caller must
    /// name the same run (else `JournalConflict`).
    pub fn with_child_id(&self, child: RunId) -> Result<Self, ZaaminError> {
        let id = serde_json::Value::String(child.to_string());
        if self.output.as_ref().is_some_and(|given| *given != id) {
            return Err(ZaaminError::JournalConflict { seq: self.seq });
        }
        Ok(Self {
            output: Some(id),
            ..self.clone()
        })
    }

    /// The answer of a repeated `enqueue_child` whose entry is recorded as `existing` (same operation): the recorded
    /// child, whatever became of it. A request or an output that names another run is `JournalConflict`.
    pub fn recorded_child(
        &self,
        existing: &JournalEntry,
        req: &EnqueueRequest,
    ) -> Result<RunId, ZaaminError> {
        let corrupt = ZaaminError::Corrupt {
            what: "child_run_id",
        };
        let Some(serde_json::Value::String(id)) = &existing.output else {
            return Err(corrupt);
        };
        let child = RunId(uuid::Uuid::parse_str(id).map_err(|_| corrupt)?);
        if req.run_id.is_some_and(|given| given != child) {
            return Err(ZaaminError::JournalConflict { seq: self.seq });
        }
        self.with_child_id(child)?;
        Ok(child)
    }

    /// True if `existing` is the same row (kind, name, input hash, state, output in stored form, attempt), so
    /// re-inserting it is an idempotent retry rather than a `JournalConflict`.
    #[must_use]
    pub fn matches(&self, existing: &JournalEntry) -> bool {
        self.seq == existing.seq
            && self.kind == existing.kind
            && self.name == existing.name
            && self.input_hash == existing.input_hash
            && self.state == existing.state
            && self.output.clone().map(limits::normalized_json) == existing.output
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
    /// Timer wake time, fixed on first entry. For `promise_create`: the effective deadline at that call.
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

/// Result of `promise_create`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PromiseCreated {
    /// The settlement, if the promise is already settled (or timed out now).
    pub settlement: Option<PromiseSettlement>,
    /// The effective deadline after this call: the minimum of the row's and this call's. Journaled with the entry
    /// (`wake_at_ms`), so a replay reports the same value although later calls may have shrunk the row's.
    pub deadline_at_ms: Option<i64>,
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
    /// This call inserted the `started` marker and committed it; the closure may be invoked, once.
    Started,
    /// The same marker was already there, still `started`: an earlier call inserted it and its closure may have
    /// run. The closure must not run; the caller reconciles the entry ([`JournalStore::mark_indeterminate`]).
    AlreadyStarted,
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
    /// Store-wide incarnation of this row: no other row inserted into the store ever carries it, also after
    /// retention deleted a run and its id was enqueued again. Part of every [`LeaseToken`] (spec 01 §8).
    pub incarnation: i64,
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

    /// Requeues every `version_missing` run whose key is in `registered` (worker start and every heartbeat
    /// period, spec 01 §9.2). Returns the count.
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

    /// Rejects the promise; same rules as [`JournalStore::resolve_promise`]. The stored value `{"code", "message"}`
    /// (message truncated) counts against the payload limit.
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

    /// Claims up to `max` due runs (`queued`/`waiting` with `next_wake_at_ms <= now`, or `running` with an expired
    /// lease) whose key is in `registered` or whose cancel was requested (the worker finalizes those without a
    /// handler, spec 01 §9.2 `execute` step 2), ordered by priority DESC, `next_wake_at_ms` ASC, `run_id` ASC;
    /// skips rows locked by a concurrent claimer. Each claim: `running`, `epoch += 1`, lease for `lease_ms`,
    /// `claim_count += 1`, `reclaim_count += 1` if the lease had expired, wait fields cleared. An invalid key in
    /// `registered` → `InvalidName`; `lease_ms > i64::MAX` → `InvalidConfig { field: "lease_ms" }` (the expiry
    /// saturates at `i64::MAX`).
    async fn claim(
        &self,
        worker: &WorkerId,
        registered: &[WorkflowKey],
        max: u32,
        lease_ms: u64,
    ) -> Result<Vec<ClaimedRun>, ZaaminError>;

    /// Fenced: extends the lease to store now + `lease_ms` (saturating at `i64::MAX`) and reports the cancel flag.
    /// `lease_ms > i64::MAX` → `InvalidConfig { field: "lease_ms" }`.
    async fn renew(&self, lease: &LeaseToken, lease_ms: u64) -> Result<RenewOutcome, ZaaminError>;

    /// Fenced: the run's journal ordered by `seq`.
    async fn load_journal(&self, lease: &LeaseToken) -> Result<Vec<JournalEntry>, ZaaminError>;

    /// Fenced: graceful shutdown; `running` → `queued`, lease cleared, `next_wake_at = now`.
    async fn release_lease(&self, lease: &LeaseToken) -> Result<(), ZaaminError>;

    /// Startup takeover (spec 01 §9.5): for `running` runs leased by `workers`, sets
    /// `lease_expires_at_ms = next_wake_at_ms = now` (one clock read) without changing the epoch, with a wake hint
    /// per run. Returns the count.
    async fn expire_worker_leases(&self, workers: &[WorkerId]) -> Result<u64, ZaaminError>;

    // ---- worker: fenced journal writes; `locals` are buffered local entries flushed first ----

    /// Fenced: commits buffered local entries only.
    async fn commit_entries(
        &self,
        lease: &LeaseToken,
        locals: &[NewEntry],
    ) -> Result<(), ZaaminError>;

    /// Fenced: writes the `step_amo` start marker (`started`, `started_at_ms = now`), unique per (run, seq). Only
    /// the call that inserts it answers `Started`, the permission to invoke the closure (G3); an identical marker
    /// that is still `started` answers `AlreadyStarted` and is left unchanged, any other row is `JournalConflict`.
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
    /// pending promise is settled `TimedOut` first), and the effective deadline. An entry that exists already
    /// returns what it recorded and changes nothing. Never parks.
    async fn promise_create(
        &self,
        lease: &LeaseToken,
        locals: &[NewEntry],
        entry: NewEntry,
        deadline_at_ms: Option<i64>,
    ) -> Result<PromiseCreated, ZaaminError>;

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

    /// Fenced: parks the run `nondeterministic` with `block_detail = reason` (keeps its locks). Cancellation
    /// fence: when a cancel was requested, finalizes the run `cancelled` instead (spec 01 §5.6), the state a
    /// `cancel_run` after the block would also have produced.
    async fn block(&self, lease: &LeaseToken, reason: &BlockReason) -> Result<(), ZaaminError>;

    // ---- maintenance ----

    /// Settles up to `limit` pending promises with `deadline_at_ms <= now` as `timed_out`
    /// (`settled_by = "zaamin:deadline"`), requeueing runs parked on them. Returns the count.
    async fn sweep_expired_promises(&self, limit: u32) -> Result<u64, ZaaminError>;

    /// Moves up to `limit` due runs (`next_wake_at_ms <= now`, status queued/waiting/running, no cancel requested)
    /// whose key no live worker serves to `version_missing` (lease and wait fields cleared). A key is served
    /// when it is in `registered` or in the `registered` list of a worker row with `stopped_at_ms` unset and
    /// `last_seen_at_ms > now − worker_ttl_ms` (spec 01 §9.4). Returns the count.
    async fn mark_version_missing(
        &self,
        registered: &[WorkflowKey],
        worker_ttl_ms: u64,
        limit: u32,
    ) -> Result<u64, ZaaminError>;

    /// The smallest due time later than `after_ms` (`None`: of all), or `None` if there is none. Due times are the
    /// `next_wake_at_ms` of every run (includes running lease expiries) and the `next_tick_ms` of every enabled
    /// schedule. A worker passes the store time at which its last pass began: what was due by then was that pass's
    /// business, and work it could not take (all slots taken, a schedule left due) must not hide what becomes due
    /// next (spec 01 §9.2).
    async fn next_due_at(&self, after_ms: Option<i64>) -> Result<Option<i64>, ZaaminError>;

    /// The store clock.
    async fn store_now_ms(&self) -> Result<i64, ZaaminError>;

    /// Inserts or updates the schedule keyed by `spec.name`; a new name gets a fresh id from the store's `IdGen`,
    /// an existing name keeps its id. Recomputes `next_tick_ms = next_after(now)` when the expression, zone or
    /// `enabled` changes. The input has the payload limit of run inputs. Publishes a wake hint without a run id when
    /// the schedule is enabled, so that a worker's wait does not outlast its next tick.
    async fn upsert_schedule(&self, spec: ScheduleSpec) -> Result<ScheduleId, ZaaminError>;

    /// Enables or disables a schedule (missing → `ScheduleNotFound`). Enabling publishes a wake hint without a run
    /// id.
    async fn set_schedule_enabled(&self, id: &ScheduleId, enabled: bool)
    -> Result<(), ZaaminError>;

    /// Deletes a schedule (missing → `ScheduleNotFound`). Runs it created keep their `schedule_id`.
    async fn delete_schedule(&self, id: &ScheduleId) -> Result<(), ZaaminError>;

    /// Every schedule, ordered by name.
    async fn list_schedules(&self) -> Result<Vec<ScheduleRecord>, ZaaminError>;

    /// Materializes due ticks of up to `limit` enabled schedules (`next_tick_ms <= now`), one transaction per
    /// schedule: `plan_ticks` with the store now; one run per fired tick with idempotency key
    /// `cron:{schedule_id}:{tick_ms}` (at most once per tick, G9); `next_tick_ms`, `last_tick_ms` (max fired, else
    /// unchanged) and `skipped_ticks` advanced atomically. Schedules are taken in `next_tick_ms` order; one that a
    /// concurrent transaction holds is passed over and does not count against `limit`. A schedule whose workflow
    /// name has no key in `current` is left due. A tick whose key exists already is fired by it only if that run
    /// carries this schedule and tick; otherwise nothing of the schedule's transaction is kept and the report names
    /// the run ([`TickReport::blocked_by`]).
    async fn materialize_due_ticks(
        &self,
        current: &[WorkflowKey],
        limit: u32,
    ) -> Result<Vec<TickReport>, ZaaminError>;

    /// Deletes up to `limit` terminal runs with `finished_at_ms < cutoff_ms` (journal, promises and waiters
    /// cascade; children keep running with no parent). Returns the count.
    async fn delete_terminal_before(&self, cutoff_ms: i64, limit: u32) -> Result<u64, ZaaminError>;

    /// Upserts the worker row (`last_seen_at_ms = now`, `stopped_at_ms` cleared). Its `registered` keys count as
    /// served for every worker's version sweep while the row is live ([`JournalStore::mark_version_missing`]).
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
            incarnation: 1,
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
