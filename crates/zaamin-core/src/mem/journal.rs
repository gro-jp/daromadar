//! `MemJournal`: every `JournalStore` method over one mutex (spec 01 §13.1).

use std::fmt;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use super::state::{MemState, Tx, WorkerRow};
use super::wake::MemWake;
use crate::cron::{ScheduleRecord, ScheduleSpec, TickReport};
use crate::error::ZaaminError;
use crate::ids::{LeaseToken, RunId, ScheduleId, WorkerId, WorkflowKey};
use crate::inject::{Clock, IdGen};
use crate::interrupt::BlockReason;
use crate::limits::{self, DEFAULT_PAYLOAD_MAX_BYTES};
use crate::promise::{PromiseSettlement, Rejection};
use crate::state::RunEvent;
use crate::step::StepFailure;
use crate::store::{
    AwaitOutcome, CancelOutcome, ClaimedRun, EnqueueOutcome, EnqueueRequest, JournalEntry,
    JournalStore, LockOutcome, NewEntry, PromiseCreated, PromiseRecord, RenewOutcome,
    ResolveOutcome, RetryOutcome, RunFilter, RunRecord, StartOutcome, TimerOutcome, WorkerInfo,
};
use crate::workflow::RunFailure;

/// The workers-table row of one worker, as `heartbeat_worker` / `stop_worker` left it (inspection only).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MemWorkerRow {
    /// The last heartbeat's info.
    pub info: WorkerInfo,
    /// Store time of the first heartbeat.
    pub started_at_ms: i64,
    /// Store time of the last heartbeat.
    pub last_seen_at_ms: i64,
    /// Store time of `stop_worker`, cleared by a later heartbeat.
    pub stopped_at_ms: Option<i64>,
}

impl From<WorkerRow> for MemWorkerRow {
    fn from(r: WorkerRow) -> Self {
        Self {
            info: r.info,
            started_at_ms: r.started_at_ms,
            last_seen_at_ms: r.last_seen_at_ms,
            stopped_at_ms: r.stopped_at_ms,
        }
    }
}

/// The in-memory reference [`JournalStore`] (not durable).
///
/// One `std::sync::Mutex` is held for the whole of every method, so each method is atomic, matching a
/// transaction; a method that returns `Err` changes nothing. The injected [`Clock`] is the store clock and the
/// injected [`IdGen`] picks run and schedule ids the caller did not choose. Writes that make a run claimable
/// publish a hint on [`MemJournal::wake`] after the mutex is released.
pub struct MemJournal {
    state: Mutex<MemState>,
    clock: Arc<dyn Clock>,
    ids: Arc<dyn IdGen>,
    wake: MemWake,
    payload_max: u32,
}

impl fmt::Debug for MemJournal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let st = self.lock();
        f.debug_struct("MemJournal")
            .field("runs", &st.runs.len())
            .field("locks", &st.locks.len())
            .field("schedules", &st.schedules.len())
            .field("now_ms", &self.clock.now_ms())
            .field("payload_max_bytes", &self.payload_max)
            .finish_non_exhaustive()
    }
}

impl MemJournal {
    /// An empty store whose store clock is `clock` and whose generated ids come from `ids`, with the default
    /// payload limit ([`DEFAULT_PAYLOAD_MAX_BYTES`]).
    #[must_use]
    pub fn new(clock: Arc<dyn Clock>, ids: Arc<dyn IdGen>) -> Arc<Self> {
        Self::new_with_payload_max(clock, ids, DEFAULT_PAYLOAD_MAX_BYTES)
    }

    /// Like [`MemJournal::new`], with the largest serialized payload the store accepts (run and schedule
    /// inputs, promise values and rejections, run outputs; their stored form counts) set to `max_bytes`. Use the
    /// worker's `WorkerConfig::payload_max_bytes`.
    #[must_use]
    pub fn new_with_payload_max(
        clock: Arc<dyn Clock>,
        ids: Arc<dyn IdGen>,
        max_bytes: u32,
    ) -> Arc<Self> {
        Arc::new(Self {
            state: Mutex::new(MemState::default()),
            clock,
            ids,
            wake: MemWake::new(),
            payload_max: max_bytes,
        })
    }

    /// The wake signal the store publishes its hints on (clones share one hub).
    #[must_use]
    pub fn wake(&self) -> MemWake {
        self.wake.clone()
    }

