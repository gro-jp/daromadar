//! `WorkflowContext`: the journaled operations a workflow body issues (spec 01 §5).
//!
//! Each operation allocates the next journal `seq` at call time, runs the determinism check against the journal
//! loaded at claim (§5.8), returns the recorded result on replay and otherwise performs the operation live through
//! one fenced store write. Journaled local values (`now`, `random`, `new_id`) are buffered and flushed with the next
//! store write and before any step closure runs (§5.4). The first `Interrupt` poisons the context.

mod replay;
mod runtime;
#[cfg(test)]
pub(crate) mod test_support;
#[cfg(test)]
mod tests;

use std::sync::Arc;

use serde::Serialize;
use serde::de::DeserializeOwned;

use crate::canon;
use crate::error::ZaaminError;
use crate::handles::{
    ChildHandle, ChildOptions, LockHandle, child_idempotency_key, child_promise_name,
};
use crate::ids::{LeaseToken, RunId, WorkflowKey};
use crate::interrupt::{BlockReason, EntryFingerprint, Interrupt, SuspendReason};
use crate::limits;
use crate::promise::{Deadline, PromiseHandle, PromiseSettlement, Settlement};
use crate::state::{EntryKind, EntryState, check_lock_order};
use crate::step::{
    AmoOptions, AttemptError, StepCtx, StepError, StepFailure, StepIndeterminate, StepOptions,
    idempotency_key,
};
use crate::store::{
    AwaitOutcome, ClaimedRun, EnqueueRequest, JournalEntry, LockOutcome, NewEntry, ParentLink,
    RetryOutcome, ScheduledTick, StartOutcome, TimerOutcome,
};
use crate::workflow::Workflow;

use replay::Replay;
use runtime::{AttemptOutcome, call_guarded, guarded_attempt};
pub(crate) use runtime::{EngineDeps, RunSignals};

/// Claim diagnostics of the current execution. Must not influence control flow (replay would diverge).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct RunAttemptInfo {
    /// How many times the run has been claimed, including this claim.
    pub claim_count: u32,
    /// How many of those claims took over an expired lease.
    pub reclaim_count: u32,
}

/// The context of one execution of a workflow body.
///
/// All operations take `&mut self`, so a body issues them sequentially; parallel work is expressed as child runs.
/// Each journaled operation allocates the next journal sequence number at call time. Every operation returns
/// `Result<_, Interrupt>`; after any `Interrupt` the context is poisoned and every later operation returns the
/// same `Interrupt`. Every operation first checks the in-memory cancel flag.
pub struct WorkflowContext {
    run_id: RunId,
    workflow: WorkflowKey,
    labels: serde_json::Value,
    scheduled_tick: Option<ScheduledTick>,
    attempt_info: RunAttemptInfo,
    held_locks: Vec<String>,
    poisoned: Option<Interrupt>,
    deps: Arc<EngineDeps>,
    lease: LeaseToken,
    db_now_ms: i64,
    signals: Arc<RunSignals>,
    replay: Replay,
    locals: Vec<NewEntry>,
}

impl std::fmt::Debug for WorkflowContext {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WorkflowContext")
            .field("run_id", &self.run_id)
            .field("workflow", &self.workflow)
            .field("attempt_info", &self.attempt_info)
            .field("held_locks", &self.held_locks)
            .field("poisoned", &self.poisoned)
            .field("lease_epoch", &self.lease.epoch)
            .field("buffered_locals", &self.locals.len())
            .finish_non_exhaustive()
    }
}

/// Encodes an operation input or output.
fn encode<T: Serialize + ?Sized>(
    what: &'static str,
    v: &T,
) -> Result<serde_json::Value, ZaaminError> {
    serde_json::to_value(v).map_err(|e| ZaaminError::codec(what, &e))
}

/// Decodes a recorded output (a missing output decodes as `null`).
fn decode<T: DeserializeOwned>(
    what: &'static str,
    output: Option<serde_json::Value>,
) -> Result<T, Interrupt> {
    serde_json::from_value(output.unwrap_or(serde_json::Value::Null))
        .map_err(|e| Interrupt::Fatal(ZaaminError::codec(what, &e)))
}

fn corrupt(what: &'static str) -> Interrupt {
    Interrupt::Fatal(ZaaminError::Corrupt { what })
}

/// A `StepFailure` from an attempt error, as stores keep it ([`StepFailure::storable`]: no U+0000, message
/// truncated to 4 KiB), so that live execution and replay return the same value.
fn failure_of(err: &AttemptError, attempts: u32) -> StepFailure {
    StepFailure {
        code: err.code().to_owned(),
        message: err.message().to_owned(),
        attempts,
    }
    .storable()
}

/// `delay_ms` as an `i64` offset.
fn ms_i64(ms: u64) -> i64 {
    i64::try_from(ms).unwrap_or(i64::MAX)
}

impl WorkflowContext {
    /// A context for one execution of the claimed run over its loaded journal.
    pub(crate) fn new(
        deps: Arc<EngineDeps>,
        claimed: &ClaimedRun,
        journal: Vec<JournalEntry>,
        signals: Arc<RunSignals>,
    ) -> Self {
        if claimed.cancel_requested {
            signals.request_cancel();
        }
        Self {
            run_id: claimed.lease.run_id,
            workflow: claimed.workflow.clone(),
            labels: claimed.labels.clone(),
            scheduled_tick: claimed.schedule,
            attempt_info: RunAttemptInfo {
                claim_count: claimed.claim_count,
                reclaim_count: claimed.reclaim_count,
            },
            held_locks: Vec::new(),
            poisoned: None,
            deps,
            lease: claimed.lease.clone(),
            db_now_ms: claimed.db_now_ms,
            signals,
            replay: Replay::new(journal),
            locals: Vec::new(),
        }
    }

