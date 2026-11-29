//! [`FaultyStore`]: a [`JournalStore`] wrapper that injects backend faults, records every call, and can hold each
//! call at a [`Gate`] until a test or simulator lets it through (spec 01 §13.3).
//!
//! - **Faults** are armed per method (or for the next call of any method) and strike either before the inner store
//!   sees the call (a transient backend error, nothing written: [`FaultKind::Before`]) or after it (the write
//!   happened, the caller still gets a transient error: an ambiguous commit, [`FaultKind::AfterCommit`]).
//! - **The call log** ([`CallLog`]) records method, lease, outcome and injected fault of every call. Several
//!   wrappers may share one log, so a simulator sees the calls of all its workers in commit order.
//! - **The gate** ([`Gate`]) makes every call wait for a permit. A simulator grants one permit at a time and so
//!   decides which worker's call proceeds next; dropping a caller's future while it waits is a crash before that
//!   call.

use std::collections::{BTreeMap, VecDeque};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use crate::cron::{ScheduleRecord, ScheduleSpec, TickReport};
use crate::error::{StoreError, ZaaminError};
use crate::ids::{LeaseToken, RunId, ScheduleId, WorkerId, WorkflowKey};
use crate::interrupt::BlockReason;
use crate::promise::{PromiseSettlement, Rejection};
use crate::step::StepFailure;
use crate::store::{
    AwaitOutcome, CancelOutcome, ClaimedRun, EnqueueOutcome, EnqueueRequest, JournalEntry,
    JournalStore, LockOutcome, NewEntry, PromiseRecord, RenewOutcome, ResolveOutcome, RetryOutcome,
    RunFilter, RunRecord, StartOutcome, TimerOutcome, WorkerInfo,
};
use crate::workflow::RunFailure;

fn guard<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

/// When an injected fault strikes relative to the delegated call.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum FaultKind {
    /// The call fails before the inner store sees it: nothing is written.
    Before,
    /// The inner store performs the call, then the caller gets a transient error: an ambiguous commit.
    AfterCommit,
}

/// One call that went through a [`FaultyStore`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CallRecord {
    /// The `JournalStore` method.
    pub method: &'static str,
    /// The lease of a fenced (worker) call: `(run, epoch)`.
    pub lease: Option<(RunId, i64)>,
    /// Whether the inner store accepted the call (`false` for an inner error and for a [`FaultKind::Before`]
    /// fault; `true` for an [`FaultKind::AfterCommit`] fault, whose write happened).
    pub accepted: bool,
    /// The fault injected into this call, if any.
    pub injected: Option<FaultKind>,
}

/// The calls of one or more [`FaultyStore`]s, in the order they completed.
#[derive(Debug, Default)]
pub struct CallLog {
    records: Mutex<Vec<CallRecord>>,
}

impl CallLog {
    /// An empty log.
    #[must_use]
    pub fn new() -> Arc<Self> {
        Arc::new(Self::default())
    }

    /// Every record so far.
    #[must_use]
    pub fn records(&self) -> Vec<CallRecord> {
        guard(&self.records).clone()
    }

    /// The records from index `from` on (a cursor for incremental checks).
    #[must_use]
    pub fn records_since(&self, from: usize) -> Vec<CallRecord> {
        guard(&self.records)
            .get(from..)
            .unwrap_or_default()
            .to_vec()
    }

    /// How many calls of `method` were recorded.
    #[must_use]
    pub fn count(&self, method: &str) -> usize {
        guard(&self.records)
            .iter()
            .filter(|r| r.method == method)
            .count()
    }

    /// Number of records.
    #[must_use]
    pub fn len(&self) -> usize {
        guard(&self.records).len()
    }

    /// True when nothing was recorded.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    fn push(&self, r: CallRecord) {
        guard(&self.records).push(r);
    }
}

/// Holds every call of a [`FaultyStore`] until a permit is granted ([`Gate::open`]).
#[derive(Debug)]
pub struct Gate {
    permits: tokio::sync::Semaphore,
    waiting: Mutex<BTreeMap<u64, &'static str>>,
    next_ticket: Mutex<u64>,
}