    /// The holder of lock `key` and the `acquire_seq` it was granted at (inspection only).
    #[must_use]
    pub fn lock_holder(&self, key: &str) -> Option<(RunId, u32)> {
        self.lock().locks.get(key).and_then(|l| l.holder())
    }

    /// The FIFO waiters of lock `key` (inspection only).
    #[must_use]
    pub fn lock_waiters(&self, key: &str) -> Vec<RunId> {
        self.lock()
            .locks
            .get(key)
            .map(|l| l.waiters().map(|(r, _)| r).collect())
            .unwrap_or_default()
    }

    /// The workers-table row of `worker` (inspection only).
    #[must_use]
    pub fn worker_row(&self, worker: &WorkerId) -> Option<MemWorkerRow> {
        self.lock().workers.get(worker).cloned().map(Into::into)
    }

    /// Runs `f` on the raw tables (tests that need rows no store method writes).
    #[cfg(test)]
    pub(super) fn with_tables<T>(&self, f: impl FnOnce(&mut MemState) -> T) -> T {
        f(&mut self.lock())
    }

    fn lock(&self) -> MutexGuard<'_, MemState> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Runs `f` as one transaction and publishes its hints after releasing the mutex.
    fn tx<T>(
        &self,
        f: impl FnOnce(&mut Tx<'_>) -> Result<T, ZaaminError>,
    ) -> Result<T, ZaaminError> {
        let (out, hints) = {
            let mut st = self.lock();
            let mut tx = Tx {
                st: &mut st,
                now: self.clock.now_ms(),
                ids: self.ids.as_ref(),
                hints: Vec::new(),
                payload_max: self.payload_max,
            };
            let out = f(&mut tx)?;
            (out, tx.hints)
        };
        for run in hints {
            self.wake.notify(run);
        }
        Ok(out)
    }
}

#[async_trait::async_trait]
impl JournalStore for MemJournal {
    async fn enqueue(&self, req: EnqueueRequest) -> Result<EnqueueOutcome, ZaaminError> {
        let req = req.normalized();
        self.tx(|tx| tx.enqueue(req))
    }

    async fn get_run(&self, run_id: &RunId) -> Result<Option<RunRecord>, ZaaminError> {
        self.tx(|tx| Ok(tx.get_run(run_id)))
    }

    async fn list_runs(&self, filter: &RunFilter) -> Result<Vec<RunRecord>, ZaaminError> {
        self.tx(|tx| Ok(tx.list_runs(filter)))
    }

    async fn load_journal_unfenced(
        &self,
        run_id: &RunId,
    ) -> Result<Vec<JournalEntry>, ZaaminError> {
        self.tx(|tx| Ok(tx.journal_of(run_id)))
    }

    async fn cancel_run(&self, run_id: &RunId, reason: &str) -> Result<CancelOutcome, ZaaminError> {
        let reason = limits::strip_nul(reason);
        self.tx(|tx| tx.cancel_run(run_id, &reason))
    }

    async fn requeue_blocked(&self, run_id: &RunId) -> Result<(), ZaaminError> {
        self.tx(|tx| tx.requeue_blocked(run_id))
    }

    async fn requeue_version_missing(
        &self,
        registered: &[WorkflowKey],
    ) -> Result<u64, ZaaminError> {
        crate::ids::validate_keys(registered)?;
        self.tx(|tx| Ok(tx.requeue_version_missing(registered)))
    }

    async fn resolve_promise(
        &self,
        run_id: &RunId,
        name: &str,
        value: serde_json::Value,
        by: &str,
    ) -> Result<ResolveOutcome, ZaaminError> {
        let s = PromiseSettlement::Resolved(value).normalized();
        self.tx(|tx| tx.resolve_promise(run_id, name, s, by))
    }

    async fn reject_promise(
        &self,
        run_id: &RunId,
        name: &str,
        rejection: Rejection,
        by: &str,
    ) -> Result<ResolveOutcome, ZaaminError> {
        let s = PromiseSettlement::Rejected(rejection).normalized();
        self.tx(|tx| tx.resolve_promise(run_id, name, s, by))
    }

    async fn get_promise(
        &self,
        run_id: &RunId,
        name: &str,
    ) -> Result<Option<PromiseRecord>, ZaaminError> {
        self.tx(|tx| Ok(tx.get_promise(run_id, name)))
    }

