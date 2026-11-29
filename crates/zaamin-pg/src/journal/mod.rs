//! `PgJournal`: [`JournalStore`] on PostgreSQL (spec 01 §10).
//!
//! Every method is one or more short `READ COMMITTED` transactions (spec 01 §10.2); fenced methods follow the
//! template of §10.4. Deadlocks, serialization failures and lock-order restarts are retried up to five times.
//! Writes that make a run claimable `pg_notify('zaamin_wake', run_id)` in the same transaction and, after commit,
//! publish the hint through the optional publisher (§11).

mod common;
mod finalize;
mod locks;
mod maintenance;
mod promises;
mod runs;
mod schedules;
mod steps;

use std::sync::Arc;

use sqlx::PgPool;
use zaamin_core::{
    AwaitOutcome, BlockReason, CancelOutcome, ClaimedRun, EnqueueOutcome, EnqueueRequest, IdGen,
    JournalEntry, JournalStore, LeaseToken, LockOutcome, NewEntry, PromiseRecord,
    PromiseSettlement, Rejection, RenewOutcome, ResolveOutcome, RetryOutcome, RunFailure,
    RunFilter, RunId, RunRecord, ScheduleId, ScheduleRecord, ScheduleSpec, StartOutcome,
    StepFailure, TickReport, TimerOutcome, WakeSignal, WorkerId, WorkerInfo, WorkflowKey,
    ZaaminError, limits,
};

use crate::rows::{self, PROMISE_COLS, to_i64};
use crate::tx::with_tx;
use finalize::Terminal;

/// The PostgreSQL journal store over schema `zaamin`.
#[derive(Clone)]
pub struct PgJournal {
    pool: PgPool,
    ids: Arc<dyn IdGen>,
    publisher: Option<Arc<dyn WakeSignal>>,
    payload_max: u32,
}

impl std::fmt::Debug for PgJournal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PgJournal")
            .field("publisher", &self.publisher.is_some())
            .field("payload_max_bytes", &self.payload_max)
            .finish_non_exhaustive()
    }
}

impl PgJournal {
    /// A store over `pool` (the app role suffices: DML only). `ids` generates the run ids and schedule ids the
    /// caller did not choose. The payload limit is [`limits::DEFAULT_PAYLOAD_MAX_BYTES`] until
    /// [`PgJournal::with_payload_max`] changes it.
    #[must_use]
    pub fn new(pool: PgPool, ids: Arc<dyn IdGen>) -> Self {
        Self {
            pool,
            ids,
            publisher: None,
            payload_max: limits::DEFAULT_PAYLOAD_MAX_BYTES,
        }
    }

    /// Sets the largest serialized payload the store accepts (run inputs, promise values and run outputs), in
    /// bytes. Use the worker's `WorkerConfig::payload_max_bytes` (daromadar: `[zaamin] payload_max`), so that
    /// the engine and the store apply the same limit.
    #[must_use]
    pub fn with_payload_max(mut self, max_bytes: u32) -> Self {
        self.payload_max = max_bytes;
        self
    }

    /// Also publishes every wake hint through `publisher` after commit (out-of-band signals such as Valkey,
    /// spec 01 §11). PostgreSQL NOTIFY is sent either way.
    #[must_use]
    pub fn with_publisher(mut self, publisher: Arc<dyn WakeSignal>) -> Self {
        self.publisher = Some(publisher);
        self
    }

    /// The pool the store uses.
    #[must_use]
    pub fn pool(&self) -> &PgPool {
        &self.pool
    }

    fn fresh_run_id(&self) -> RunId {
        RunId(self.ids.new_uuid())
    }
}

/// `lease_ms` as `BIGINT`.
fn lease_ms(ms: u64) -> Result<i64, ZaaminError> {
    to_i64("lease_ms", ms).map_err(|_| ZaaminError::InvalidConfig { field: "lease_ms" })
}