    /// A context over a test store, for unit tests of code that only needs the accessors.
    #[cfg(test)]
    pub(crate) fn detached_for_tests() -> Self {
        test_support::detached_context()
    }

    // ---- non-journaled accessors (fixed for the run) ----

    /// The run's id.
    #[must_use]
    pub fn run_id(&self) -> &RunId {
        &self.run_id
    }

    /// The (name, version) the run executes under.
    #[must_use]
    pub fn workflow(&self) -> &WorkflowKey {
        &self.workflow
    }

    /// The run's labels.
    #[must_use]
    pub fn labels(&self) -> &serde_json::Value {
        &self.labels
    }

    /// The cron tick that created this run, if any (spec 01 §12).
    #[must_use]
    pub fn scheduled_tick(&self) -> Option<ScheduledTick> {
        self.scheduled_tick
    }

    /// Claim diagnostics; must not influence control flow.
    #[must_use]
    pub fn attempt_info(&self) -> RunAttemptInfo {
        self.attempt_info
    }

    // ---- engine-side accessors (worker) ----

    /// Records `i` as the context's interrupt (first one wins) and returns the recorded one.
    pub(crate) fn poison(&mut self, i: Interrupt) -> Interrupt {
        self.poisoned.get_or_insert(i).clone()
    }

    /// The interrupt the context recorded, if any.
    pub(crate) fn recorded_interrupt(&self) -> Option<&Interrupt> {
        self.poisoned.as_ref()
    }

    /// Takes the buffered local entries (flushed by the worker's finishing write).
    pub(crate) fn take_locals(&mut self) -> Vec<NewEntry> {
        std::mem::take(&mut self.locals)
    }

    /// After the body returned `Ok`: recorded entries beyond the last requested seq (spec 01 §5.8).
    pub(crate) fn trailing_violation(&self) -> Option<BlockReason> {
        self.replay
            .trailing(self.run_id)
            .map(BlockReason::DeterminismViolation)
    }

    // ---- shared machinery ----

    /// The determinism check of the next operations the code is about to issue, without consuming a position. Called
    /// before lock-misuse checks, so that code that no longer matches the journal blocks the run (G10) instead of
    /// failing it and releasing its locks.
    fn precheck(&self, ops: &[(EntryKind, &str, &serde_json::Value)]) -> Result<(), Interrupt> {
        for (offset, (kind, name, input)) in (0_u32..).zip(ops) {
            let requested = EntryFingerprint {
                kind: *kind,
                name: (*name).to_owned(),
                input_hash: canon::digest(kind.as_str(), name, input),
            };
            self.replay
                .check(self.run_id, offset, &requested)
                .map_err(|v| Interrupt::Blocked(BlockReason::DeterminismViolation(v)))?;
        }
        Ok(())
    }

    /// [`Self::precheck`] of an operation that journals a `now` first when `with_now` is set, then itself.
    fn precheck_after_now(
        &self,
        with_now: bool,
        kind: EntryKind,
        name: &str,
    ) -> Result<(), Interrupt> {
        let null = serde_json::Value::Null;
        let ops = [(EntryKind::Now, "", &null), (kind, name, &null)];
        self.precheck(&ops[usize::from(!with_now)..])
    }

    /// Allocates the next seq and applies the determinism check: returns `(seq, input_hash, recorded entry)`.
    fn begin(
        &mut self,
        kind: EntryKind,
        name: &str,
        input: &serde_json::Value,
    ) -> Result<(u32, [u8; 32], Option<JournalEntry>), Interrupt> {
        let input_hash = canon::digest(kind.as_str(), name, input);
        let requested = EntryFingerprint {
            kind,
            name: name.to_owned(),
            input_hash,
        };
        match self.replay.next(self.run_id, &requested) {
            Ok((seq, rec)) => Ok((seq, input_hash, rec)),
            Err(v) => Err(Interrupt::Blocked(BlockReason::DeterminismViolation(v))),
        }
    }

    /// Wraps the result of an operation body: an interrupt poisons the context.
    fn settle<T>(&mut self, r: Result<T, Interrupt>) -> Result<T, Interrupt> {
        r.map_err(|i| self.poison(i))
    }

    /// The store answered `Cancelled` (cancellation fence): its write committed the locals.
    fn fenced_cancel(&mut self) -> Interrupt {
        self.locals.clear();
        self.signals.request_cancel();
        Interrupt::Cancelled
    }

    /// Commits buffered locals on their own (before a step closure runs).
    async fn flush_locals(&mut self) -> Result<(), Interrupt> {
        if self.locals.is_empty() {
            return Ok(());
        }
        self.deps
            .store
            .commit_entries(&self.lease, &self.locals)
            .await?;
        self.locals.clear();
        Ok(())
    }

    fn require_no_locks(&self) -> Result<(), Interrupt> {
        if self.held_locks.is_empty() {
            Ok(())
        } else {
            Err(Interrupt::Fatal(ZaaminError::LockHeldAcrossSuspend))
        }
    }

    /// Resolves a deadline; `After` is relative to a journaled `now` (its own local entry).
    fn resolve_deadline(&mut self, deadline: Deadline) -> Result<Option<i64>, Interrupt> {
        match deadline {
            Deadline::After(_) => {
                let now = self.now_ms()?;
                Ok(deadline.resolve(now))
            }
            Deadline::None | Deadline::At(_) => Ok(deadline.resolve(0)),
        }
    }