impl Gate {
    /// A closed gate (no permits).
    #[must_use]
    pub fn new() -> Arc<Self> {
        Arc::new(Self {
            permits: tokio::sync::Semaphore::new(0),
            waiting: Mutex::new(BTreeMap::new()),
            next_ticket: Mutex::new(0),
        })
    }

    /// Lets `n` more calls through.
    pub fn open(&self, n: usize) {
        self.permits.add_permits(n);
    }

    /// Methods of the calls waiting for a permit, oldest first.
    #[must_use]
    pub fn waiting(&self) -> Vec<&'static str> {
        guard(&self.waiting).values().copied().collect()
    }

    /// Permits granted but not taken yet.
    #[must_use]
    pub fn unused_permits(&self) -> usize {
        self.permits.available_permits()
    }

    /// True when at least one call waits and no permit is left: the callers cannot progress until
    /// [`Gate::open`].
    #[must_use]
    pub fn is_blocked(&self) -> bool {
        self.unused_permits() == 0 && !guard(&self.waiting).is_empty()
    }

    async fn enter(&self, method: &'static str) {
        let ticket = {
            let mut n = guard(&self.next_ticket);
            *n = n.wrapping_add(1);
            *n
        };
        guard(&self.waiting).insert(ticket, method);
        // Removes the ticket however the wait ends, including when the caller's future is dropped (a crash).
        struct Leave<'a>(&'a Gate, u64);
        impl Drop for Leave<'_> {
            fn drop(&mut self) {
                guard(&self.0.waiting).remove(&self.1);
            }
        }
        let _leave = Leave(self, ticket);
        if let Ok(permit) = self.permits.acquire().await {
            permit.forget();
        }
    }
}

/// Remaining injections of one armed fault (`u32::MAX` = every call).
#[derive(Debug, Clone, Copy)]
struct Armed {
    kind: FaultKind,
    remaining: u32,
}

/// A [`JournalStore`] that delegates to `inner`, injecting the armed faults, recording every call in its
/// [`CallLog`] and, with a [`Gate`], waiting for a permit before each call.
pub struct FaultyStore {
    inner: Arc<dyn JournalStore>,
    by_method: Mutex<BTreeMap<&'static str, Armed>>,
    any_method: Mutex<VecDeque<FaultKind>>,
    log: Arc<CallLog>,
    gate: Option<Arc<Gate>>,
}

impl std::fmt::Debug for FaultyStore {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FaultyStore")
            .field("by_method", &*guard(&self.by_method))
            .field("any_method", &*guard(&self.any_method))
            .field("calls", &self.log.len())
            .field("gated", &self.gate.is_some())
            .finish_non_exhaustive()
    }
}

impl FaultyStore {
    /// Wraps `inner` with no faults armed, its own log and no gate.
    #[must_use]
    pub fn new(inner: Arc<dyn JournalStore>) -> Arc<Self> {
        Self::with_parts(inner, CallLog::new(), None)
    }

    /// Wraps `inner`, recording into `log` and, with `gate`, holding each call for a permit.
    #[must_use]
    pub fn with_parts(
        inner: Arc<dyn JournalStore>,
        log: Arc<CallLog>,
        gate: Option<Arc<Gate>>,
    ) -> Arc<Self> {
        Arc::new(Self {
            inner,
            by_method: Mutex::new(BTreeMap::new()),
            any_method: Mutex::new(VecDeque::new()),
            log,
            gate,
        })
    }

    /// Makes the next `times` calls of `method` fail before reaching the inner store (`u32::MAX` = every call).
    pub fn fail_next(&self, method: &'static str, times: u32) {
        self.arm(method, FaultKind::Before, times);
    }

    /// Makes the next `times` calls of `method` reach the inner store and then report a transient error (an
    /// ambiguous commit; `u32::MAX` = every call).
    pub fn fail_after_commit(&self, method: &'static str, times: u32) {
        self.arm(method, FaultKind::AfterCommit, times);
    }

    /// Arms `kind` for the next `times` calls of `method`, replacing what was armed for it.
    pub fn arm(&self, method: &'static str, kind: FaultKind, times: u32) {
        guard(&self.by_method).insert(
            method,
            Armed {
                kind,
                remaining: times,
            },
        );
    }

    /// Injects `kind` into the next call, whatever its method (queued behind earlier ones).
    pub fn fail_next_call(&self, kind: FaultKind) {
        guard(&self.any_method).push_back(kind);
    }