/// The external checks of `resolve_promise` / `reject_promise`: promise name rules (reserved `zaamin:` / `child:`
/// prefixes included, like `PromiseResolver`) and the resolver label length.
fn check_settlement_input(name: &str, by: &str) -> Result<(), ZaaminError> {
    limits::validate_user_promise_name(name)?;
    limits::validate_settled_by(by)
}

#[async_trait::async_trait]
impl JournalStore for PgJournal {
    async fn enqueue(&self, req: EnqueueRequest) -> Result<EnqueueOutcome, ZaaminError> {
        runs::validate_request(&req, self.payload_max)?;
        let (id, generated) = match req.run_id {
            Some(id) => (id, false),
            None => (self.fresh_run_id(), true),
        };
        with_tx!(self, "enqueue", |tx| runs::enqueue_in_tx(
            &mut tx, &req, id, generated
        )
        .await)
    }

    async fn get_run(&self, run_id: &RunId) -> Result<Option<RunRecord>, ZaaminError> {
        with_tx!(self, "get_run", |tx| runs::get_run(&mut tx, *run_id).await)
    }

    async fn list_runs(&self, filter: &RunFilter) -> Result<Vec<RunRecord>, ZaaminError> {
        with_tx!(self, "list_runs", |tx| runs::list_runs(&mut tx, filter)
            .await)
    }

    async fn load_journal_unfenced(
        &self,
        run_id: &RunId,
    ) -> Result<Vec<JournalEntry>, ZaaminError> {
        with_tx!(self, "load_journal_unfenced", |tx| runs::journal(
            &mut tx, *run_id
        )
        .await)
    }

    async fn cancel_run(&self, run_id: &RunId, reason: &str) -> Result<CancelOutcome, ZaaminError> {
        let reason = limits::strip_nul(reason);
        with_tx!(self, "cancel_run", |tx| finalize::cancel(
            &mut tx, *run_id, &reason
        )
        .await)
    }

    async fn requeue_blocked(&self, run_id: &RunId) -> Result<(), ZaaminError> {
        with_tx!(self, "requeue_blocked", |tx| runs::requeue_blocked(
            &mut tx, *run_id
        )
        .await)
    }

    async fn requeue_version_missing(
        &self,
        registered: &[WorkflowKey],
    ) -> Result<u64, ZaaminError> {
        with_tx!(self, "requeue_version_missing", |tx| {
            runs::requeue_version_missing(&mut tx, registered).await
        })
    }

    async fn resolve_promise(
        &self,
        run_id: &RunId,
        name: &str,
        value: serde_json::Value,
        by: &str,
    ) -> Result<ResolveOutcome, ZaaminError> {
        check_settlement_input(name, by)?;
        limits::check_payload("promise_value", &value, self.payload_max)?;
        let s = PromiseSettlement::Resolved(value);
        with_tx!(self, "resolve_promise", |tx| {
            promises::resolve(&mut tx, *run_id, name, &s, by).await
        })
    }

    async fn reject_promise(
        &self,
        run_id: &RunId,
        name: &str,
        rejection: Rejection,
        by: &str,
    ) -> Result<ResolveOutcome, ZaaminError> {
        check_settlement_input(name, by)?;
        limits::validate_failure_code(&rejection.code)?;
        let s = PromiseSettlement::Rejected(Rejection {
            message: limits::truncate_message(&rejection.message),
            ..rejection
        });
        with_tx!(self, "reject_promise", |tx| {
            promises::resolve(&mut tx, *run_id, name, &s, by).await
        })
    }

    async fn get_promise(
        &self,
        run_id: &RunId,
        name: &str,
    ) -> Result<Option<PromiseRecord>, ZaaminError> {
        with_tx!(self, "get_promise", |tx| {
            let sql = format!(
                "SELECT {PROMISE_COLS} FROM zaamin.promises WHERE run_id = $1 AND name = $2"
            );
            match sqlx::query(sqlx::AssertSqlSafe(sql))
                .bind(run_id.0)
                .bind(name)
                .fetch_optional(tx.conn())
                .await
            {
                Ok(row) => row.as_ref().map(rows::promise_record).transpose(),
                Err(e) => Err(e.into()),
            }
        })
    }

