//! The tables of `MemJournal` and the transaction logic over them.
//!
//! Every operation is a method of [`Tx`], which holds the whole state mutably (the store mutex is held by the
//! caller), the store clock reading and the hints to publish after "commit". Each method validates everything
//! first and only then mutates, so an `Err` leaves the state unchanged (a rolled-back transaction). The decisions
//! come from [`crate::state`]; this file only applies them to rows.

use std::collections::{BTreeMap, BTreeSet};

use crate::cron::{self, CronExpr, FiredTick, ScheduleRecord, ScheduleSpec, TickPlan, TickReport};
use crate::error::{LeaseLostReason, ZaaminError};
use crate::ids::{LeaseToken, RunId, ScheduleId, WorkerId, WorkflowKey};
use crate::inject::IdGen;
use crate::interrupt::BlockReason;
use crate::limits;
use crate::promise::PromiseSettlement;
use crate::state::{
    self, AcquireDecision, AwaitDecision, EnqueueDecision, EntryKind, EntryState, ExistingRun,
    KeyLock, LeaseEffect, NextWake, PromiseState, PromiseView, ResolveDecision, RunEvent,
    RunPresence, RunState, RunStatus, RunTransition, TransitionOutcome, WaitKind,
};
use crate::step::StepFailure;
use crate::store::{
    AwaitOutcome, CancelOutcome, ClaimedRun, EnqueueOutcome, EnqueueRequest, JournalEntry,
    LockOutcome, NewEntry, PromiseCreated, PromiseRecord, RenewOutcome, ResolveOutcome,
    RetryOutcome, RunFilter, RunRecord, ScheduledTick, StartOutcome, TimerOutcome, WorkerInfo,
    run_input_digest,
};
use crate::workflow::RunFailure;

/// `settled_by` of deadline settlements.
pub(super) const BY_DEADLINE: &str = "zaamin:deadline";
/// `settled_by` of promises cancelled at their run's terminal transition.
pub(super) const BY_TERMINAL: &str = "zaamin:terminal";
/// `settled_by` of a parent's `child:{name}` promise settled by the child's terminal transition.
pub(super) const BY_CHILD: &str = "zaamin:child";
/// Tries before an `IdGen` that keeps returning used ids is reported as `Corrupt`.
const ID_ATTEMPTS: usize = 64;
/// `cancel_reason` of children cancelled with their parent.
pub(super) const REASON_PARENT_TERMINAL: &str = "parent_terminal";

/// One run row with its cascading children (journal and promises).
#[derive(Debug, Clone)]
pub(super) struct RunRow {
    pub(super) rec: RunRecord,
    pub(super) journal: BTreeMap<u32, JournalEntry>,
    pub(super) promises: BTreeMap<String, PromiseRecord>,
}

/// One schedule row with its parsed expression.
#[derive(Debug, Clone)]
pub(super) struct ScheduleRow {
    pub(super) rec: ScheduleRecord,
    pub(super) expr: CronExpr,
}

/// One row of the workers table.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct WorkerRow {
    pub(super) info: WorkerInfo,
    pub(super) started_at_ms: i64,
    pub(super) last_seen_at_ms: i64,
    pub(super) stopped_at_ms: Option<i64>,
}

/// The writes of one schedule's materialization, with every fallible part done.
struct StagedTicks {
    schedule_id: ScheduleId,
    plan: TickPlan,
    fired: Vec<FiredTick>,
    /// The runs to insert, with their ids.
    runs: Vec<(RunId, EnqueueRequest)>,
}

/// Every table of the store.
#[derive(Debug, Default)]
pub(super) struct MemState {
    pub(super) runs: BTreeMap<RunId, RunRow>,
    /// Unique index on `idempotency_key`.
    pub(super) keys: BTreeMap<String, RunId>,
    /// Lock rows and FIFO waiter rows per key (idle keys are removed).
    pub(super) locks: BTreeMap<String, KeyLock>,
    pub(super) schedules: BTreeMap<ScheduleId, ScheduleRow>,
    pub(super) workers: BTreeMap<WorkerId, WorkerRow>,
    /// The last run incarnation handed out (a store-wide counter that never repeats, spec 01 §8).
    pub(super) last_incarnation: i64,
}

/// One "transaction": the state, the store clock and the hints to emit after commit.
pub(super) struct Tx<'a> {
    pub(super) st: &'a mut MemState,
    pub(super) now: i64,
    pub(super) ids: &'a dyn IdGen,
    /// `None`: a hint without a run (a schedule changed).
    pub(super) hints: Vec<Option<RunId>>,
    /// The store's payload limit (`MemJournal::new_with_payload_max`).
    pub(super) payload_max: u32,
}

fn add_ms(t: i64, ms: u64) -> i64 {
    t.saturating_add(i64::try_from(ms).unwrap_or(i64::MAX))
}

fn lost(reason: LeaseLostReason) -> ZaaminError {
    ZaaminError::LeaseLost { reason }
}

fn conflict(seq: u32) -> ZaaminError {
    ZaaminError::JournalConflict { seq }
}

fn to_json<T: serde::Serialize>(
    what: &'static str,
    v: &T,
) -> Result<serde_json::Value, ZaaminError> {
    serde_json::to_value(v).map_err(|e| ZaaminError::codec(what, &e))
}

/// The row of `e` as first written by the lease at `epoch`.
fn journal_entry(e: &NewEntry, now: i64, epoch: i64) -> JournalEntry {
    JournalEntry {
        seq: e.seq,
        kind: e.kind,
        name: e.name.clone(),
        input_hash: e.input_hash,
        state: e.state,
        output: e.output.clone().map(limits::normalized_json),
        attempt: e.attempt,
        failure: None,
        retry_at_ms: None,
        wake_at_ms: None,
        started_at_ms: None,
        recorded_at_ms: now,
        lease_epoch: epoch,
    }
}

fn same_op(e: &NewEntry, x: &JournalEntry) -> bool {
    e.kind == x.kind && e.name == x.name && e.input_hash == x.input_hash
}

fn run_state(r: &RunRecord) -> RunState {
    RunState {
        status: r.status,
        wait_kind: r.wait_kind,
        wait_ref: r.wait_ref.clone(),
        cancel_requested: r.cancel_requested_at_ms.is_some(),
    }
}

fn existing_run(r: &RunRecord) -> ExistingRun {
    ExistingRun {
        run_id: r.run_id,
        workflow_name: r.workflow.name.clone(),
        input_digest: r.input_digest,
        idempotency_key: r.idempotency_key.clone(),
        status: r.status,
    }
}

fn view(p: &PromiseRecord) -> PromiseView {
    PromiseView {
        state: p.state,
        value_digest: p.settlement.as_ref().map(PromiseSettlement::digest),
        deadline_at_ms: p.deadline_at_ms,
    }
}

fn settle_row(p: &mut PromiseRecord, s: PromiseSettlement, by: &str, now: i64) {
    p.state = s.state();
    p.settlement = Some(s);
    p.settled_at_ms = Some(now);
    p.settled_by = Some(by.to_owned());
}

/// Writes the columns a [`RunTransition`] describes. `due` feeds `NextWake::Due`; `grant` = (worker, lease ms)
/// feeds `LeaseEffect::Grant` / `Extend`. Returns whether a hint is due.
fn apply_transition(
    rec: &mut RunRecord,
    t: &RunTransition,
    now: i64,
    due: Option<i64>,
    grant: Option<(&WorkerId, u64)>,
) -> bool {
    if matches!(
        t.outcome,
        TransitionOutcome::NoChange | TransitionOutcome::AlreadyTerminal
    ) {
        return false;
    }
    rec.status = t.to;
    rec.wait_kind = t.wait_kind;
    rec.wait_ref.clone_from(&t.wait_ref);
    match t.lease {
        LeaseEffect::Grant => {
            if let Some((worker, ms)) = grant {
                rec.lease_epoch += 1;
                rec.lease_worker_id = Some(worker.clone());
                rec.lease_expires_at_ms = Some(add_ms(now, ms));
                rec.claim_count = rec.claim_count.saturating_add(1);
                rec.started_at_ms.get_or_insert(now);
            }
        }
        LeaseEffect::Extend => {
            if let Some((_, ms)) = grant {
                rec.lease_expires_at_ms = Some(add_ms(now, ms));
            }
        }
        LeaseEffect::Keep => {}
        LeaseEffect::Clear => {
            rec.lease_worker_id = None;
            rec.lease_expires_at_ms = None;
        }
    }
    match t.next_wake {
        NextWake::Now => rec.next_wake_at_ms = Some(now),
        NextWake::LeaseExpiry => rec.next_wake_at_ms = rec.lease_expires_at_ms,
        NextWake::Due => rec.next_wake_at_ms = due,
        NextWake::Clear => rec.next_wake_at_ms = None,
        NextWake::Keep => {}
    }
    if t.reclaim {
        rec.reclaim_count = rec.reclaim_count.saturating_add(1);
    }
    rec.updated_at_ms = now;
    t.hint
}