    /// Disarms every fault.
    pub fn clear_faults(&self) {
        guard(&self.by_method).clear();
        guard(&self.any_method).clear();
    }

    /// The call log.
    #[must_use]
    pub fn log(&self) -> Arc<CallLog> {
        Arc::clone(&self.log)
    }

    /// The wrapped store.
    #[must_use]
    pub fn inner(&self) -> Arc<dyn JournalStore> {
        Arc::clone(&self.inner)
    }

    /// Takes the fault for this call of `method`, if one is armed.
    fn take_fault(&self, method: &'static str) -> Option<FaultKind> {
        if let Some(kind) = guard(&self.any_method).pop_front() {
            return Some(kind);
        }
        let mut armed = guard(&self.by_method);
        let a = armed.get_mut(method)?;
        if a.remaining == 0 {
            return None;
        }
        if a.remaining != u32::MAX {
            a.remaining -= 1;
        }
        Some(a.kind)
    }

    fn injected(method: &'static str, kind: FaultKind) -> ZaaminError {
        let when = match kind {
            FaultKind::Before => "before",
            FaultKind::AfterCommit => "after commit of",
        };
        ZaaminError::Store(StoreError {
            transient: true,
            message: format!("injected fault {when} {method}"),
        })
    }

    /// The common path of every method: gate, fault before, the call, fault after, record.
    async fn call<T, F>(
        &self,
        method: &'static str,
        lease: Option<&LeaseToken>,
        f: F,
    ) -> Result<T, ZaaminError>
    where
        F: std::future::Future<Output = Result<T, ZaaminError>>,
    {
        if let Some(gate) = &self.gate {
            gate.enter(method).await;
        }
        let lease = lease.map(|l| (l.run_id, l.epoch));
        let fault = self.take_fault(method);
        if fault == Some(FaultKind::Before) {
            self.log.push(CallRecord {
                method,
                lease,
                accepted: false,
                injected: fault,
            });
            return Err(Self::injected(method, FaultKind::Before));
        }
        let r = f.await;
        self.log.push(CallRecord {
            method,
            lease,
            accepted: r.is_ok(),
            injected: fault,
        });
        match (fault, r) {
            (Some(kind), Ok(_)) => Err(Self::injected(method, kind)),
            (_, r) => r,
        }
    }
}