    async fn claim(
        &self,
        worker: &WorkerId,
        registered: &[WorkflowKey],
        max: u32,
        lease_ms_: u64,
    ) -> Result<Vec<ClaimedRun>, ZaaminError> {
        worker.validate()?;
        let ms = lease_ms(lease_ms_)?;
        if max == 0 || registered.is_empty() {
            return Ok(Vec::new());
        }
        with_tx!(self, "claim", |tx| runs::claim(
            &mut tx, worker, registered, max, ms
        )
        .await)
    }

    async fn renew(&self, lease: &LeaseToken, lease_ms_: u64) -> Result<RenewOutcome, ZaaminError> {
        let ms = lease_ms(lease_ms_)?;
        with_tx!(self, "renew", |tx| runs::renew(&mut tx, lease, ms).await)
    }

    async fn load_journal(&self, lease: &LeaseToken) -> Result<Vec<JournalEntry>, ZaaminError> {
        with_tx!(self, "load_journal", |tx| runs::load_journal(
            &mut tx, lease
        )
        .await)
    }

    async fn release_lease(&self, lease: &LeaseToken) -> Result<(), ZaaminError> {
        with_tx!(self, "release_lease", |tx| runs::release_lease(
            &mut tx, lease
        )
        .await)
    }

    async fn expire_worker_leases(&self, workers: &[WorkerId]) -> Result<u64, ZaaminError> {
        if workers.is_empty() {
            return Ok(0);
        }
        with_tx!(self, "expire_worker_leases", |tx| {
            runs::expire_worker_leases(&mut tx, workers).await
        })
    }

    async fn commit_entries(
        &self,
        lease: &LeaseToken,
        locals: &[NewEntry],
    ) -> Result<(), ZaaminError> {
        with_tx!(self, "commit_entries", |tx| steps::commit_entries(
            &mut tx, lease, locals
        )
        .await)
    }

    async fn record_step_started(
        &self,
        lease: &LeaseToken,
        locals: &[NewEntry],
        entry: NewEntry,
    ) -> Result<StartOutcome, ZaaminError> {
        with_tx!(self, "record_step_started", |tx| {
            steps::record_started(&mut tx, lease, locals, &entry).await
        })
    }

    async fn record_step_result(
        &self,
        lease: &LeaseToken,
        locals: &[NewEntry],
        entry: NewEntry,
        failure: Option<StepFailure>,
    ) -> Result<(), ZaaminError> {
        if let Some(out) = &entry.output {
            limits::check_storable("step_output", out)?;
        }
        let failure = failure.map(StepFailure::storable);
        with_tx!(self, "record_step_result", |tx| {
            steps::record_result(&mut tx, lease, locals, &entry, failure.clone()).await
        })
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
        with_tx!(self, "record_step_retry", |tx| {
            steps::record_retry(
                &mut tx,
                lease,
                locals,
                &entry,
                last_error.clone(),
                retry_at_ms,
                park,
            )
            .await
        })
    }

    async fn mark_indeterminate(
        &self,
        lease: &LeaseToken,
        locals: &[NewEntry],
        seq: u32,
    ) -> Result<(), ZaaminError> {
        with_tx!(self, "mark_indeterminate", |tx| {
            steps::mark_indeterminate(&mut tx, lease, locals, seq).await
        })
    }

    async fn park_timer(
        &self,
        lease: &LeaseToken,
        locals: &[NewEntry],
        entry: NewEntry,
        wake_at_ms: i64,
    ) -> Result<TimerOutcome, ZaaminError> {
        with_tx!(self, "park_timer", |tx| {
            steps::park_timer(&mut tx, lease, locals, &entry, wake_at_ms).await
        })
    }