impl Tx<'_> {
    fn emit(&mut self, run: RunId) {
        self.hints.push(Some(run));
    }

    fn run(&self, id: &RunId) -> Option<&RunRow> {
        self.st.runs.get(id)
    }

    // ---- fencing, locals and entries ----

    /// The fence of spec 01 §8: `running`, same epoch and worker, lease not expired by the store clock. Returns
    /// whether a cancel was requested.
    pub(super) fn fence(&self, lease: &LeaseToken) -> Result<bool, ZaaminError> {
        let rec = &self
            .run(&lease.run_id)
            .ok_or(lost(LeaseLostReason::NotRunning))?
            .rec;
        if rec.status != RunStatus::Running {
            return Err(lost(LeaseLostReason::NotRunning));
        }
        if rec.lease_epoch != lease.epoch
            || rec.incarnation != lease.incarnation
            || rec.lease_worker_id.as_ref() != Some(&lease.worker_id)
        {
            return Err(lost(LeaseLostReason::EpochMismatch));
        }
        if !rec.lease_expires_at_ms.is_some_and(|e| e > self.now) {
            return Err(lost(LeaseLostReason::Expired));
        }
        Ok(rec.cancel_requested_at_ms.is_some())
    }

    fn journal(&self, run: &RunId) -> Option<&BTreeMap<u32, JournalEntry>> {
        self.run(run).map(|r| &r.journal)
    }

    /// Local entries must not conflict with stored rows, with each other or with the operation's own entry.
    fn check_locals(
        &self,
        run: &RunId,
        locals: &[NewEntry],
        main_seq: Option<u32>,
    ) -> Result<(), ZaaminError> {
        let journal = self.journal(run);
        for (i, e) in locals.iter().enumerate() {
            e.check_local()?;
            if main_seq == Some(e.seq) {
                return Err(conflict(e.seq));
            }
            if let Some(x) = journal.and_then(|j| j.get(&e.seq))
                && !e.matches(x)
            {
                return Err(conflict(e.seq));
            }
            if locals[..i].iter().any(|p| p.seq == e.seq && p != e) {
                return Err(conflict(e.seq));
            }
        }
        Ok(())
    }

    fn apply_locals(&mut self, lease: &LeaseToken, locals: &[NewEntry]) {
        let now = self.now;
        if let Some(row) = self.st.runs.get_mut(&lease.run_id) {
            for e in locals {
                row.journal
                    .entry(e.seq)
                    .or_insert_with(|| journal_entry(e, now, lease.epoch));
            }
        }
    }

    /// The stored row at `entry.seq` when it is the same operation (kind, name, input hash); `JournalConflict`
    /// when a different operation is stored there.
    fn same_entry(
        &self,
        run: &RunId,
        entry: &NewEntry,
    ) -> Result<Option<JournalEntry>, ZaaminError> {
        match self.journal(run).and_then(|j| j.get(&entry.seq)) {
            None => Ok(None),
            Some(x) if same_op(entry, x) => Ok(Some(x.clone())),
            Some(_) => Err(conflict(entry.seq)),
        }
    }

    /// Inserts `entry` (as `state`, with `output`) or updates the stored row's state and output.
    fn put_entry(
        &mut self,
        lease: &LeaseToken,
        entry: &NewEntry,
        state: EntryState,
        output: Option<serde_json::Value>,
    ) -> Option<&mut JournalEntry> {
        let now = self.now;
        let row = self.st.runs.get_mut(&lease.run_id)?;
        let e = row
            .journal
            .entry(entry.seq)
            .or_insert_with(|| journal_entry(entry, now, lease.epoch));
        e.state = state;
        e.output = output;
        e.attempt = entry.attempt;
        e.recorded_at_ms = now;
        e.lease_epoch = lease.epoch;
        Some(e)
    }

    /// The shared kind rule of the kind-specific methods ([`state::require_entry`]).
    fn require_kind(entry: &NewEntry, kind: EntryKind) -> Result<(), ZaaminError> {
        state::require_entry(entry.kind, entry.state, kind, &[])
    }

    fn holds_any_lock(&self, run: RunId) -> bool {
        self.st
            .locks
            .values()
            .any(|l| l.holder().is_some_and(|(h, _)| h == run))
    }

    /// Applies a fenced transition to the leased run (park, release, terminal …).
    fn transition_leased(
        &mut self,
        run: &RunId,
        event: &RunEvent,
        due: Option<i64>,
    ) -> Result<RunTransition, ZaaminError> {
        let now = self.now;
        let row = self
            .st
            .runs
            .get_mut(run)
            .ok_or(lost(LeaseLostReason::NotRunning))?;
        let t = state::run_transition(&run_state(&row.rec), event)?;
        if apply_transition(&mut row.rec, &t, now, due, None) {
            self.emit(*run);
        }
        Ok(t)
    }

    // ---- runs: enqueue ----

    fn decide_enqueue(&self, req: &EnqueueRequest) -> EnqueueDecision {
        let digest = run_input_digest(&req.workflow.name, &req.input);
        let by_id = req
            .run_id
            .and_then(|id| self.run(&id))
            .map(|r| existing_run(&r.rec));
        let by_key = req
            .idempotency_key
            .as_ref()
            .and_then(|k| self.st.keys.get(k))
            .and_then(|id| self.run(id))
            .map(|r| existing_run(&r.rec));
        state::decide_enqueue_identity(
            req.run_id,
            req.idempotency_key.as_deref(),
            &req.workflow.name,
            &digest,
            by_id.as_ref(),
            by_key.as_ref(),
        )
    }

    /// A run id from the store's `IdGen` that no run uses (a generator that keeps colliding is `Corrupt`).
    fn fresh_run_id(&self) -> Result<RunId, ZaaminError> {
        self.fresh_run_id_besides(&BTreeSet::new())
    }

    /// [`Tx::fresh_run_id`], also different from the `reserved` ids that this transaction will insert.
    fn fresh_run_id_besides(&self, reserved: &BTreeSet<RunId>) -> Result<RunId, ZaaminError> {
        for _ in 0..ID_ATTEMPTS {
            let id = RunId(self.ids.new_uuid());
            if !id.0.is_nil() && !self.st.runs.contains_key(&id) && !reserved.contains(&id) {
                return Ok(id);
            }
        }
        Err(ZaaminError::Corrupt {
            what: "id_generator",
        })
    }

    /// The id an `Insert` decision uses: the caller's, or a fresh one.
    fn insert_id(&self, req: &EnqueueRequest) -> Result<RunId, ZaaminError> {
        req.run_id.map_or_else(|| self.fresh_run_id(), Ok)
    }

    /// Inserts a `queued` run with id `id` (the identity decision was `Insert`).
    fn insert_run(&mut self, id: RunId, req: EnqueueRequest) -> RunId {
        let now = self.now;
        self.st.last_incarnation = self.st.last_incarnation.saturating_add(1);
        let rec = RunRecord {
            run_id: id,
            input_digest: run_input_digest(&req.workflow.name, &req.input),
            workflow: req.workflow,
            status: RunStatus::Queued,
            wait_kind: None,
            wait_ref: None,
            priority: req.priority,
            idempotency_key: req.idempotency_key.clone(),
            input: req.input,
            output: None,
            failure: None,
            block_detail: None,
            labels: req.labels,
            parent_run_id: req.parent.as_ref().map(|p| p.parent_run_id),
            parent_promise: req.parent.as_ref().map(|p| p.promise_name.clone()),
            cancel_with_parent: req.parent.as_ref().is_none_or(|p| p.cancel_with_parent),
            schedule_id: req.schedule.map(|s| s.schedule_id),
            scheduled_for_ms: req.schedule.map(|s| s.tick_ms),
            next_wake_at_ms: Some(state::enqueue_next_wake_at(now, req.not_before_ms)),
            lease_epoch: 0,
            incarnation: self.st.last_incarnation,
            lease_worker_id: None,
            lease_expires_at_ms: None,
            claim_count: 0,
            reclaim_count: 0,
            cancel_requested_at_ms: None,
            cancel_reason: None,
            created_at_ms: now,
            updated_at_ms: now,
            started_at_ms: None,
            finished_at_ms: None,
        };
        if let Some(k) = req.idempotency_key {
            self.st.keys.insert(k, id);
        }
        self.st.runs.insert(
            id,
            RunRow {
                rec,
                journal: BTreeMap::new(),
                promises: BTreeMap::new(),
            },
        );
        self.emit(id);
        id
    }

    pub(super) fn enqueue(&mut self, req: EnqueueRequest) -> Result<EnqueueOutcome, ZaaminError> {
        req.validate_external(self.payload_max)?;
        match self.decide_enqueue(&req) {
            EnqueueDecision::Insert => {
                let id = self.insert_id(&req)?;
                Ok(EnqueueOutcome::Created(self.insert_run(id, req)))
            }
            EnqueueDecision::Existing { run_id, status } => {
                Ok(EnqueueOutcome::Existing { run_id, status })
            }
            EnqueueDecision::Conflict { existing } => {
                Err(ZaaminError::IdempotencyConflict { existing })
            }
        }
    }

    // ---- runs: inspection and admin ----

    pub(super) fn get_run(&self, id: &RunId) -> Option<RunRecord> {
        self.run(id).map(|r| r.rec.clone())
    }

    pub(super) fn list_runs(&self, filter: &RunFilter) -> Vec<RunRecord> {
        let mut v: Vec<RunRecord> = self
            .st
            .runs
            .values()
            .filter(|r| filter.matches(&r.rec))
            .map(|r| r.rec.clone())
            .collect();
        v.sort_by_key(|r| (r.created_at_ms, r.run_id));
        if let Some(n) = filter.limit {
            v.truncate(usize::try_from(n).unwrap_or(usize::MAX));
        }
        v
    }

    pub(super) fn journal_of(&self, id: &RunId) -> Vec<JournalEntry> {
        self.journal(id)
            .map(|j| j.values().cloned().collect())
            .unwrap_or_default()
    }

    pub(super) fn cancel_run(
        &mut self,
        id: &RunId,
        reason: &str,
    ) -> Result<CancelOutcome, ZaaminError> {
        let now = self.now;
        let row = self
            .st
            .runs
            .get_mut(id)
            .ok_or(ZaaminError::RunNotFound { run_id: *id })?;
        let t = state::run_transition(&run_state(&row.rec), &RunEvent::Cancel)?;
        match t.outcome {
            TransitionOutcome::AlreadyTerminal => {
                Ok(CancelOutcome::AlreadyTerminal(row.rec.status))
            }
            TransitionOutcome::CancelRequested => {
                if row.rec.cancel_requested_at_ms.is_none() {
                    row.rec.cancel_requested_at_ms = Some(now);
                    row.rec.cancel_reason = Some(reason.to_owned());
                }
                row.rec.updated_at_ms = now;
                self.emit(*id);
                Ok(CancelOutcome::Requested)
            }
            _ => {
                row.rec.cancel_requested_at_ms.get_or_insert(now);
                row.rec
                    .cancel_reason
                    .get_or_insert_with(|| reason.to_owned());
                apply_transition(&mut row.rec, &t, now, None, None);
                self.finalize(*id);
                Ok(CancelOutcome::Finalized)
            }
        }
    }

    pub(super) fn requeue_blocked(&mut self, id: &RunId) -> Result<(), ZaaminError> {
        let now = self.now;
        let row = self
            .st
            .runs
            .get_mut(id)
            .ok_or(ZaaminError::RunNotFound { run_id: *id })?;
        let t = state::run_transition(&run_state(&row.rec), &RunEvent::Requeue)?;
        row.rec.block_detail = None;
        if apply_transition(&mut row.rec, &t, now, None, None) {
            self.emit(*id);
        }
        Ok(())
    }

    pub(super) fn requeue_version_missing(&mut self, registered: &[WorkflowKey]) -> u64 {
        let now = self.now;
        let mut n = 0;
        let mut woke = Vec::new();
        for row in self.st.runs.values_mut() {
            if row.rec.status != RunStatus::VersionMissing
                || !registered.contains(&row.rec.workflow)
            {
                continue;
            }
            if let Ok(t) =
                state::run_transition(&run_state(&row.rec), &RunEvent::RequeueVersionMissing)
            {
                row.rec.block_detail = None;
                if apply_transition(&mut row.rec, &t, now, None, None) {
                    woke.push(Some(row.rec.run_id));
                }
                n += 1;
            }
        }
        self.hints.extend(woke);
        n
    }

    // ---- promises (external) ----

    /// Settles `(run, name)` with `s` under the first-write-wins rules ([`state::decide_resolve`]) and requeues the
    /// run if it is parked on the promise.
    fn settle(
        &mut self,
        run: &RunId,
        name: &str,
        s: PromiseSettlement,
        by: &str,
    ) -> Result<ResolveOutcome, ZaaminError> {
        let now = self.now;
        let Some(row) = self.st.runs.get_mut(run) else {
            return Err(ZaaminError::RunNotFound { run_id: *run });
        };
        let presence = if row.rec.status.is_terminal() {
            RunPresence::Terminal
        } else {
            RunPresence::NonTerminal
        };
        let existing = row.promises.get(name);
        let d = state::decide_resolve(presence, existing.map(view).as_ref(), &s.digest(), now);
        let out = match d {
            ResolveDecision::RunNotFound => return Err(ZaaminError::RunNotFound { run_id: *run }),
            ResolveDecision::RunTerminal => return Err(ZaaminError::RunTerminal { run_id: *run }),
            ResolveDecision::Duplicate => return Ok(ResolveOutcome::Duplicate),
            ResolveDecision::Conflict => {
                let existing = existing.and_then(|p| p.settlement.clone());
                return existing
                    .map(ResolveOutcome::Conflict)
                    .ok_or(ZaaminError::Corrupt {
                        what: "promise_settlement",
                    });
            }
            ResolveDecision::Insert => {
                let mut p = PromiseRecord {
                    run_id: *run,
                    name: name.to_owned(),
                    state: PromiseState::Pending,
                    settlement: None,
                    deadline_at_ms: None,
                    created_by_run: false,
                    created_at_ms: now,
                    settled_at_ms: None,
                    settled_by: None,
                };
                settle_row(&mut p, s, by, now);
                row.promises.insert(name.to_owned(), p);
                ResolveOutcome::Settled
            }
            ResolveDecision::Settle => {
                if let Some(p) = row.promises.get_mut(name) {
                    settle_row(p, s, by, now);
                }
                ResolveOutcome::Settled
            }
            ResolveDecision::TimeOut => {
                if let Some(p) = row.promises.get_mut(name) {
                    settle_row(p, PromiseSettlement::TimedOut, BY_DEADLINE, now);
                }
                ResolveOutcome::Conflict(PromiseSettlement::TimedOut)
            }
        };
        self.wake_promise_waiter(run, name);
        Ok(out)
    }

    /// `RunEvent::PromiseSettled`: requeues the run if it is parked on `name`.
    fn wake_promise_waiter(&mut self, run: &RunId, name: &str) {
        let now = self.now;
        if let Some(row) = self.st.runs.get_mut(run)
            && let Ok(t) = state::run_transition(
                &run_state(&row.rec),
                &RunEvent::PromiseSettled {
                    name: name.to_owned(),
                },
            )
            && apply_transition(&mut row.rec, &t, now, None, None)
        {
            self.emit(*run);
        }
    }

    pub(super) fn resolve_promise(
        &mut self,
        run: &RunId,
        name: &str,
        s: PromiseSettlement,
        by: &str,
    ) -> Result<ResolveOutcome, ZaaminError> {
        s.validate(name, by, self.payload_max)?;
        self.settle(run, name, s, by)
    }

    pub(super) fn get_promise(&self, run: &RunId, name: &str) -> Option<PromiseRecord> {
        self.run(run).and_then(|r| r.promises.get(name).cloned())
    }

    // ---- claim and lease ----

    pub(super) fn claim(
        &mut self,
        worker: &WorkerId,
        registered: &[WorkflowKey],
        max: u32,
        lease_ms: u64,
    ) -> Result<Vec<ClaimedRun>, ZaaminError> {
        worker.validate()?;
        crate::ids::validate_keys(registered)?;
        limits::validate_lease_ms(lease_ms)?;
        let now = self.now;
        // A cancel-requested run is claimable whatever its version: the worker finalizes it without a handler
        // (spec 01 §9.2 `execute` step 2), so no version sweep can strand the cancellation (and its locks).
        let mut due: Vec<(i16, i64, RunId)> = self
            .st
            .runs
            .values()
            .filter_map(|r| {
                let rec = &r.rec;
                let w = rec.next_wake_at_ms?;
                (w <= now
                    && matches!(
                        rec.status,
                        RunStatus::Queued | RunStatus::Waiting | RunStatus::Running
                    )
                    && (registered.contains(&rec.workflow) || rec.cancel_requested_at_ms.is_some()))
                .then_some((rec.priority, w, rec.run_id))
            })
            .collect();
        due.sort_by(|a, b| b.0.cmp(&a.0).then(a.1.cmp(&b.1)).then(a.2.cmp(&b.2)));
        due.truncate(usize::try_from(max).unwrap_or(usize::MAX));
        let mut out = Vec::with_capacity(due.len());
        for (_, _, id) in due {
            let Some(row) = self.st.runs.get_mut(&id) else {
                continue;
            };
            let t = state::run_transition(&run_state(&row.rec), &RunEvent::Claim)?;
            apply_transition(&mut row.rec, &t, now, None, Some((worker, lease_ms)));
            let rec = &row.rec;
            out.push(ClaimedRun {
                lease: LeaseToken {
                    run_id: id,
                    worker_id: worker.clone(),
                    epoch: rec.lease_epoch,
                    incarnation: rec.incarnation,
                },
                workflow: rec.workflow.clone(),
                input: rec.input.clone(),
                unreadable: false,
                lease_expires_at_ms: rec.lease_expires_at_ms.unwrap_or(now),
                db_now_ms: now,
                reclaim_count: rec.reclaim_count,
                cancel_requested: rec.cancel_requested_at_ms.is_some(),
                claim_count: rec.claim_count,
                labels: rec.labels.clone(),
                schedule: rec.schedule_id.zip(rec.scheduled_for_ms).map(
                    |(schedule_id, tick_ms)| ScheduledTick {
                        schedule_id,
                        tick_ms,
                    },
                ),
            });
        }
        Ok(out)
    }

    pub(super) fn renew(
        &mut self,
        lease: &LeaseToken,
        lease_ms: u64,
    ) -> Result<RenewOutcome, ZaaminError> {
        let cancel_requested = self.fence(lease)?;
        limits::validate_lease_ms(lease_ms)?;
        let now = self.now;
        let row = self
            .st
            .runs
            .get_mut(&lease.run_id)
            .ok_or(lost(LeaseLostReason::NotRunning))?;
        let t = state::run_transition(&run_state(&row.rec), &RunEvent::Renew)?;
        apply_transition(
            &mut row.rec,
            &t,
            now,
            None,
            Some((&lease.worker_id, lease_ms)),
        );
        Ok(RenewOutcome {
            lease_expires_at_ms: row.rec.lease_expires_at_ms.unwrap_or(now),
            cancel_requested,
        })
    }

    pub(super) fn load_journal(
        &self,
        lease: &LeaseToken,
    ) -> Result<Vec<JournalEntry>, ZaaminError> {
        self.fence(lease)?;
        Ok(self.journal_of(&lease.run_id))
    }

    pub(super) fn release_lease(&mut self, lease: &LeaseToken) -> Result<(), ZaaminError> {
        self.fence(lease)?;
        self.transition_leased(&lease.run_id, &RunEvent::ReleaseLease, None)?;
        Ok(())
    }

    /// Makes the runs leased by `workers` claimable now, with a wake hint each (like every write that makes a
    /// run claimable, spec 01 §9.5).
    pub(super) fn expire_worker_leases(&mut self, workers: &[WorkerId]) -> u64 {
        let now = self.now;
        let mut expired = Vec::new();
        for row in self.st.runs.values_mut() {
            let rec = &mut row.rec;
            if rec.status == RunStatus::Running
                && rec
                    .lease_worker_id
                    .as_ref()
                    .is_some_and(|w| workers.contains(w))
            {
                rec.lease_expires_at_ms = Some(now);
                rec.next_wake_at_ms = Some(now);
                rec.updated_at_ms = now;
                expired.push(rec.run_id);
            }
        }
        let n = expired.len() as u64;
        for run in expired {
            self.emit(run);
        }
        n
    }

    // ---- fenced journal writes ----

    pub(super) fn commit_entries(
        &mut self,
        lease: &LeaseToken,
        locals: &[NewEntry],
    ) -> Result<(), ZaaminError> {
        self.fence(lease)?;
        self.check_locals(&lease.run_id, locals, None)?;
        self.apply_locals(lease, locals);
        Ok(())
    }

    pub(super) fn record_step_started(
        &mut self,
        lease: &LeaseToken,
        locals: &[NewEntry],
        entry: &NewEntry,
    ) -> Result<StartOutcome, ZaaminError> {
        let cancel = self.fence(lease)?;
        state::require_entry(
            entry.kind,
            entry.state,
            EntryKind::StepAmo,
            &[EntryState::Started],
        )?;
        let run = lease.run_id;
        let t = state::run_transition(
            &self
                .run(&run)
                .map(|r| run_state(&r.rec))
                .ok_or(lost(LeaseLostReason::NotRunning))?,
            &RunEvent::StartAtMostOnce,
        )?;
        if cancel || t.outcome == TransitionOutcome::CancelFenced {
            self.check_locals(&run, locals, None)?;
            self.apply_locals(lease, locals);
            return Ok(StartOutcome::Cancelled);
        }
        self.check_locals(&run, locals, Some(entry.seq))?;
        let marker = NewEntry {
            state: EntryState::Started,
            output: None,
            ..entry.clone()
        };
        if let Some(x) = self.journal(&run).and_then(|j| j.get(&entry.seq)) {
            // Only the call that inserts the marker may invoke the closure (G3).
            return if marker.matches(x) {
                self.apply_locals(lease, locals);
                Ok(StartOutcome::AlreadyStarted)
            } else {
                Err(conflict(entry.seq))
            };
        }
        self.apply_locals(lease, locals);
        let now = self.now;
        if let Some(e) = self.put_entry(lease, &marker, EntryState::Started, None) {
            e.started_at_ms = Some(now);
        }
        Ok(StartOutcome::Started)
    }

    pub(super) fn record_step_result(
        &mut self,
        lease: &LeaseToken,
        locals: &[NewEntry],
        entry: &NewEntry,
        failure: Option<StepFailure>,
    ) -> Result<(), ZaaminError> {
        self.fence(lease)?;
        state::require_step_result(entry.kind, entry.state, failure.is_some())?;
        if let Some(out) = &entry.output {
            limits::check_storable("step_output", out)?;
        }
        let run = lease.run_id;
        self.check_locals(&run, locals, Some(entry.seq))?;
        let existing = self.journal(&run).and_then(|j| j.get(&entry.seq));
        if existing.is_some_and(|x| entry.matches(x) && x.failure == failure) {
            // Idempotent retry after an ambiguous commit.
            self.apply_locals(lease, locals);
            return Ok(());
        }
        match (entry.kind, existing) {
            (EntryKind::Step, None) => {}
            (EntryKind::Step | EntryKind::StepAmo, Some(x)) if same_op(entry, x) => {
                state::validate_entry_transition(entry.kind, Some(x.state), entry.state)
                    .map_err(|_| conflict(entry.seq))?;
            }
            (EntryKind::Step | EntryKind::StepAmo, _) => return Err(conflict(entry.seq)),
            _ => return Err(ZaaminError::InvalidEntryTransition),
        }
        self.apply_locals(lease, locals);
        if let Some(e) = self.put_entry(lease, entry, entry.state, entry.output.clone()) {
            e.failure = failure;
            e.retry_at_ms = None;
        }
        Ok(())
    }

    #[allow(clippy::too_many_arguments)] // mirrors JournalStore::record_step_retry
    pub(super) fn record_step_retry(
        &mut self,
        lease: &LeaseToken,
        locals: &[NewEntry],
        entry: &NewEntry,
        last_error: StepFailure,
        retry_at_ms: i64,
        park: bool,
    ) -> Result<RetryOutcome, ZaaminError> {
        let cancel = self.fence(lease)?;
        state::require_entry(
            entry.kind,
            entry.state,
            EntryKind::Step,
            &[EntryState::RetryWait],
        )?;
        let run = lease.run_id;
        self.check_locals(&run, locals, Some(entry.seq))?;
        if let Some(x) = self.same_entry(&run, entry)? {
            state::validate_entry_transition(EntryKind::Step, Some(x.state), EntryState::RetryWait)
                .map_err(|_| conflict(entry.seq))?;
        }
        self.apply_locals(lease, locals);
        if let Some(e) = self.put_entry(lease, entry, EntryState::RetryWait, None) {
            e.failure = Some(last_error);
            e.retry_at_ms = Some(retry_at_ms);
        }
        if !park {
            return Ok(RetryOutcome::Recorded);
        }
        let t = self.transition_leased(
            &run,
            &RunEvent::Park {
                kind: WaitKind::Retry,
                wait_ref: None,
            },
            Some(retry_at_ms),
        )?;
        Ok(if cancel || t.outcome == TransitionOutcome::CancelFenced {
            RetryOutcome::Cancelled
        } else {
            RetryOutcome::Parked
        })
    }

    pub(super) fn mark_indeterminate(
        &mut self,
        lease: &LeaseToken,
        locals: &[NewEntry],
        seq: u32,
    ) -> Result<(), ZaaminError> {
        self.fence(lease)?;
        let run = lease.run_id;
        self.check_locals(&run, locals, Some(seq))?;
        match self.journal(&run).and_then(|j| j.get(&seq)) {
            Some(x) if x.kind == EntryKind::StepAmo && x.state == EntryState::Started => {}
            _ => return Err(conflict(seq)),
        }
        self.apply_locals(lease, locals);
        let now = self.now;
        if let Some(e) = self
            .st
            .runs
            .get_mut(&run)
            .and_then(|r| r.journal.get_mut(&seq))
        {
            e.state = EntryState::Indeterminate;
            e.recorded_at_ms = now;
            e.lease_epoch = lease.epoch;
        }
        Ok(())
    }

    pub(super) fn park_timer(
        &mut self,
        lease: &LeaseToken,
        locals: &[NewEntry],
        entry: &NewEntry,
        wake_at_ms: i64,
    ) -> Result<TimerOutcome, ZaaminError> {
        let cancel = self.fence(lease)?;
        let run = lease.run_id;
        Self::require_kind(entry, EntryKind::Timer)?;
        limits::validate_op_name("timer_name", &entry.name)?;
        if self.holds_any_lock(run) {
            return Err(ZaaminError::LockHeldAcrossSuspend);
        }
        self.check_locals(&run, locals, Some(entry.seq))?;
        let existing = self.same_entry(&run, entry)?;
        // The wake time is fixed on first entry and never recomputed (G7).
        let wake = existing
            .as_ref()
            .and_then(|x| x.wake_at_ms)
            .unwrap_or(wake_at_ms);
        let fired = existing
            .as_ref()
            .is_some_and(|x| x.state == EntryState::Fired)
            || self.now >= wake;
        self.apply_locals(lease, locals);
        let state = if fired {
            EntryState::Fired
        } else {
            EntryState::Waiting
        };
        if let Some(e) = self.put_entry(lease, entry, state, None) {
            e.wake_at_ms = Some(wake);
        }
        if fired {
            return Ok(TimerOutcome::Elapsed);
        }
        let t = self.transition_leased(
            &run,
            &RunEvent::Park {
                kind: WaitKind::Timer,
                wait_ref: None,
            },
            Some(wake),
        )?;
        Ok(if cancel || t.outcome == TransitionOutcome::CancelFenced {
            TimerOutcome::Cancelled
        } else {
            TimerOutcome::Parked
        })
    }

    /// Applies an [`AwaitDecision`] to the run's promise row (creating it `pending` when absent) and returns the
    /// settlement, if any. `create` = false (peek) never creates a row.
    fn apply_await(
        &mut self,
        run: &RunId,
        name: &str,
        d: AwaitDecision,
        create: bool,
    ) -> Option<PromiseSettlement> {
        let now = self.now;
        let row = self.st.runs.get_mut(run)?;
        if !create && !row.promises.contains_key(name) {
            return None;
        }
        let p = row
            .promises
            .entry(name.to_owned())
            .or_insert_with(|| PromiseRecord {
                run_id: *run,
                name: name.to_owned(),
                state: PromiseState::Pending,
                settlement: None,
                deadline_at_ms: None,
                created_by_run: true,
                created_at_ms: now,
                settled_at_ms: None,
                settled_by: None,
            });
        if create {
            p.created_by_run = true;
        }
        match d {
            AwaitDecision::Settled => p.settlement.clone(),
            AwaitDecision::TimeOut { deadline_at_ms } => {
                p.deadline_at_ms = Some(deadline_at_ms);
                settle_row(p, PromiseSettlement::TimedOut, BY_DEADLINE, now);
                Some(PromiseSettlement::TimedOut)
            }
            AwaitDecision::Pending { deadline_at_ms } => {
                p.deadline_at_ms = deadline_at_ms;
                None
            }
        }
    }

    fn decide_promise(&self, run: &RunId, name: &str, requested: Option<i64>) -> AwaitDecision {
        let existing = self.run(run).and_then(|r| r.promises.get(name)).map(view);
        state::decide_await(existing.as_ref(), requested, self.now)
    }

    pub(super) fn promise_create(
        &mut self,
        lease: &LeaseToken,
        locals: &[NewEntry],
        entry: &NewEntry,
        deadline_at_ms: Option<i64>,
    ) -> Result<PromiseCreated, ZaaminError> {
        self.fence(lease)?;
        let run = lease.run_id;
        Self::require_kind(entry, EntryKind::PromiseCreate)?;
        limits::validate_op_name("promise_name", &entry.name)?;
        self.check_locals(&run, locals, Some(entry.seq))?;
        if let Some(x) = self.same_entry(&run, entry)? {
            // The first call's recorded answer; nothing changes, whatever happened to the promise since.
            let settlement: Option<PromiseSettlement> = x
                .output
                .and_then(|o| serde_json::from_value(o).ok())
                .ok_or(ZaaminError::Corrupt {
                    what: "promise_create_output",
                })?;
            self.apply_locals(lease, locals);
            return Ok(PromiseCreated {
                settlement,
                deadline_at_ms: x.wake_at_ms,
            });
        }
        let stored = self
            .run(&run)
            .and_then(|r| r.promises.get(&entry.name))
            .and_then(|p| p.deadline_at_ms);
        let deadline_at = state::merge_deadline(stored, deadline_at_ms);
        let d = self.decide_promise(&run, &entry.name, deadline_at_ms);
        let settled = match d {
            AwaitDecision::Settled => self
                .run(&run)
                .and_then(|r| r.promises.get(&entry.name))
                .and_then(|p| p.settlement.clone()),
            AwaitDecision::TimeOut { .. } => Some(PromiseSettlement::TimedOut),
            AwaitDecision::Pending { .. } => None,
        };
        let out = to_json("promise_settlement", &settled)?;
        self.apply_locals(lease, locals);
        let settlement = self.apply_await(&run, &entry.name, d, true);
        if let Some(e) = self.put_entry(lease, entry, EntryState::Completed, Some(out)) {
            e.wake_at_ms = deadline_at;
        }
        Ok(PromiseCreated {
            settlement,
            deadline_at_ms: deadline_at,
        })
    }

    pub(super) fn promise_await(
        &mut self,
        lease: &LeaseToken,
        locals: &[NewEntry],
        entry: &NewEntry,
        deadline_at_ms: Option<i64>,
    ) -> Result<AwaitOutcome, ZaaminError> {
        let cancel = self.fence(lease)?;
        let run = lease.run_id;
        Self::require_kind(entry, EntryKind::PromiseAwait)?;
        limits::validate_op_name("promise_name", &entry.name)?;
        if self.holds_any_lock(run) {
            return Err(ZaaminError::LockHeldAcrossSuspend);
        }
        self.check_locals(&run, locals, Some(entry.seq))?;
        let existing = self.same_entry(&run, entry)?;
        if let Some(x) = &existing
            && x.state == EntryState::Completed
        {
            let s: PromiseSettlement = x
                .output
                .clone()
                .and_then(|o| serde_json::from_value(o).ok())
                .ok_or(ZaaminError::Corrupt {
                    what: "promise_await_output",
                })?;
            self.apply_locals(lease, locals);
            return Ok(AwaitOutcome::Settled(s));
        }
        let d = self.decide_promise(&run, &entry.name, deadline_at_ms);
        self.apply_locals(lease, locals);
        if let Some(s) = self.apply_await(&run, &entry.name, d, true) {
            let out = to_json("promise_settlement", &s)?;
            self.put_entry(lease, entry, EntryState::Completed, Some(out));
            return Ok(AwaitOutcome::Settled(s));
        }
        self.put_entry(lease, entry, EntryState::Waiting, None);
        let deadline = self
            .run(&run)
            .and_then(|r| r.promises.get(&entry.name))
            .and_then(|p| p.deadline_at_ms);
        let t = self.transition_leased(
            &run,
            &RunEvent::Park {
                kind: WaitKind::Promise,
                wait_ref: Some(entry.name.clone()),
            },
            deadline,
        )?;
        Ok(if cancel || t.outcome == TransitionOutcome::CancelFenced {
            AwaitOutcome::Cancelled
        } else {
            AwaitOutcome::Parked
        })
    }

    pub(super) fn promise_peek(
        &mut self,
        lease: &LeaseToken,
        locals: &[NewEntry],
        entry: &NewEntry,
    ) -> Result<Option<PromiseSettlement>, ZaaminError> {
        self.fence(lease)?;
        let run = lease.run_id;
        Self::require_kind(entry, EntryKind::PromisePeek)?;
        limits::validate_op_name("promise_name", &entry.name)?;
        self.check_locals(&run, locals, Some(entry.seq))?;
        if let Some(x) = self.same_entry(&run, entry)? {
            let s: Option<PromiseSettlement> = x
                .output
                .and_then(|o| serde_json::from_value(o).ok())
                .ok_or(ZaaminError::Corrupt {
                    what: "promise_peek_output",
                })?;
            self.apply_locals(lease, locals);
            return Ok(s);
        }
        let d = self.decide_promise(&run, &entry.name, None);
        self.apply_locals(lease, locals);
        let s = self.apply_await(&run, &entry.name, d, false);
        let out = to_json("promise_settlement", &s)?;
        self.put_entry(lease, entry, EntryState::Completed, Some(out));
        Ok(s)
    }

    pub(super) fn lock_acquire(
        &mut self,
        lease: &LeaseToken,
        locals: &[NewEntry],
        entry: &NewEntry,
        key: &str,
    ) -> Result<LockOutcome, ZaaminError> {
        let cancel = self.fence(lease)?;
        let run = lease.run_id;
        Self::require_kind(entry, EntryKind::LockAcquire)?;
        limits::validate_lock_key(key)?;
        self.check_locals(&run, locals, Some(entry.seq))?;
        let existing = self.same_entry(&run, entry)?;
        if existing
            .as_ref()
            .is_some_and(|x| x.state == EntryState::Completed)
        {
            self.apply_locals(lease, locals);
            return Ok(LockOutcome::Granted);
        }
        let holder = self.st.locks.get(key).and_then(KeyLock::holder);
        let d = state::decide_acquire(holder, run, entry.seq, cancel);
        // A contended acquire while holding lower keys parks holding them (spec 01 §5.5: the lock-order rule
        // excludes deadlocks between such waiters); only promise and timer suspends are refused.
        if d == AcquireDecision::Reentry {
            return Err(ZaaminError::LockReentry);
        }
        self.apply_locals(lease, locals);
        match d {
            AcquireDecision::Grant | AcquireDecision::AlreadyGranted => {
                self.st
                    .locks
                    .entry(key.to_owned())
                    .or_default()
                    .acquire(run, entry.seq, cancel);
                self.put_entry(lease, entry, EntryState::Completed, None);
                Ok(LockOutcome::Granted)
            }
            AcquireDecision::CancelFenced => {
                self.put_entry(lease, entry, EntryState::Waiting, None);
                Ok(LockOutcome::Cancelled)
            }
            AcquireDecision::Wait | AcquireDecision::Reentry => {
                self.st
                    .locks
                    .entry(key.to_owned())
                    .or_default()
                    .acquire(run, entry.seq, cancel);
                self.put_entry(lease, entry, EntryState::Waiting, None);
                self.transition_leased(
                    &run,
                    &RunEvent::Park {
                        kind: WaitKind::Lock,
                        wait_ref: Some(key.to_owned()),
                    },
                    None,
                )?;
                Ok(LockOutcome::Parked)
            }
        }
    }

    /// Releases `key` held by `holder`, handing it to the oldest waiter (requeued, hint).
    fn release_key(&mut self, key: &str, holder: RunId) -> Result<(), ZaaminError> {
        let lock = self.st.locks.get_mut(key).ok_or(ZaaminError::LockNotHeld)?;
        let d = lock.release(holder)?;
        if lock.is_idle() {
            self.st.locks.remove(key);
        }
        if let state::ReleaseDecision::HandOff { to, .. } = d {
            let now = self.now;
            if let Some(row) = self.st.runs.get_mut(&to)
                && let Ok(t) = state::run_transition(
                    &run_state(&row.rec),
                    &RunEvent::LockGranted {
                        key: key.to_owned(),
                    },
                )
                && apply_transition(&mut row.rec, &t, now, None, None)
            {
                self.emit(to);
            }
        }
        Ok(())
    }

    pub(super) fn lock_release(
        &mut self,
        lease: &LeaseToken,
        locals: &[NewEntry],
        entry: &NewEntry,
        key: &str,
    ) -> Result<(), ZaaminError> {
        self.fence(lease)?;
        let run = lease.run_id;
        Self::require_kind(entry, EntryKind::LockRelease)?;
        limits::validate_lock_key(key)?;
        self.check_locals(&run, locals, Some(entry.seq))?;
        if self.same_entry(&run, entry)?.is_some() {
            self.apply_locals(lease, locals);
            return Ok(());
        }
        let holder = self
            .st
            .locks
            .get(key)
            .and_then(KeyLock::holder)
            .map(|h| h.0);
        state::decide_release(holder, run, None)?;
        self.apply_locals(lease, locals);
        self.put_entry(lease, entry, EntryState::Completed, None);
        self.release_key(key, run)
    }

    pub(super) fn enqueue_child(
        &mut self,
        lease: &LeaseToken,
        locals: &[NewEntry],
        entry: &NewEntry,
        req: EnqueueRequest,
    ) -> Result<RunId, ZaaminError> {
        self.fence(lease)?;
        let run = lease.run_id;
        Self::require_kind(entry, EntryKind::Child)?;
        limits::check_entry_output(entry.output.as_ref())?;
        req.validate_child(&run, &entry.name, self.payload_max)?;
        self.check_locals(&run, locals, Some(entry.seq))?;
        if let Some(x) = self.same_entry(&run, entry)? {
            // A retry: the recorded child, whatever became of it; never a second one.
            let child = entry.recorded_child(&x, &req)?;
            self.apply_locals(lease, locals);
            return Ok(child);
        }
        let (child, insert) = match self.decide_enqueue(&req) {
            EnqueueDecision::Conflict { existing } => {
                return Err(ZaaminError::IdempotencyConflict { existing });
            }
            EnqueueDecision::Existing { run_id, .. } => (run_id, false),
            EnqueueDecision::Insert => (self.insert_id(&req)?, true),
        };
        let entry = entry.with_child_id(child)?;
        self.apply_locals(lease, locals);
        self.put_entry(lease, &entry, EntryState::Completed, entry.output.clone());
        if insert {
            self.insert_run(child, req);
        }
        Ok(child)
    }

    /// `complete` / `fail` / `finish_cancelled`: the terminal transition, then finalize.
    pub(super) fn finish(
        &mut self,
        lease: &LeaseToken,
        locals: &[NewEntry],
        event: &RunEvent,
        output: Option<serde_json::Value>,
        failure: Option<RunFailure>,
    ) -> Result<(), ZaaminError> {
        self.fence(lease)?;
        if let Some(out) = &output {
            limits::check_payload("output", out, self.payload_max)?;
        }
        let run = lease.run_id;
        self.check_locals(&run, locals, None)?;
        // Validate the transition before any write.
        let state_now = self
            .run(&run)
            .map(|r| run_state(&r.rec))
            .ok_or(lost(LeaseLostReason::NotRunning))?;
        state::run_transition(&state_now, event)?;
        self.apply_locals(lease, locals);
        if let Some(row) = self.st.runs.get_mut(&run) {
            row.rec.output = output;
            row.rec.failure = failure;
        }
        self.transition_leased(&run, event, None)?;
        self.finalize(run);
        Ok(())
    }

    pub(super) fn block(
        &mut self,
        lease: &LeaseToken,
        reason: &BlockReason,
    ) -> Result<(), ZaaminError> {
        self.fence(lease)?;
        let detail = to_json("block_detail", reason)?;
        let run = lease.run_id;
        let t = self.transition_leased(&run, &RunEvent::Block, None)?;
        if t.finalize {
            // Cancellation fence: the cancel request wins over the block (spec 01 §5.6).
            self.finalize(run);
        } else if let Some(row) = self.st.runs.get_mut(&run) {
            row.rec.block_detail = Some(detail);
        }
        Ok(())
    }

    // ---- finalize (spec 01 §7.1) ----

    /// The runs a terminal transition of `root` finalizes: `root`, then (breadth first) every non-terminal
    /// `cancel_with_parent` descendant that is not `running`, reached through finalized runs only (spec 01 §7.1).
    fn finalize_cascade(&self, root: RunId) -> Vec<RunId> {
        let mut out = vec![root];
        let mut i = 0;
        while let Some(&r) = out.get(i) {
            i += 1;
            let kids: Vec<RunId> = self
                .st
                .runs
                .values()
                .filter(|c| {
                    c.rec.parent_run_id == Some(r)
                        && c.rec.cancel_with_parent
                        && !c.rec.status.is_terminal()
                        && c.rec.status != RunStatus::Running
                })
                .map(|c| c.rec.run_id)
                .filter(|c| !out.contains(c))
                .collect();
            out.extend(kids);
        }
        out
    }

    /// Runs the finalize list for `root`, whose terminal status is already set, and finalizes as `cancelled` every
    /// `cancel_with_parent` descendant that is queued, waiting or blocked (spec 01 §7.1, §10.7). The waiter rows
    /// of all of them are deleted first, so no key is handed to a run this transaction finalizes.
    fn finalize(&mut self, root: RunId) {
        let cascade = self.finalize_cascade(root);
        for r in &cascade {
            for l in self.st.locks.values_mut() {
                l.remove_waiter(*r);
            }
        }
        self.st.locks.retain(|_, l| !l.is_idle());
        let now = self.now;
        for &r in &cascade[1..] {
            if let Some(row) = self.st.runs.get_mut(&r) {
                let rec = &mut row.rec;
                rec.cancel_requested_at_ms.get_or_insert(now);
                rec.cancel_reason
                    .get_or_insert_with(|| REASON_PARENT_TERMINAL.to_owned());
                rec.status = RunStatus::Cancelled;
            }
        }
        for r in cascade {
            self.finalize_one(r);
        }
    }

    /// The finalize list of spec 01 §7.1 for one run whose terminal status is set and whose waiter rows are gone.
    fn finalize_one(&mut self, r: RunId) {
        let now = self.now;
        // Release held locks with hand-off.
        let held: Vec<String> = self
            .st
            .locks
            .iter()
            .filter(|(_, l)| l.holder().is_some_and(|(h, _)| h == r))
            .map(|(k, _)| k.clone())
            .collect();
        for k in held {
            // The holder is `r`, so the release cannot fail.
            let _ = self.release_key(&k, r);
        }
        let Some(row) = self.st.runs.get_mut(&r) else {
            return;
        };
        for p in row.promises.values_mut() {
            if p.state == PromiseState::Pending {
                settle_row(p, PromiseSettlement::Cancelled, BY_TERMINAL, now);
            }
        }
        for e in row.journal.values_mut() {
            if e.kind == EntryKind::StepAmo && e.state == EntryState::Started {
                e.state = EntryState::Indeterminate;
                e.recorded_at_ms = now;
            }
        }
        let rec = &mut row.rec;
        rec.finished_at_ms = Some(now);
        rec.next_wake_at_ms = None;
        rec.lease_worker_id = None;
        rec.lease_expires_at_ms = None;
        rec.wait_kind = None;
        rec.wait_ref = None;
        rec.updated_at_ms = now;
        let parent = rec.parent_run_id.zip(rec.parent_promise.clone());
        let settlement =
            crate::handles::child_settlement(rec.status, rec.output.as_ref(), rec.failure.as_ref());
        if let Some((p, name)) = parent {
            // A missing or terminal parent simply receives nothing.
            let _ = self.settle(&p, &name, settlement, BY_CHILD);
        }
        // Cancel request for running cancel_with_parent children; the others are in the cascade.
        let running: Vec<RunId> = self
            .st
            .runs
            .values()
            .filter(|c| {
                c.rec.parent_run_id == Some(r)
                    && c.rec.cancel_with_parent
                    && c.rec.status == RunStatus::Running
            })
            .map(|c| c.rec.run_id)
            .collect();
        for c in running {
            if let Some(row) = self.st.runs.get_mut(&c) {
                let rec = &mut row.rec;
                rec.cancel_requested_at_ms.get_or_insert(now);
                rec.cancel_reason
                    .get_or_insert_with(|| REASON_PARENT_TERMINAL.to_owned());
                rec.updated_at_ms = now;
                self.emit(c);
            }
        }
    }

    // ---- maintenance ----

    pub(super) fn sweep_expired_promises(&mut self, limit: u32) -> u64 {
        let now = self.now;
        let mut due: Vec<(i64, RunId, String)> = self
            .st
            .runs
            .values()
            .flat_map(|r| r.promises.values())
            .filter(|p| state::promise_expired(&view(p), now))
            .map(|p| (p.deadline_at_ms.unwrap_or(now), p.run_id, p.name.clone()))
            .collect();
        due.sort();
        due.truncate(usize::try_from(limit).unwrap_or(usize::MAX));
        let mut n = 0;
        for (_, run, name) in due {
            if let Some(p) = self
                .st
                .runs
                .get_mut(&run)
                .and_then(|r| r.promises.get_mut(&name))
            {
                settle_row(p, PromiseSettlement::TimedOut, BY_DEADLINE, now);
                n += 1;
                self.wake_promise_waiter(&run, &name);
            }
        }
        n
    }

    pub(super) fn mark_version_missing(
        &mut self,
        registered: &[WorkflowKey],
        worker_ttl_ms: u64,
        limit: u32,
    ) -> Result<u64, ZaaminError> {
        crate::ids::validate_keys(registered)?;
        let now = self.now;
        // Keys served by a live worker (spec 01 §9.4): this worker's own, and those of every worker row that is
        // not stopped and heartbeated within `worker_ttl_ms`.
        let live_after = now.saturating_sub(i64::try_from(worker_ttl_ms).unwrap_or(i64::MAX));
        let mut served: Vec<&WorkflowKey> = registered.iter().collect();
        for w in self.st.workers.values() {
            if w.stopped_at_ms.is_none() && w.last_seen_at_ms > live_after {
                served.extend(w.info.registered.iter());
            }
        }
        let mut due: Vec<(i64, RunId)> = self
            .st
            .runs
            .values()
            .filter_map(|r| {
                let rec = &r.rec;
                let w = rec.next_wake_at_ms?;
                (w <= now
                    && matches!(
                        rec.status,
                        RunStatus::Queued | RunStatus::Waiting | RunStatus::Running
                    )
                    // A cancel request is finalized by any worker's claim, never parked (spec 01 §5.6).
                    && rec.cancel_requested_at_ms.is_none()
                    && !served.contains(&&rec.workflow))
                .then_some((w, rec.run_id))
            })
            .collect();
        due.sort();
        due.truncate(usize::try_from(limit).unwrap_or(usize::MAX));
        let mut n = 0;
        for (_, id) in due {
            if let Some(row) = self.st.runs.get_mut(&id)
                && let Ok(t) = state::run_transition(&run_state(&row.rec), &RunEvent::VersionSweep)
            {
                apply_transition(&mut row.rec, &t, now, None, None);
                row.rec.block_detail = Some(serde_json::json!({ "reason": "version_missing" }));
                n += 1;
            }
        }
        Ok(n)
    }

    pub(super) fn next_due_at(&self, after_ms: Option<i64>) -> Option<i64> {
        let runs = self.st.runs.values().filter_map(|r| r.rec.next_wake_at_ms);
        let ticks = self
            .st
            .schedules
            .values()
            .filter(|s| s.rec.spec.enabled)
            .filter_map(|s| s.rec.next_tick_ms);
        runs.chain(ticks)
            .filter(|t| after_ms.is_none_or(|after| *t > after))
            .min()
    }

    pub(super) fn delete_terminal_before(&mut self, cutoff_ms: i64, limit: u32) -> u64 {
        let mut old: Vec<(i64, RunId)> = self
            .st
            .runs
            .values()
            .filter_map(|r| {
                let f = r.rec.finished_at_ms?;
                (r.rec.status.is_terminal() && f < cutoff_ms).then_some((f, r.rec.run_id))
            })
            .collect();
        old.sort();
        old.truncate(usize::try_from(limit).unwrap_or(usize::MAX));
        let mut n = 0;
        for (_, id) in old {
            if let Some(row) = self.st.runs.remove(&id) {
                if let Some(k) = &row.rec.idempotency_key {
                    self.st.keys.remove(k);
                }
                for l in self.st.locks.values_mut() {
                    l.remove_waiter(id);
                }
                n += 1;
            }
            for c in self.st.runs.values_mut() {
                if c.rec.parent_run_id == Some(id) {
                    c.rec.parent_run_id = None;
                }
            }
        }
        self.st.locks.retain(|_, l| !l.is_idle());
        n
    }

    // ---- schedules ----

    pub(super) fn upsert_schedule(
        &mut self,
        spec: ScheduleSpec,
    ) -> Result<ScheduleId, ZaaminError> {
        spec.validate_for(self.payload_max)?;
        let expr = CronExpr::parse(&spec.cron_expr, &spec.time_zone)?;
        let now = self.now;
        if let Some(row) = self
            .st
            .schedules
            .values_mut()
            .find(|s| s.rec.spec.name == spec.name)
        {
            let old = &row.rec.spec;
            let recompute = old.cron_expr != spec.cron_expr
                || old.time_zone != spec.time_zone
                || old.enabled != spec.enabled;
            if recompute {
                row.rec.next_tick_ms = expr.next_after(now);
            }
            if spec.enabled {
                self.hints.push(None);
            }
            row.rec.spec = spec;
            row.rec.updated_at_ms = now;
            row.expr = expr;
            return Ok(row.rec.schedule_id);
        }
        let id = (0..ID_ATTEMPTS)
            .map(|_| ScheduleId(self.ids.new_uuid()))
            .find(|id| !self.st.schedules.contains_key(id))
            .ok_or(ZaaminError::Corrupt {
                what: "id_generator",
            })?;
        if spec.enabled {
            self.hints.push(None);
        }
        let rec = ScheduleRecord {
            schedule_id: id,
            next_tick_ms: expr.next_after(now),
            spec,
            last_tick_ms: None,
            skipped_ticks: 0,
            created_at_ms: now,
            updated_at_ms: now,
            unreadable: Vec::new(),
        };
        self.st.schedules.insert(id, ScheduleRow { rec, expr });
        Ok(id)
    }

    pub(super) fn set_schedule_enabled(
        &mut self,
        id: &ScheduleId,
        enabled: bool,
    ) -> Result<(), ZaaminError> {
        let now = self.now;
        let row = self
            .st
            .schedules
            .get_mut(id)
            .ok_or(ZaaminError::ScheduleNotFound)?;
        if row.rec.spec.enabled != enabled {
            row.rec.spec.enabled = enabled;
            row.rec.next_tick_ms = row.expr.next_after(now);
            row.rec.updated_at_ms = now;
            if enabled {
                self.hints.push(None);
            }
        }
        Ok(())
    }

    pub(super) fn delete_schedule(&mut self, id: &ScheduleId) -> Result<(), ZaaminError> {
        self.st
            .schedules
            .remove(id)
            .map(|_| ())
            .ok_or(ZaaminError::ScheduleNotFound)
    }

    pub(super) fn list_schedules(&self) -> Vec<ScheduleRecord> {
        let mut v: Vec<ScheduleRecord> =
            self.st.schedules.values().map(|s| s.rec.clone()).collect();
        v.sort_by(|a, b| a.spec.name.cmp(&b.spec.name));
        v
    }

    /// The run of tick (`id`, `tick_ms`) if it exists. `Err` names a run that has the tick's key without being that
    /// tick's run.
    fn existing_tick(&self, id: ScheduleId, tick_ms: i64) -> Result<Option<RunId>, RunId> {
        let key = cron::tick_idempotency_key(&id, tick_ms);
        let Some(run_id) = self.st.keys.get(&key) else {
            return Ok(None);
        };
        let is_tick = self.run(run_id).is_some_and(|r| {
            r.rec.schedule_id == Some(id) && r.rec.scheduled_for_ms == Some(tick_ms)
        });
        if is_tick {
            Ok(Some(*run_id))
        } else {
            Err(*run_id)
        }
    }

    /// What materializing schedule `id` will write: every tick's run id is drawn now (and added to `reserved`), so
    /// applying it cannot fail. `Err` of the inner result is the report of a blocked schedule.
    fn stage_ticks(
        &self,
        row: &ScheduleRow,
        next_tick: i64,
        version: u32,
        reserved: &mut BTreeSet<RunId>,
    ) -> Result<Result<StagedTicks, TickReport>, ZaaminError> {
        let (id, spec) = (row.rec.schedule_id, &row.rec.spec);
        let plan = cron::plan_ticks(
            &row.expr,
            next_tick,
            self.now,
            spec.misfire_policy,
            spec.misfire_grace_ms,
            spec.max_catchup,
        );
        let mut existing = Vec::with_capacity(plan.fire.len());
        for &tick_ms in &plan.fire {
            match self.existing_tick(id, tick_ms) {
                Ok(run) => existing.push((tick_ms, run)),
                Err(run) => return Ok(Err(TickReport::not_fired(id, Some(next_tick), Some(run)))),
            }
        }
        let workflow = WorkflowKey {
            name: spec.workflow_name.clone(),
            version: spec.workflow_version.unwrap_or(version),
        };
        let mut fired = Vec::with_capacity(existing.len());
        let mut runs = Vec::new();
        for (tick_ms, run) in existing {
            let run_id = match run {
                Some(run_id) => run_id,
                None => {
                    let run_id = self.fresh_run_id_besides(reserved)?;
                    reserved.insert(run_id);
                    let req = EnqueueRequest {
                        workflow: workflow.clone(),
                        input: spec.input.clone(),
                        run_id: None,
                        idempotency_key: Some(cron::tick_idempotency_key(&id, tick_ms)),
                        priority: spec.priority,
                        not_before_ms: None,
                        labels: spec.labels.clone(),
                        parent: None,
                        schedule: Some(ScheduledTick {
                            schedule_id: id,
                            tick_ms,
                        }),
                    };
                    runs.push((run_id, req));
                    run_id
                }
            };
            fired.push(FiredTick {
                tick_ms,
                run_id,
                created: run.is_none(),
            });
        }
        Ok(Ok(StagedTicks {
            schedule_id: id,
            plan,
            fired,
            runs,
        }))
    }

    /// Inserts the staged runs and advances the schedule.
    fn apply_ticks(&mut self, staged: StagedTicks) -> TickReport {
        let now = self.now;
        for (run_id, req) in staged.runs {
            self.insert_run(run_id, req);
        }
        let plan = staged.plan;
        if let Some(row) = self.st.schedules.get_mut(&staged.schedule_id) {
            row.rec.next_tick_ms = plan.next_tick_ms;
            row.rec.last_tick_ms = plan.last_tick_ms(row.rec.last_tick_ms);
            row.rec.skipped_ticks = row.rec.skipped_ticks.saturating_add(plan.skipped);
            row.rec.updated_at_ms = now;
        }
        TickReport {
            schedule_id: staged.schedule_id,
            fired: staged.fired,
            skipped: plan.skipped,
            next_tick_ms: plan.next_tick_ms,
            saturated: plan.saturated,
            left_due: false,
            blocked_by: None,
        }
    }

    pub(super) fn materialize_due_ticks(
        &mut self,
        current: &[WorkflowKey],
        limit: u32,
    ) -> Result<Vec<TickReport>, ZaaminError> {
        let now = self.now;
        let limit = usize::try_from(limit).unwrap_or(usize::MAX);
        // Due schedules, oldest tick first, split by whether their workflow is registered. Each group gets its own
        // `limit`, so schedules left due (never advanced, hence always the oldest) cannot crowd registered ones
        // out of the batch. Blocked schedules do not count for the same reason.
        let mut due: Vec<(i64, ScheduleId, u32)> = Vec::new();
        let mut left: Vec<(i64, ScheduleId)> = Vec::new();
        for s in self.st.schedules.values() {
            let Some(t) = s.rec.next_tick_ms else {
                continue;
            };
            if !s.rec.spec.enabled || t > now {
                continue;
            }
            match current.iter().find(|k| k.name == s.rec.spec.workflow_name) {
                Some(cur) => due.push((t, s.rec.schedule_id, cur.version)),
                None => left.push((t, s.rec.schedule_id)),
            }
        }
        due.sort();
        left.sort();
        left.truncate(limit);
        // First everything that can fail, over all schedules; then the writes, which cannot.
        let mut staged = Vec::new();
        let mut reserved = BTreeSet::new();
        let mut fires = 0;
        for (next_tick, id, version) in due {
            if fires == limit {
                break;
            }
            let Some(row) = self.st.schedules.get(&id) else {
                continue;
            };
            let s = self.stage_ticks(row, next_tick, version, &mut reserved)?;
            fires += usize::from(s.is_ok());
            staged.push(s);
        }
        let mut reports = Vec::with_capacity(staged.len() + left.len());
        for s in staged {
            reports.push(match s {
                Ok(s) => self.apply_ticks(s),
                Err(blocked) => blocked,
            });
        }
        reports.extend(
            left.into_iter()
                .map(|(next_tick, id)| TickReport::not_fired(id, Some(next_tick), None)),
        );
        Ok(reports)
    }

    // ---- workers ----

    pub(super) fn heartbeat_worker(&mut self, info: &WorkerInfo) -> Result<(), ZaaminError> {
        info.worker_id.validate()?;
        crate::ids::validate_keys(&info.registered)?;
        let now = self.now;
        let row = self
            .st
            .workers
            .entry(info.worker_id.clone())
            .or_insert_with(|| WorkerRow {
                info: info.clone(),
                started_at_ms: now,
                last_seen_at_ms: now,
                stopped_at_ms: None,
            });
        row.info = info.clone();
        row.last_seen_at_ms = now;
        row.stopped_at_ms = None;
        Ok(())
    }

    pub(super) fn stop_worker(&mut self, worker: &WorkerId) {
        let now = self.now;
        if let Some(row) = self.st.workers.get_mut(worker) {
            row.stopped_at_ms = Some(now);
        }
    }
}