/// Implements every `JournalStore` method by delegation through [`FaultyStore::call`]; `lease` marks the fenced
/// methods whose first argument is the lease token.
macro_rules! delegate {
    ($(
        $(#[$lease:ident])? fn $name:ident(&self $(, $arg:ident : $ty:ty)* ) -> $ret:ty;
    )*) => {
        #[async_trait::async_trait]
        impl JournalStore for FaultyStore {
            $(
                async fn $name(&self $(, $arg: $ty)*) -> Result<$ret, ZaaminError> {
                    let lease = delegate!(@lease $($lease)? ; $($arg),*);
                    let inner = Arc::clone(&self.inner);
                    self.call(stringify!($name), lease, async move { inner.$name($($arg),*).await }).await
                }
            )*
        }
    };
    (@lease fenced ; $first:ident $(, $rest:ident)*) => { Some($first) };
    (@lease ; $($arg:ident),*) => { None };
}

delegate! {
    fn enqueue(&self, req: EnqueueRequest) -> EnqueueOutcome;
    fn get_run(&self, run_id: &RunId) -> Option<RunRecord>;
    fn list_runs(&self, filter: &RunFilter) -> Vec<RunRecord>;
    fn load_journal_unfenced(&self, run_id: &RunId) -> Vec<JournalEntry>;
    fn cancel_run(&self, run_id: &RunId, reason: &str) -> CancelOutcome;
    fn requeue_blocked(&self, run_id: &RunId) -> ();
    fn requeue_version_missing(&self, registered: &[WorkflowKey]) -> u64;
    fn resolve_promise(&self, run_id: &RunId, name: &str, value: serde_json::Value, by: &str) -> ResolveOutcome;
    fn reject_promise(&self, run_id: &RunId, name: &str, rejection: Rejection, by: &str) -> ResolveOutcome;
    fn get_promise(&self, run_id: &RunId, name: &str) -> Option<PromiseRecord>;
    fn claim(&self, worker: &WorkerId, registered: &[WorkflowKey], max: u32, lease_ms: u64) -> Vec<ClaimedRun>;
    #[fenced] fn renew(&self, lease: &LeaseToken, lease_ms: u64) -> RenewOutcome;
    #[fenced] fn load_journal(&self, lease: &LeaseToken) -> Vec<JournalEntry>;
    #[fenced] fn release_lease(&self, lease: &LeaseToken) -> ();
    fn expire_worker_leases(&self, workers: &[WorkerId]) -> u64;
    #[fenced] fn commit_entries(&self, lease: &LeaseToken, locals: &[NewEntry]) -> ();
    #[fenced] fn record_step_started(&self, lease: &LeaseToken, locals: &[NewEntry], entry: NewEntry) -> StartOutcome;
    #[fenced] fn record_step_result(&self, lease: &LeaseToken, locals: &[NewEntry], entry: NewEntry, failure: Option<StepFailure>) -> ();
    #[fenced] fn record_step_retry(&self, lease: &LeaseToken, locals: &[NewEntry], entry: NewEntry, last_error: StepFailure, retry_at_ms: i64, park: bool) -> RetryOutcome;
    #[fenced] fn mark_indeterminate(&self, lease: &LeaseToken, locals: &[NewEntry], seq: u32) -> ();
    #[fenced] fn park_timer(&self, lease: &LeaseToken, locals: &[NewEntry], entry: NewEntry, wake_at_ms: i64) -> TimerOutcome;
    #[fenced] fn promise_create(&self, lease: &LeaseToken, locals: &[NewEntry], entry: NewEntry, deadline_at_ms: Option<i64>) -> Option<PromiseSettlement>;
    #[fenced] fn promise_await(&self, lease: &LeaseToken, locals: &[NewEntry], entry: NewEntry, deadline_at_ms: Option<i64>) -> AwaitOutcome;
    #[fenced] fn promise_peek(&self, lease: &LeaseToken, locals: &[NewEntry], entry: NewEntry) -> Option<PromiseSettlement>;
    #[fenced] fn lock_acquire(&self, lease: &LeaseToken, locals: &[NewEntry], entry: NewEntry, key: &str) -> LockOutcome;
    #[fenced] fn lock_release(&self, lease: &LeaseToken, locals: &[NewEntry], entry: NewEntry, key: &str) -> ();
    #[fenced] fn enqueue_child(&self, lease: &LeaseToken, locals: &[NewEntry], entry: NewEntry, req: EnqueueRequest) -> RunId;
    #[fenced] fn complete(&self, lease: &LeaseToken, locals: &[NewEntry], output: serde_json::Value) -> ();
    #[fenced] fn fail(&self, lease: &LeaseToken, locals: &[NewEntry], failure: RunFailure) -> ();
    #[fenced] fn finish_cancelled(&self, lease: &LeaseToken, locals: &[NewEntry]) -> ();
    #[fenced] fn block(&self, lease: &LeaseToken, reason: &BlockReason) -> ();
    fn sweep_expired_promises(&self, limit: u32) -> u64;
    fn mark_version_missing(&self, registered: &[WorkflowKey], limit: u32) -> u64;
    fn next_due_at(&self) -> Option<i64>;
    fn store_now_ms(&self) -> i64;
    fn upsert_schedule(&self, spec: ScheduleSpec) -> ScheduleId;
    fn set_schedule_enabled(&self, id: &ScheduleId, enabled: bool) -> ();
    fn delete_schedule(&self, id: &ScheduleId) -> ();
    fn list_schedules(&self) -> Vec<ScheduleRecord>;
    fn materialize_due_ticks(&self, current: &[WorkflowKey], limit: u32) -> Vec<TickReport>;
    fn delete_terminal_before(&self, cutoff_ms: i64, limit: u32) -> u64;
    fn heartbeat_worker(&self, info: &WorkerInfo) -> ();
    fn stop_worker(&self, worker: &WorkerId) -> ();
}

#[cfg(test)]
mod tests {
    use std::pin::pin;
    use std::task::Poll;

    use serde_json::json;

    use super::*;
    use crate::mem::MemJournal;
    use crate::state::RunStatus;
    use crate::testkit::{SeqIdGen, SimulatedClock};

    fn mem() -> Arc<MemJournal> {
        MemJournal::new(SimulatedClock::new(1_000), Arc::new(SeqIdGen::new()))
    }

    fn req() -> EnqueueRequest {
        EnqueueRequest {
            workflow: WorkflowKey::new("f.w", 1).unwrap(),
            input: json!(1),
            run_id: None,
            idempotency_key: None,
            priority: 0,
            not_before_ms: None,
            labels: json!({}),
            parent: None,
            schedule: None,
        }
    }

    #[tokio::test]
    async fn faults_strike_before_or_after_the_inner_call() {
        let m = mem();
        let f = FaultyStore::new(m.clone());
        f.fail_next("enqueue", 1);
        assert!(f.enqueue(req()).await.unwrap_err().is_transient());
        assert!(m.list_runs(&RunFilter::default()).await.unwrap().is_empty());
        f.fail_after_commit("enqueue", 1);
        assert!(f.enqueue(req()).await.is_err());
        assert_eq!(m.list_runs(&RunFilter::default()).await.unwrap().len(), 1);
        // Disarmed after the armed count.
        assert!(f.enqueue(req()).await.is_ok());
        f.fail_next_call(FaultKind::Before);
        assert!(f.store_now_ms().await.is_err());
        f.fail_next("store_now_ms", u32::MAX);
        for _ in 0..3 {
            assert!(f.store_now_ms().await.is_err());
        }
        f.clear_faults();
        assert_eq!(f.store_now_ms().await, Ok(1_000));
        let log = f.log();
        assert_eq!(log.count("enqueue"), 3);
        let r = log.records();
        assert_eq!(
            (r[0].accepted, r[0].injected),
            (false, Some(FaultKind::Before))
        );
        assert_eq!(
            (r[1].accepted, r[1].injected),
            (true, Some(FaultKind::AfterCommit))
        );
        assert_eq!(log.records_since(2).len(), log.len() - 2);
        assert!(!log.is_empty());
        assert!(format!("{f:?}").contains("FaultyStore"));
        let _ = f.inner();
    }

    #[tokio::test]
    async fn fenced_calls_record_their_lease() {
        let m = mem();
        let f = FaultyStore::new(m.clone());
        let EnqueueOutcome::Created(id) = f.enqueue(req()).await.unwrap() else {
            panic!("created");
        };
        let w = WorkerId("w".into());
        let c = f
            .claim(&w, &[WorkflowKey::new("f.w", 1).unwrap()], 1, 30_000)
            .await
            .unwrap()
            .remove(0);
        f.complete(&c.lease, &[], json!(2)).await.unwrap();
        assert_eq!(
            f.get_run(&id).await.unwrap().unwrap().status,
            RunStatus::Completed
        );
        let last = f.log().records().pop().unwrap();
        assert_eq!(
            (last.method, last.lease),
            ("get_run", None),
            "unfenced call has no lease"
        );
        let complete = f
            .log()
            .records()
            .into_iter()
            .find(|r| r.method == "complete")
            .unwrap();
        assert_eq!(complete.lease, Some((id, 1)));
    }

    #[tokio::test]
    async fn the_gate_holds_calls_until_a_permit_and_forgets_dropped_callers() {
        let m = mem();
        let gate = Gate::new();
        let f = FaultyStore::with_parts(m, CallLog::new(), Some(Arc::clone(&gate)));
        {
            let mut call = pin!(f.store_now_ms());
            assert!(futures::poll!(call.as_mut()).is_pending());
            assert!(gate.is_blocked());
            assert_eq!(gate.waiting(), vec!["store_now_ms"]);
        }
        // The dropped caller left the queue.
        assert!(gate.waiting().is_empty());
        assert!(!gate.is_blocked());
        let mut call = pin!(f.next_due_at());
        assert!(futures::poll!(call.as_mut()).is_pending());
        gate.open(1);
        assert_eq!(futures::poll!(call.as_mut()), Poll::Ready(Ok(None)));
        gate.open(1);
        assert_eq!(gate.unused_permits(), 1);
        assert_eq!(f.store_now_ms().await, Ok(1_000));
        assert_eq!(gate.unused_permits(), 0);
    }
}