    async fn claim(
        &self,
        worker: &WorkerId,
        registered: &[WorkflowKey],
        max: u32,
        lease_ms: u64,
    ) -> Result<Vec<ClaimedRun>, ZaaminError> {
        self.tx(|tx| tx.claim(worker, registered, max, lease_ms))
    }

    async fn renew(&self, lease: &LeaseToken, lease_ms: u64) -> Result<RenewOutcome, ZaaminError> {
        self.tx(|tx| tx.renew(lease, lease_ms))
    }

    async fn load_journal(&self, lease: &LeaseToken) -> Result<Vec<JournalEntry>, ZaaminError> {
        self.tx(|tx| tx.load_journal(lease))
    }

    async fn release_lease(&self, lease: &LeaseToken) -> Result<(), ZaaminError> {
        self.tx(|tx| tx.release_lease(lease))
    }

    async fn expire_worker_leases(&self, workers: &[WorkerId]) -> Result<u64, ZaaminError> {
        self.tx(|tx| Ok(tx.expire_worker_leases(workers)))
    }

    async fn commit_entries(
        &self,
        lease: &LeaseToken,
        locals: &[NewEntry],
    ) -> Result<(), ZaaminError> {
        self.tx(|tx| tx.commit_entries(lease, locals))
    }

    async fn record_step_started(
        &self,
        lease: &LeaseToken,
        locals: &[NewEntry],
        entry: NewEntry,
    ) -> Result<StartOutcome, ZaaminError> {
        self.tx(|tx| tx.record_step_started(lease, locals, &entry))
    }

    async fn record_step_result(
        &self,
        lease: &LeaseToken,
        locals: &[NewEntry],
        entry: NewEntry,
        failure: Option<StepFailure>,
    ) -> Result<(), ZaaminError> {
        let failure = failure.map(StepFailure::storable);
        let entry = entry.normalized();
        self.tx(|tx| tx.record_step_result(lease, locals, &entry, failure))
    }

    async fn record_step_retry(
        &self,
        lease: &LeaseToken,
        locals: &[NewEntry],
        entry: NewEntry,
        last_error: StepFailure,
        retry_at_ms: i64,
        park: bool,
    ) -> Result<RetryOutcome, ZaaminError> {
        let last_error = last_error.storable();
        self.tx(|tx| tx.record_step_retry(lease, locals, &entry, last_error, retry_at_ms, park))
    }

    async fn mark_indeterminate(
        &self,
        lease: &LeaseToken,
        locals: &[NewEntry],
        seq: u32,
    ) -> Result<(), ZaaminError> {
        self.tx(|tx| tx.mark_indeterminate(lease, locals, seq))
    }

    async fn park_timer(
        &self,
        lease: &LeaseToken,
        locals: &[NewEntry],
        entry: NewEntry,
        wake_at_ms: i64,
    ) -> Result<TimerOutcome, ZaaminError> {
        self.tx(|tx| tx.park_timer(lease, locals, &entry, wake_at_ms))
    }

    async fn promise_create(
        &self,
        lease: &LeaseToken,
        locals: &[NewEntry],
        entry: NewEntry,
        deadline_at_ms: Option<i64>,
    ) -> Result<PromiseCreated, ZaaminError> {
        self.tx(|tx| tx.promise_create(lease, locals, &entry, deadline_at_ms))
    }

    async fn promise_await(
        &self,
        lease: &LeaseToken,
        locals: &[NewEntry],
        entry: NewEntry,
        deadline_at_ms: Option<i64>,
    ) -> Result<AwaitOutcome, ZaaminError> {
        self.tx(|tx| tx.promise_await(lease, locals, &entry, deadline_at_ms))
    }

    async fn promise_peek(
        &self,
        lease: &LeaseToken,
        locals: &[NewEntry],
        entry: NewEntry,
    ) -> Result<Option<PromiseSettlement>, ZaaminError> {
        self.tx(|tx| tx.promise_peek(lease, locals, &entry))
    }

    async fn lock_acquire(
        &self,
        lease: &LeaseToken,
        locals: &[NewEntry],
        entry: NewEntry,
        key: &str,
    ) -> Result<LockOutcome, ZaaminError> {
        self.tx(|tx| tx.lock_acquire(lease, locals, &entry, key))
    }