    async fn promise_create(
        &self,
        lease: &LeaseToken,
        locals: &[NewEntry],
        entry: NewEntry,
        deadline_at_ms: Option<i64>,
    ) -> Result<Option<PromiseSettlement>, ZaaminError> {
        with_tx!(self, "promise_create", |tx| {
            promises::create(&mut tx, lease, locals, &entry, deadline_at_ms).await
        })
    }

    async fn promise_await(
        &self,
        lease: &LeaseToken,
        locals: &[NewEntry],
        entry: NewEntry,
        deadline_at_ms: Option<i64>,
    ) -> Result<AwaitOutcome, ZaaminError> {
        with_tx!(self, "promise_await", |tx| {
            promises::await_promise(&mut tx, lease, locals, &entry, deadline_at_ms).await
        })
    }

    async fn promise_peek(
        &self,
        lease: &LeaseToken,
        locals: &[NewEntry],
        entry: NewEntry,
    ) -> Result<Option<PromiseSettlement>, ZaaminError> {
        with_tx!(self, "promise_peek", |tx| promises::peek(
            &mut tx, lease, locals, &entry
        )
        .await)
    }

    async fn lock_acquire(
        &self,
        lease: &LeaseToken,
        locals: &[NewEntry],
        entry: NewEntry,
        key: &str,
    ) -> Result<LockOutcome, ZaaminError> {
        limits::validate_lock_key(key)?;
        with_tx!(self, "lock_acquire", |tx| locks::acquire(
            &mut tx, lease, locals, &entry, key
        )
        .await)
    }

    async fn lock_release(
        &self,
        lease: &LeaseToken,
        locals: &[NewEntry],
        entry: NewEntry,
        key: &str,
    ) -> Result<(), ZaaminError> {
        limits::validate_lock_key(key)?;
        with_tx!(self, "lock_release", |tx| locks::release(
            &mut tx, lease, locals, &entry, key
        )
        .await)
    }

    async fn enqueue_child(
        &self,
        lease: &LeaseToken,
        locals: &[NewEntry],
        entry: NewEntry,
        req: EnqueueRequest,
    ) -> Result<RunId, ZaaminError> {
        runs::validate_request(&req, self.payload_max)?;
        let (id, generated) = match req.run_id {
            Some(id) => (id, false),
            None => (self.fresh_run_id(), true),
        };
        with_tx!(self, "enqueue_child", |tx| {
            runs::enqueue_child(&mut tx, lease, locals, &entry, &req, id, generated).await
        })
    }

    async fn complete(
        &self,
        lease: &LeaseToken,
        locals: &[NewEntry],
        output: serde_json::Value,
    ) -> Result<(), ZaaminError> {
        limits::check_payload("output", &output, self.payload_max)?;
        let t = Terminal::Completed(output);
        with_tx!(self, "complete", |tx| finalize::finish(
            &mut tx, lease, locals, &t
        )
        .await)
    }

    async fn fail(
        &self,
        lease: &LeaseToken,
        locals: &[NewEntry],
        failure: RunFailure,
    ) -> Result<(), ZaaminError> {
        let t = Terminal::Failed(failure.storable());
        with_tx!(self, "fail", |tx| finalize::finish(
            &mut tx, lease, locals, &t
        )
        .await)
    }

    async fn finish_cancelled(
        &self,
        lease: &LeaseToken,
        locals: &[NewEntry],
    ) -> Result<(), ZaaminError> {
        with_tx!(self, "finish_cancelled", |tx| {
            finalize::finish(&mut tx, lease, locals, &Terminal::Cancelled).await
        })
    }

    async fn block(&self, lease: &LeaseToken, reason: &BlockReason) -> Result<(), ZaaminError> {
        with_tx!(self, "block", |tx| runs::block(&mut tx, lease, reason)
            .await)
    }

    async fn sweep_expired_promises(&self, limit: u32) -> Result<u64, ZaaminError> {
        let due = with_tx!(self, "sweep_expired_promises", |tx| {
            maintenance::expired_promises(&mut tx, limit).await
        })?;
        let mut n = 0;
        for (run, name) in &due {
            let settled = with_tx!(self, "sweep_expired_promises", |tx| {
                promises::sweep_one(&mut tx, *run, name).await
            })?;
            n += u64::from(settled);
        }
        Ok(n)
    }