    fn step_ctx(&self, seq: u32, name: &str, attempt: u32) -> StepCtx {
        StepCtx {
            run_id: self.run_id,
            seq,
            name: name.to_owned(),
            attempt,
            idempotency_key: idempotency_key(&self.run_id, seq),
            cancel: self.signals.step_signal(),
        }
    }

    fn payload_max(&self) -> u32 {
        self.deps.payload_max_bytes
    }

    // ---- §5.1 steps ----

    /// Runs an at-least-once step (kind `step`). `f` is called once per attempt; committed results (success or
    /// terminal failure) are replayed without calling it (G1). The input hash is
    /// `canon::digest("step", name, to_value(input))`.
    ///
    /// Returns `Ok(Ok(v))` on success, `Ok(Err(failure))` on a terminal failure or exhausted retries, and
    /// `Err(Interrupt)` for engine control flow (retry park, cancel, lease loss, …). A panic or a timeout of an
    /// attempt is `Retryable { code: "panic" | "timeout" }`; an output that does not encode, contains U+0000 (which
    /// no store can hold), does not decode back into `T` (a NaN encodes as `null`) or exceeds the payload or nesting
    /// limit is recorded as a terminal failure (`output_encode` / `payload_too_large` / `payload_too_deep`). Failure
    /// codes are sanitized and messages have U+0000 removed. The value returned is the one decoded from the stored
    /// form of the output ([`limits::normalize_json`]), live and on replay.
    ///
    /// The input is encoded when `step` is called, so the returned future does not borrow `input` (and is `Send`
    /// without `I: Sync`).
    pub fn step<'a, I, T, F, Fut>(
        &'a mut self,
        name: &'a str,
        input: &I,
        opts: StepOptions,
        f: F,
    ) -> impl Future<Output = Result<Result<T, StepFailure>, Interrupt>> + Send + use<'a, I, T, F, Fut>
    where
        I: Serialize,
        T: Serialize + DeserializeOwned + Send + 'a,
        F: Fn(StepCtx) -> Fut + Send + 'a,
        Fut: Future<Output = Result<T, AttemptError>> + Send + 'a,
    {
        let input = encode("step_input", input);
        async move {
            self.check_cancelled()?;
            let r = self.step_inner(name, input, opts, f).await;
            self.settle(r)
        }
    }

    async fn step_inner<T, F, Fut>(
        &mut self,
        name: &str,
        input: Result<serde_json::Value, ZaaminError>,
        opts: StepOptions,
        f: F,
    ) -> Result<Result<T, StepFailure>, Interrupt>
    where
        T: Serialize + DeserializeOwned + Send,
        F: Fn(StepCtx) -> Fut + Send,
        Fut: Future<Output = Result<T, AttemptError>> + Send,
    {
        limits::validate_op_name("step_name", name)?;
        opts.retry.validate()?;
        let input_v = input?;
        let (seq, input_hash, rec) = self.begin(EntryKind::Step, name, &input_v)?;
        let entry = |state: EntryState, output: Option<serde_json::Value>, attempt: u32| NewEntry {
            seq,
            kind: EntryKind::Step,
            name: name.to_owned(),
            input_hash,
            state,
            output,
            attempt,
        };

        // Number of the next attempt (1-based).
        let mut attempt = 1;
        if let Some(rec) = rec {
            match rec.state {
                EntryState::Completed => return Ok(Ok(decode("step_output", rec.output)?)),
                EntryState::Failed => {
                    return Ok(Err(rec.failure.ok_or_else(|| corrupt("step_failure"))?));
                }
                EntryState::RetryWait => {
                    let retry_at = rec.retry_at_ms.ok_or_else(|| corrupt("step_retry_at"))?;
                    let last_error = rec.failure.ok_or_else(|| corrupt("step_failure"))?;
                    let now = self.deps.clock.now_ms().max(self.db_now_ms);
                    if retry_at > now {
                        if self.held_locks.is_empty() {
                            let e = entry(EntryState::RetryWait, None, rec.attempt);
                            return Err(self.park_retry(e, last_error, retry_at).await);
                        }
                        // A run holding a lock never parks on a retry (spec 01 §5.1 step 6): wait inline.
                        let wait = u64::try_from(retry_at - now).unwrap_or(0);
                        self.backoff(wait).await?;
                    }
                    attempt = rec.attempt.saturating_add(1);
                }
                _ => return Err(corrupt("step_state")),
            }
        }

        loop {
            // §5.4: no value that reaches an external effect can be regenerated differently.
            self.flush_locals().await?;
            let ctx = self.step_ctx(seq, name, attempt);
            let fut = call_guarded(|| f(ctx));
            let outcome =
                guarded_attempt(fut, opts.attempt_timeout_ms, Arc::clone(&self.deps.sleeper)).await;
            let err = match outcome {
                AttemptOutcome::Done(Ok(v)) => {
                    return match self.encode_output(&v, attempt) {
                        Ok((out, v)) => {
                            let e = entry(EntryState::Completed, Some(out), attempt - 1);
                            self.record_result(e, None).await?;
                            Ok(Ok(v))
                        }
                        Err(failure) => {
                            let e = entry(EntryState::Failed, None, attempt);
                            self.record_result(e, Some(failure.clone())).await?;
                            Ok(Err(failure))
                        }
                    };
                }
                AttemptOutcome::Done(Err(e)) => e,
                AttemptOutcome::Panicked => {
                    AttemptError::retryable("panic", "step closure panicked")
                }
                AttemptOutcome::TimedOut => {
                    AttemptError::retryable("timeout", "step attempt timed out")
                }
            };
            let failure = failure_of(&err, attempt);
            let retry_after_ms = match err {
                AttemptError::Retryable { retry_after_ms, .. }
                    if attempt < opts.retry.max_attempts =>
                {
                    retry_after_ms
                }
                AttemptError::Retryable { .. } | AttemptError::Terminal { .. } => {
                    let e = entry(EntryState::Failed, None, attempt);
                    self.record_result(e, Some(failure.clone())).await?;
                    return Ok(Err(failure));
                }
            };
            let delay = opts
                .retry
                .next_delay_ms(&self.run_id, seq, attempt, retry_after_ms);
            let retry_at = self.deps.clock.now_ms().saturating_add(ms_i64(delay));
            let e = entry(EntryState::RetryWait, None, attempt);
            if !self.held_locks.is_empty() || delay <= self.deps.inline_backoff_max_ms {
                let out = self
                    .deps
                    .store
                    .record_step_retry(&self.lease, &self.locals, e, failure, retry_at, false)
                    .await?;
                // `park = false` is always `Recorded` (spec 01 §8).
                if out != RetryOutcome::Recorded {
                    return Err(corrupt("retry_outcome"));
                }
                self.locals.clear();
                self.backoff(delay).await?;
                attempt = attempt.saturating_add(1);
            } else {
                return Err(self.park_retry(e, failure, retry_at).await);
            }
        }
    }

    /// Sleeps an inline retry backoff of `ms`, then checks the cancel and lease flags. A cancel request or lease
    /// loss observed during the sleep (the renewal task fires the step signal) ends it at once, so a run that
    /// holds a lock reaches `finish_cancelled` and hands the key on without waiting out a long backoff (spec 01
    /// §5.6). A signal fired only to stop closures at shutdown sets neither flag; the rest of the backoff is then
    /// slept out.
    async fn backoff(&mut self, ms: u64) -> Result<(), Interrupt> {
        let until = self.deps.clock.now_ms().saturating_add(ms_i64(ms));
        let signal = self.signals.step_signal();
        let woke_early = {
            let sleep = self.deps.sleeper.sleep_ms(ms);
            let fired = signal.cancelled();
            matches!(
                futures::future::select(sleep, std::pin::pin!(fired)).await,
                futures::future::Either::Right(_)
            )
        };
        if woke_early {
            self.check_cancelled()?;
            let rest = until.saturating_sub(self.deps.clock.now_ms());
            self.deps
                .sleeper
                .sleep_ms(u64::try_from(rest).unwrap_or(0))
                .await;
        }
        self.check_cancelled()
    }

    /// `record_step_result` with the buffered locals.
    async fn record_result(
        &mut self,
        e: NewEntry,
        failure: Option<StepFailure>,
    ) -> Result<(), Interrupt> {
        self.deps
            .store
            .record_step_result(&self.lease, &self.locals, e, failure)
            .await?;
        self.locals.clear();
        Ok(())
    }

    /// Encodes a step result for the journal in stored form and decodes it again: the decoded value is what the
    /// workflow observes live, so it equals what every replay decodes. An output that does not encode, cannot be
    /// stored (U+0000, size, nesting) or does not decode into `T` is a step failure (`output_encode` /
    /// `payload_too_large` / `payload_too_deep`) rather than an engine error, so that it is recorded and replayed
    /// like any other outcome and never committed as a success.
    fn encode_output<T: Serialize + DeserializeOwned>(
        &self,
        v: &T,
        attempts: u32,
    ) -> Result<(serde_json::Value, T), StepFailure> {
        encode("step_output", v)
            .and_then(|mut out| {
                limits::normalize_json(&mut out);
                limits::check_payload("step_output", &out, self.payload_max())?;
                let decoded =
                    T::deserialize(&out).map_err(|e| ZaaminError::codec("step_output", &e))?;
                Ok((out, decoded))
            })
            .map_err(|e| StepFailure {
                code: match e {
                    ZaaminError::PayloadTooLarge { .. } => "payload_too_large",
                    ZaaminError::PayloadTooDeep { .. } => "payload_too_deep",
                    _ => "output_encode",
                }
                .to_owned(),
                message: e.to_string(),
                attempts,
            })
    }

    /// `record_step_retry(park = true)`; always ends the body (suspended or cancelled).
    async fn park_retry(
        &mut self,
        e: NewEntry,
        last_error: StepFailure,
        retry_at: i64,
    ) -> Interrupt {
        let seq = e.seq;
        let out = self
            .deps
            .store
            .record_step_retry(&self.lease, &self.locals, e, last_error, retry_at, true)
            .await;
        match out {
            Ok(RetryOutcome::Parked) => {
                self.locals.clear();
                Interrupt::Suspended(SuspendReason::Retry {
                    seq,
                    retry_at_ms: retry_at,
                })
            }
            Ok(RetryOutcome::Cancelled) => self.fenced_cancel(),
            Ok(RetryOutcome::Recorded) => corrupt("retry_outcome"),
            Err(e) => Interrupt::from(e),
        }
    }

    /// Runs an at-most-once step (kind `step_amo`): `f` is invoked only after its start marker commits, never
    /// retried, and a marker without a result replays as `StepError::Indeterminate` (G3).
    ///
    /// Any closure error is recorded as `Failed`; a timeout or a panic while the closure runs is recorded as
    /// indeterminate. A cancel request while the closure runs only fires `StepCtx::cancel`.
    pub fn step_at_most_once<'a, I, T, F, Fut>(
        &'a mut self,
        name: &'a str,
        input: &I,
        opts: AmoOptions,
        f: F,
    ) -> impl Future<Output = Result<Result<T, StepError>, Interrupt>> + Send + use<'a, I, T, F, Fut>
    where
        I: Serialize,
        T: Serialize + DeserializeOwned + Send + 'a,
        F: FnOnce(StepCtx) -> Fut + Send + 'a,
        Fut: Future<Output = Result<T, AttemptError>> + Send + 'a,
    {
        let input = encode("step_input", input);
        async move {
            self.check_cancelled()?;
            let r = self.amo_inner(name, input, opts, f).await;
            self.settle(r)
        }
    }

    async fn amo_inner<T, F, Fut>(
        &mut self,
        name: &str,
        input: Result<serde_json::Value, ZaaminError>,
        opts: AmoOptions,
        f: F,
    ) -> Result<Result<T, StepError>, Interrupt>
    where
        T: Serialize + DeserializeOwned + Send,
        F: FnOnce(StepCtx) -> Fut + Send,
        Fut: Future<Output = Result<T, AttemptError>> + Send,
    {
        limits::validate_op_name("step_name", name)?;
        let input_v = input?;
        let (seq, input_hash, rec) = self.begin(EntryKind::StepAmo, name, &input_v)?;
        let entry = |state: EntryState, output: Option<serde_json::Value>| NewEntry {
            seq,
            kind: EntryKind::StepAmo,
            name: name.to_owned(),
            input_hash,
            state,
            output,
            attempt: 0,
        };
        let indeterminate = |started_at_ms: i64| {
            Ok(Err(StepError::Indeterminate(StepIndeterminate {
                step: name.to_owned(),
                seq,
                started_at_ms,
            })))
        };

        if let Some(rec) = rec {
            let started_at_ms = rec.started_at_ms.unwrap_or(rec.recorded_at_ms);
            return match rec.state {
                EntryState::Completed => Ok(Ok(decode("step_output", rec.output)?)),
                EntryState::Failed => Ok(Err(StepError::Failed(
                    rec.failure.ok_or_else(|| corrupt("step_failure"))?,
                ))),
                EntryState::Indeterminate => indeterminate(started_at_ms),
                EntryState::Started => {
                    self.deps
                        .store
                        .mark_indeterminate(&self.lease, &self.locals, seq)
                        .await?;
                    self.locals.clear();
                    indeterminate(started_at_ms)
                }
                _ => Err(corrupt("step_amo_state")),
            };
        }

        let marker = entry(EntryState::Started, None);
        match self
            .deps
            .store
            .record_step_started(&self.lease, &self.locals, marker)
            .await?
        {
            StartOutcome::Started => self.locals.clear(),
            // The marker was written after the journal of this execution was loaded (an ambiguous commit of the
            // same lease): its closure may have run, so only reconciliation is left.
            StartOutcome::AlreadyStarted => {
                self.locals.clear();
                return self.reconcile_started(name, seq).await;
            }
            StartOutcome::Cancelled => return Err(self.fenced_cancel()),
        }

        let ctx = self.step_ctx(seq, name, 1);
        let fut = call_guarded(|| f(ctx));
        let outcome = guarded_attempt(fut, opts.timeout_ms, Arc::clone(&self.deps.sleeper)).await;
        let result = match outcome {
            AttemptOutcome::Done(Ok(v)) => Ok(v),
            AttemptOutcome::Done(Err(e)) => Err(failure_of(&e, 1)),
            AttemptOutcome::Panicked | AttemptOutcome::TimedOut => {
                return self.reconcile_started(name, seq).await;
            }
        };
        match result.and_then(|v| self.encode_output(&v, 1)) {
            Ok((out, v)) => {
                self.record_result(entry(EntryState::Completed, Some(out)), None)
                    .await?;
                Ok(Ok(v))
            }
            Err(failure) => {
                self.record_result(entry(EntryState::Failed, None), Some(failure.clone()))
                    .await?;
                Ok(Err(StepError::Failed(failure)))
            }
        }
    }

    /// Marks the `started` entry at `seq` indeterminate and returns the outcome.
    async fn reconcile_started<T>(
        &mut self,
        name: &str,
        seq: u32,
    ) -> Result<Result<T, StepError>, Interrupt> {
        self.deps
            .store
            .mark_indeterminate(&self.lease, &self.locals, seq)
            .await?;
        self.locals.clear();
        // The marker's store time, so that live and replay observe the same value.
        let journal = self.deps.store.load_journal(&self.lease).await?;
        let started_at_ms = journal
            .iter()
            .find(|e| e.seq == seq)
            .and_then(|e| e.started_at_ms)
            .ok_or_else(|| corrupt("step_started_at"))?;
        Ok(Err(StepError::Indeterminate(StepIndeterminate {
            step: name.to_owned(),
            seq,
            started_at_ms,
        })))
    }

    // ---- §5.2 named promises ----

    /// Creates the promise `(run_id, name)` if absent (kind `promise_create`, idempotent) and returns its handle.
    /// Deadlines only shrink. `Deadline::After` is resolved against a journaled `now` (one extra `now` entry); the
    /// handle carries the effective deadline (the minimum of all given for the name), journaled for replay.
    pub async fn promise<T: DeserializeOwned>(
        &mut self,
        name: &str,
        deadline: Deadline,
    ) -> Result<PromiseHandle<T>, Interrupt> {
        self.check_cancelled()?;
        let r = self.promise_inner(name, deadline).await;
        self.settle(r)
    }

    async fn promise_inner<T: DeserializeOwned>(
        &mut self,
        name: &str,
        deadline: Deadline,
    ) -> Result<PromiseHandle<T>, Interrupt> {
        limits::validate_user_promise_name(name)?;
        let deadline_at = self.resolve_deadline(deadline)?;
        let (seq, input_hash, rec) =
            self.begin(EntryKind::PromiseCreate, name, &serde_json::Value::Null)?;
        let effective = match rec {
            Some(r) if r.state == EntryState::Completed => r.wake_at_ms,
            Some(_) => return Err(corrupt("promise_create_state")),
            None => {
                let e = NewEntry {
                    seq,
                    kind: EntryKind::PromiseCreate,
                    name: name.to_owned(),
                    input_hash,
                    state: EntryState::Completed,
                    output: None,
                    attempt: 0,
                };
                let created = self
                    .deps
                    .store
                    .promise_create(&self.lease, &self.locals, e, deadline_at)
                    .await?;
                self.locals.clear();
                created.deadline_at_ms
            }
        };
        Ok(PromiseHandle::new(self.run_id, name, effective))
    }

    /// Awaits the promise (kind `promise_await`): creates it if absent, returns at once if settled, else parks the
    /// run (zero compute). Holding a lock is `Fatal(LockHeldAcrossSuspend)`. A resolved value that does not decode
    /// into `T` fails the run with code `promise_decode`.
    pub async fn await_promise<T: DeserializeOwned>(
        &mut self,
        name: &str,
        deadline: Deadline,
    ) -> Result<Settlement<T>, Interrupt> {
        self.check_cancelled()?;
        let r = match limits::validate_user_promise_name(name) {
            Ok(()) => self.await_named(name, deadline).await,
            Err(e) => Err(Interrupt::Fatal(e)),
        };
        self.settle(r)
    }

    /// `await_promise` without the reserved-name check (also used by `await_child`).
    async fn await_named<T: DeserializeOwned>(
        &mut self,
        name: &str,
        deadline: Deadline,
    ) -> Result<Settlement<T>, Interrupt> {
        limits::validate_op_name("promise_name", name)?;
        let after = matches!(deadline, Deadline::After(_));
        self.precheck_after_now(after, EntryKind::PromiseAwait, name)?;
        self.require_no_locks()?;
        let deadline_at = self.resolve_deadline(deadline)?;
        let (seq, input_hash, rec) =
            self.begin(EntryKind::PromiseAwait, name, &serde_json::Value::Null)?;
        if let Some(rec) = rec {
            match rec.state {
                EntryState::Completed => {
                    let s: PromiseSettlement = decode("promise_settlement", rec.output)?;
                    return Ok(s.decode()?);
                }
                EntryState::Waiting => {}
                _ => return Err(corrupt("promise_await_state")),
            }
        }
        let e = NewEntry {
            seq,
            kind: EntryKind::PromiseAwait,
            name: name.to_owned(),
            input_hash,
            state: EntryState::Waiting,
            output: None,
            attempt: 0,
        };
        let out = self
            .deps
            .store
            .promise_await(&self.lease, &self.locals, e, deadline_at)
            .await?;
        match out {
            AwaitOutcome::Settled(s) => {
                self.locals.clear();
                Ok(s.decode()?)
            }
            AwaitOutcome::Parked => {
                self.locals.clear();
                Err(Interrupt::Suspended(SuspendReason::Promise {
                    name: name.to_owned(),
                }))
            }
            AwaitOutcome::Cancelled => Err(self.fenced_cancel()),
        }
    }

    /// Journaled read of the promise's settlement (kind `promise_peek`); never parks and never creates the promise.
    pub async fn peek_promise<T: DeserializeOwned>(
        &mut self,
        name: &str,
    ) -> Result<Option<Settlement<T>>, Interrupt> {
        self.check_cancelled()?;
        let r = self.peek_inner(name).await;
        self.settle(r)
    }

    async fn peek_inner<T: DeserializeOwned>(
        &mut self,
        name: &str,
    ) -> Result<Option<Settlement<T>>, Interrupt> {
        limits::validate_user_promise_name(name)?;
        let (seq, input_hash, rec) =
            self.begin(EntryKind::PromisePeek, name, &serde_json::Value::Null)?;
        let settlement: Option<PromiseSettlement> = match rec {
            Some(rec) if rec.state == EntryState::Completed => {
                decode("promise_settlement", rec.output)?
            }
            Some(_) => return Err(corrupt("promise_peek_state")),
            None => {
                let e = NewEntry {
                    seq,
                    kind: EntryKind::PromisePeek,
                    name: name.to_owned(),
                    input_hash,
                    state: EntryState::Completed,
                    output: None,
                    attempt: 0,
                };
                let s = self
                    .deps
                    .store
                    .promise_peek(&self.lease, &self.locals, e)
                    .await?;
                self.locals.clear();
                s
            }
        };
        Ok(settlement.map(|s| s.decode()).transpose()?)
    }

    // ---- §5.3 timers ----

    /// Durable sleep (kind `timer`): wake time = journaled `now` (one `now` entry) + `duration_ms`, fixed on first
    /// entry (G7). Holding a lock is `Fatal(LockHeldAcrossSuspend)`.
    pub async fn sleep(&mut self, name: &str, duration_ms: u64) -> Result<(), Interrupt> {
        self.check_cancelled()?;
        let r = self.sleep_inner(name, Some(duration_ms), 0).await;
        self.settle(r)
    }

    /// Durable sleep until an absolute time (kind `timer`).
    pub async fn sleep_until(&mut self, name: &str, wake_at_ms: i64) -> Result<(), Interrupt> {
        self.check_cancelled()?;
        let r = self.sleep_inner(name, None, wake_at_ms).await;
        self.settle(r)
    }

    /// `duration_ms = Some(d)`: wake at journaled now + d; `None`: wake at `wake_at_ms`.
    async fn sleep_inner(
        &mut self,
        name: &str,
        duration_ms: Option<u64>,
        wake_at_ms: i64,
    ) -> Result<(), Interrupt> {
        limits::validate_op_name("timer_name", name)?;
        self.precheck_after_now(duration_ms.is_some(), EntryKind::Timer, name)?;
        self.require_no_locks()?;
        let mut wake_at = match duration_ms {
            Some(d) => self.now_ms()?.saturating_add(ms_i64(d)),
            None => wake_at_ms,
        };
        let (seq, input_hash, rec) =
            self.begin(EntryKind::Timer, name, &serde_json::Value::Null)?;
        if let Some(rec) = rec {
            match rec.state {
                EntryState::Fired => return Ok(()),
                // Replay reads the journaled wake time and never recomputes it (G7).
                EntryState::Waiting => {
                    wake_at = rec.wake_at_ms.ok_or_else(|| corrupt("timer_wake_at"))?;
                }
                _ => return Err(corrupt("timer_state")),
            }
        }
        let e = NewEntry {
            seq,
            kind: EntryKind::Timer,
            name: name.to_owned(),
            input_hash,
            state: EntryState::Waiting,
            output: None,
            attempt: 0,
        };
        let out = self
            .deps
            .store
            .park_timer(&self.lease, &self.locals, e, wake_at)
            .await?;
        match out {
            TimerOutcome::Elapsed => {
                self.locals.clear();
                Ok(())
            }
            TimerOutcome::Parked => {
                self.locals.clear();
                Err(Interrupt::Suspended(SuspendReason::Timer {
                    wake_at_ms: wake_at,
                }))
            }
            TimerOutcome::Cancelled => Err(self.fenced_cancel()),
        }
    }

    // ---- §5.4 journaled values ----

    /// Journaled wall-clock read (kind `now`); replay returns the recorded value.
    pub fn now_ms(&mut self) -> Result<i64, Interrupt> {
        self.check_cancelled()?;
        let r = self.local(EntryKind::Now, |c| serde_json::json!(c.deps.clock.now_ms()));
        let r = r.and_then(|v| decode("now", Some(v)));
        self.settle(r)
    }

    /// Journaled random value (kind `random`).
    pub fn random_u64(&mut self) -> Result<u64, Interrupt> {
        self.check_cancelled()?;
        let r = self.local(EntryKind::Random, |c| {
            serde_json::json!(c.deps.entropy.next_u64())
        });
        let r = r.and_then(|v| decode("random", Some(v)));
        self.settle(r)
    }

    /// Journaled fresh id (kind `new_id`).
    pub fn new_id(&mut self) -> Result<uuid::Uuid, Interrupt> {
        self.check_cancelled()?;
        let r = self.local(EntryKind::NewId, |c| {
            serde_json::json!(c.deps.ids.new_uuid().to_string())
        });
        let r = r.and_then(|v| decode("new_id", Some(v)));
        self.settle(r)
    }

    /// A local entry: the recorded output on replay, else `live(self)` buffered as a `completed` entry.
    fn local(
        &mut self,
        kind: EntryKind,
        live: impl FnOnce(&Self) -> serde_json::Value,
    ) -> Result<serde_json::Value, Interrupt> {
        let (seq, input_hash, rec) = self.begin(kind, "", &serde_json::Value::Null)?;
        if let Some(rec) = rec {
            return match (rec.state, rec.output) {
                (EntryState::Completed, Some(v)) => Ok(v),
                _ => Err(corrupt("local_entry")),
            };
        }
        let v = live(self);
        self.locals.push(NewEntry {
            seq,
            kind,
            name: String::new(),
            input_hash,
            state: EntryState::Completed,
            output: Some(v.clone()),
            attempt: 0,
        });
        Ok(v)
    }

    // ---- §5.5 keyed locks ----

    /// Acquires `key` (kind `lock_acquire`); parks while another run holds it (FIFO). Re-entry, and keys that do
    /// not sort after every held key, are `Fatal`.
    pub async fn lock(&mut self, key: &str) -> Result<LockHandle, Interrupt> {
        self.check_cancelled()?;
        let r = self.lock_inner(key).await;
        self.settle(r)
    }

    async fn lock_inner(&mut self, key: &str) -> Result<LockHandle, Interrupt> {
        limits::validate_lock_key(key)?;
        self.precheck(&[(EntryKind::LockAcquire, key, &serde_json::json!(key))])?;
        check_lock_order(&self.held_locks, key)?;
        let (seq, input_hash, rec) =
            self.begin(EntryKind::LockAcquire, key, &serde_json::json!(key))?;
        let granted = match rec.map(|r| r.state) {
            Some(EntryState::Completed) => true,
            Some(EntryState::Waiting) | None => false,
            Some(_) => return Err(corrupt("lock_acquire_state")),
        };
        if !granted {
            let e = NewEntry {
                seq,
                kind: EntryKind::LockAcquire,
                name: key.to_owned(),
                input_hash,
                state: EntryState::Waiting,
                output: None,
                attempt: 0,
            };
            let out = self
                .deps
                .store
                .lock_acquire(&self.lease, &self.locals, e, key)
                .await?;
            match out {
                LockOutcome::Granted => self.locals.clear(),
                LockOutcome::Parked => {
                    self.locals.clear();
                    return Err(Interrupt::Suspended(SuspendReason::Lock {
                        key: key.to_owned(),
                    }));
                }
                LockOutcome::Cancelled => return Err(self.fenced_cancel()),
            }
        }
        self.held_locks.push(key.to_owned());
        Ok(LockHandle {
            key: key.to_owned(),
        })
    }

    /// Releases a held key (kind `lock_release`), handing it to the oldest waiter. A key not held is
    /// `Fatal(LockNotHeld)`.
    pub async fn unlock(&mut self, handle: LockHandle) -> Result<(), Interrupt> {
        self.check_cancelled()?;
        let r = self.unlock_inner(&handle.key).await;
        self.settle(r)
    }

    async fn unlock_inner(&mut self, key: &str) -> Result<(), Interrupt> {
        // The handle's key is a public field; an invalid one cannot be held.
        if limits::validate_lock_key(key).is_ok() {
            self.precheck(&[(EntryKind::LockRelease, key, &serde_json::json!(key))])?;
        }
        let Some(pos) = self.held_locks.iter().position(|k| k == key) else {
            return Err(Interrupt::Fatal(ZaaminError::LockNotHeld));
        };
        let (seq, input_hash, rec) =
            self.begin(EntryKind::LockRelease, key, &serde_json::json!(key))?;
        match rec.map(|r| r.state) {
            Some(EntryState::Completed) => {}
            Some(_) => return Err(corrupt("lock_release_state")),
            None => {
                let e = NewEntry {
                    seq,
                    kind: EntryKind::LockRelease,
                    name: key.to_owned(),
                    input_hash,
                    state: EntryState::Completed,
                    output: None,
                    attempt: 0,
                };
                self.deps
                    .store
                    .lock_release(&self.lease, &self.locals, e, key)
                    .await?;
                self.locals.clear();
            }
        }
        self.held_locks.remove(pos);
        Ok(())
    }

    /// Keys the run holds, in acquisition (and therefore byte) order.
    #[must_use]
    pub fn held_locks(&self) -> &[String] {
        &self.held_locks
    }

    // ---- §5.6 cancellation ----

    /// Returns `Err(Interrupt::Cancelled)` (and poisons the context) if a cancel was requested, or
    /// `Err(Interrupt::LeaseLost)` if the renewal task lost the lease; returns the recorded interrupt if the context
    /// is already poisoned. Not journaled.
    pub fn check_cancelled(&mut self) -> Result<(), Interrupt> {
        if let Some(i) = &self.poisoned {
            return Err(i.clone());
        }
        if self.signals.is_lease_lost() {
            return Err(self.poison(Interrupt::LeaseLost));
        }
        if self.signals.is_cancel_requested() {
            return Err(self.poison(Interrupt::Cancelled));
        }
        Ok(())
    }

    /// Whether a cancel request has been observed (claim, renewal or a `Cancelled` store outcome).
    #[must_use]
    pub fn is_cancel_requested(&self) -> bool {
        self.signals.is_cancel_requested()
    }

    // ---- §5.7 child runs ----

    /// Enqueues a child run of `W` under `(W::NAME, W::VERSION)` (kind `child`) with a journaled id (one `new_id`
    /// entry) and idempotency key `child:{parent_run_id}:{name}` (so a name has at most 213 bytes). The input hash covers
    /// `{"workflow": W::NAME, "version": W::VERSION, "input": input}`.
    pub fn enqueue_child<'a, W: Workflow>(
        &'a mut self,
        name: &'a str,
        input: &W::Input,
        opts: ChildOptions,
    ) -> impl Future<Output = Result<ChildHandle<W::Output>, Interrupt>> + Send + use<'a, W> {
        let input = encode("input", input);
        async move {
            self.check_cancelled()?;
            let r = self
                .child_inner(name, W::NAME, W::VERSION, input, opts)
                .await
                .map(|id| ChildHandle::new(id, name));
            self.settle(r)
        }
    }

    async fn child_inner(
        &mut self,
        name: &str,
        workflow_name: &str,
        version: u32,
        input: Result<serde_json::Value, ZaaminError>,
        opts: ChildOptions,
    ) -> Result<RunId, Interrupt> {
        // Before any id is taken: the name, its promise and its idempotency key.
        limits::validate_child_name(&self.run_id, name)?;
        let promise_name = child_promise_name(name);
        let workflow = WorkflowKey::new(workflow_name, version)?;
        let input = input?;
        limits::check_payload("input", &input, self.payload_max())?;
        let child_id = RunId(self.new_id()?);
        let hashed = serde_json::json!({
            "workflow": workflow_name,
            "version": version,
            "input": input,
        });
        let (seq, input_hash, rec) = self.begin(EntryKind::Child, name, &hashed)?;
        if let Some(rec) = rec {
            return match rec.state {
                EntryState::Completed => {
                    let id: uuid::Uuid = decode("child_run_id", rec.output)?;
                    Ok(RunId(id))
                }
                _ => Err(corrupt("child_state")),
            };
        }
        let e = NewEntry {
            seq,
            kind: EntryKind::Child,
            name: name.to_owned(),
            input_hash,
            state: EntryState::Completed,
            output: Some(serde_json::json!(child_id.to_string())),
            attempt: 0,
        };
        let req = EnqueueRequest {
            workflow,
            input,
            run_id: Some(child_id),
            idempotency_key: Some(child_idempotency_key(&self.run_id, name)),
            priority: opts.priority,
            not_before_ms: None,
            labels: opts.labels,
            parent: Some(ParentLink {
                parent_run_id: self.run_id,
                promise_name,
                cancel_with_parent: opts.cancel_with_parent,
            }),
            schedule: None,
        };
        let id = self
            .deps
            .store
            .enqueue_child(&self.lease, &self.locals, e, req)
            .await?;
        self.locals.clear();
        Ok(id)
    }

    /// Awaits a child's result: `await_promise("child:{name}")`. A failed child settles `Rejected
    /// { code: "child_failed" }`, a cancelled one `Rejected { code: "child_cancelled" }`.
    pub async fn await_child<T: DeserializeOwned>(
        &mut self,
        h: &ChildHandle<T>,
        deadline: Deadline,
    ) -> Result<Settlement<T>, Interrupt> {
        self.check_cancelled()?;
        let r = self.await_named(&h.promise_name(), deadline).await;
        self.settle(r)
    }
}