    async fn lock_release(
        &self,
        lease: &LeaseToken,
        locals: &[NewEntry],
        entry: NewEntry,
        key: &str,
    ) -> Result<(), ZaaminError> {
        self.tx(|tx| tx.lock_release(lease, locals, &entry, key))
    }

    async fn enqueue_child(
        &self,
        lease: &LeaseToken,
        locals: &[NewEntry],
        entry: NewEntry,
        req: EnqueueRequest,
    ) -> Result<RunId, ZaaminError> {
        let (entry, req) = (entry.normalized(), req.normalized());
        self.tx(|tx| tx.enqueue_child(lease, locals, &entry, req))
    }

    async fn complete(
        &self,
        lease: &LeaseToken,
        locals: &[NewEntry],
        output: serde_json::Value,
    ) -> Result<(), ZaaminError> {
        let output = limits::normalized_json(output);
        self.tx(|tx| tx.finish(lease, locals, &RunEvent::Complete, Some(output), None))
    }

    async fn fail(
        &self,
        lease: &LeaseToken,
        locals: &[NewEntry],
        failure: RunFailure,
    ) -> Result<(), ZaaminError> {
        let failure = failure.storable();
        self.tx(|tx| tx.finish(lease, locals, &RunEvent::Fail, None, Some(failure)))
    }

    async fn finish_cancelled(
        &self,
        lease: &LeaseToken,
        locals: &[NewEntry],
    ) -> Result<(), ZaaminError> {
        self.tx(|tx| tx.finish(lease, locals, &RunEvent::FinishCancelled, None, None))
    }

    async fn block(&self, lease: &LeaseToken, reason: &BlockReason) -> Result<(), ZaaminError> {
        self.tx(|tx| tx.block(lease, reason))
    }

    async fn sweep_expired_promises(&self, limit: u32) -> Result<u64, ZaaminError> {
        self.tx(|tx| Ok(tx.sweep_expired_promises(limit)))
    }

    async fn mark_version_missing(
        &self,
        registered: &[WorkflowKey],
        worker_ttl_ms: u64,
        limit: u32,
    ) -> Result<u64, ZaaminError> {
        self.tx(|tx| tx.mark_version_missing(registered, worker_ttl_ms, limit))
    }

    async fn next_due_at(&self, after_ms: Option<i64>) -> Result<Option<i64>, ZaaminError> {
        self.tx(|tx| Ok(tx.next_due_at(after_ms)))
    }

    async fn store_now_ms(&self) -> Result<i64, ZaaminError> {
        Ok(self.clock.now_ms())
    }

    async fn upsert_schedule(&self, spec: ScheduleSpec) -> Result<ScheduleId, ZaaminError> {
        let spec = spec.normalized();
        self.tx(|tx| tx.upsert_schedule(spec))
    }

    async fn set_schedule_enabled(
        &self,
        id: &ScheduleId,
        enabled: bool,
    ) -> Result<(), ZaaminError> {
        self.tx(|tx| tx.set_schedule_enabled(id, enabled))
    }

    async fn delete_schedule(&self, id: &ScheduleId) -> Result<(), ZaaminError> {
        self.tx(|tx| tx.delete_schedule(id))
    }

    async fn list_schedules(&self) -> Result<Vec<ScheduleRecord>, ZaaminError> {
        self.tx(|tx| Ok(tx.list_schedules()))
    }

    async fn materialize_due_ticks(
        &self,
        current: &[WorkflowKey],
        limit: u32,
    ) -> Result<Vec<TickReport>, ZaaminError> {
        crate::ids::validate_keys(current)?;
        self.tx(|tx| tx.materialize_due_ticks(current, limit))
    }

    async fn delete_terminal_before(&self, cutoff_ms: i64, limit: u32) -> Result<u64, ZaaminError> {
        self.tx(|tx| Ok(tx.delete_terminal_before(cutoff_ms, limit)))
    }

    async fn heartbeat_worker(&self, info: &WorkerInfo) -> Result<(), ZaaminError> {
        self.tx(|tx| tx.heartbeat_worker(info))
    }

    async fn stop_worker(&self, worker: &WorkerId) -> Result<(), ZaaminError> {
        self.tx(|tx| {
            tx.stop_worker(worker);
            Ok(())
        })
    }
}