    async fn mark_version_missing(
        &self,
        registered: &[WorkflowKey],
        limit: u32,
    ) -> Result<u64, ZaaminError> {
        with_tx!(self, "mark_version_missing", |tx| {
            maintenance::mark_version_missing(&mut tx, registered, limit).await
        })
    }

    async fn next_due_at(&self) -> Result<Option<i64>, ZaaminError> {
        with_tx!(self, "next_due_at", |tx| maintenance::next_due_at(&mut tx)
            .await)
    }

    async fn store_now_ms(&self) -> Result<i64, ZaaminError> {
        with_tx!(self, "store_now_ms", |tx| common::store_now(&mut tx).await)
    }

    async fn upsert_schedule(&self, spec: ScheduleSpec) -> Result<ScheduleId, ZaaminError> {
        spec.validate()?;
        let new_id = ScheduleId(self.ids.new_uuid());
        with_tx!(self, "upsert_schedule", |tx| schedules::upsert(
            &mut tx, &spec, new_id
        )
        .await)
    }

    async fn set_schedule_enabled(
        &self,
        id: &ScheduleId,
        enabled: bool,
    ) -> Result<(), ZaaminError> {
        with_tx!(self, "set_schedule_enabled", |tx| {
            schedules::set_enabled(&mut tx, *id, enabled).await
        })
    }

    async fn delete_schedule(&self, id: &ScheduleId) -> Result<(), ZaaminError> {
        with_tx!(self, "delete_schedule", |tx| schedules::delete(
            &mut tx, *id
        )
        .await)
    }

    async fn list_schedules(&self) -> Result<Vec<ScheduleRecord>, ZaaminError> {
        with_tx!(self, "list_schedules", |tx| schedules::list(&mut tx).await)
    }

    async fn materialize_due_ticks(
        &self,
        current: &[WorkflowKey],
        limit: u32,
    ) -> Result<Vec<TickReport>, ZaaminError> {
        let names: Vec<String> = current.iter().map(|k| k.name.clone()).collect();
        let (due, left) = with_tx!(self, "materialize_due_ticks", |tx| {
            schedules::due_candidates(&mut tx, &names, limit).await
        })?;
        let mut out = Vec::new();
        for id in due {
            let ids: &dyn IdGen = &*self.ids;
            let report = with_tx!(self, "materialize_due_ticks", |tx| {
                schedules::materialize_one(&mut tx, id, current, ids).await
            })?;
            out.extend(report);
        }
        out.extend(left);
        Ok(out)
    }

    async fn delete_terminal_before(&self, cutoff_ms: i64, limit: u32) -> Result<u64, ZaaminError> {
        with_tx!(self, "delete_terminal_before", |tx| {
            maintenance::delete_terminal_before(&mut tx, cutoff_ms, limit).await
        })
    }

    async fn heartbeat_worker(&self, info: &WorkerInfo) -> Result<(), ZaaminError> {
        with_tx!(self, "heartbeat_worker", |tx| maintenance::heartbeat(
            &mut tx, info
        )
        .await)
    }

    async fn stop_worker(&self, worker: &WorkerId) -> Result<(), ZaaminError> {
        with_tx!(self, "stop_worker", |tx| maintenance::stop_worker(
            &mut tx, worker
        )
        .await)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn input_checks() {
        assert_eq!(lease_ms(30_000), Ok(30_000));
        assert_eq!(
            lease_ms(u64::MAX),
            Err(ZaaminError::InvalidConfig { field: "lease_ms" })
        );
        assert!(check_settlement_input("approval", "console:actor:1").is_ok());
        assert!(check_settlement_input("", "x").is_err());
        assert_eq!(
            check_settlement_input("child:x", "t"),
            Err(ZaaminError::ReservedName)
        );
        assert!(check_settlement_input("p", &"b".repeat(129)).is_err());
    }
}
