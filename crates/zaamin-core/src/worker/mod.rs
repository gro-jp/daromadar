//! The worker: claims due runs, replays them and runs maintenance (spec 01 §9).
//!
//! [`Worker::run`] heartbeats, subscribes to wake hints (listen first), requeues `version_missing` runs whose key
//! is registered again (and repeats that every heartbeat period), then loops over claim → execute → maintenance
//! passes and wake waits. Each execution
//! replays the run's journal through a [`crate::WorkflowContext`] while a renewal task keeps its lease (§9.2).

mod execute;
#[cfg(test)]
mod tests_engine;
#[cfg(test)]
mod tests_scenarios;

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use futures::future::Either;
use futures::stream::{FuturesUnordered, StreamExt as _};

use crate::cancel::CancelSignal;
use crate::context::{EngineDeps, RunSignals};
use crate::error::ZaaminError;
use crate::ids::{LeaseToken, WorkerId};
use crate::inject::{Clock, Entropy, IdGen, Sleeper};
use crate::limits::DEFAULT_PAYLOAD_MAX_BYTES;
use crate::store::{JournalStore, WorkerInfo};
use crate::wake::{WakeEvent, WakeSignal};
use crate::workflow::Registry;

/// Worker settings (spec 01 §9.1). A plain struct; zaamin reads no files.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkerConfig {
    /// The daemon builds `<host>-<pid>-<8 hex of a uuid>`.
    pub worker_id: WorkerId,
    /// Host name, for the workers table only.
    pub host: String,
    /// Process id, for the workers table only.
    pub pid: u32,
    /// Runs executing at once (8); parked runs hold no slot.
    pub max_concurrent_runs: u32,
    /// Runs per claim (8).
    pub claim_batch: u32,
    /// Lease length (30 000).
    pub lease_ms: u64,
    /// Renewal period (10 000); must be `<= lease_ms / 2`.
    pub renew_every_ms: u64,
    /// Poll interval (1 000).
    pub poll_interval_ms: u64,
    /// Longest retry backoff slept inline instead of parking (2 000; 0 allowed).
    pub inline_backoff_max_ms: u64,
    /// Reclaims before a run fails with `reclaim_limit` (20).
    pub max_reclaims: u32,
    /// Rows per maintenance batch (100).
    pub sweep_batch: u32,
    /// Retention of terminal runs (30 days); `None` = keep forever.
    pub retention_ms: Option<u64>,
    /// Retention pass period (3 600 000).
    pub retention_every_ms: u64,
    /// Heartbeat period (10 000).
    pub heartbeat_every_ms: u64,
    /// Time in-flight runs get to reach a park/finish point at shutdown (10 000).
    pub shutdown_grace_ms: u64,
    /// Maximum serialized payload (1 048 576).
    pub payload_max_bytes: u32,
}

impl WorkerConfig {
    /// The spec 01 §9.1 defaults for this worker identity.
    #[must_use]
    pub fn new(worker_id: WorkerId, host: impl Into<String>, pid: u32) -> Self {
        Self {
            worker_id,
            host: host.into(),
            pid,
            max_concurrent_runs: 8,
            claim_batch: 8,
            lease_ms: 30_000,
            renew_every_ms: 10_000,
            poll_interval_ms: 1_000,
            inline_backoff_max_ms: 2_000,
            max_reclaims: 20,
            sweep_batch: 100,
            retention_ms: Some(30 * 24 * 3_600_000),
            retention_every_ms: 3_600_000,
            heartbeat_every_ms: 10_000,
            shutdown_grace_ms: 10_000,
            payload_max_bytes: DEFAULT_PAYLOAD_MAX_BYTES,
        }
    }

    /// `InvalidConfig { field }` when `max_concurrent_runs`, `claim_batch`, `lease_ms`, `renew_every_ms`,
    /// `poll_interval_ms`, `sweep_batch`, `retention_every_ms`, `heartbeat_every_ms` or `payload_max_bytes` is 0,
    /// when `lease_ms > i64::MAX`, when `renew_every_ms > lease_ms / 2`, or when `retention_ms == Some(0)`. Also validates `worker_id`.
    pub fn validate(&self) -> Result<(), ZaaminError> {
        self.worker_id.validate()?;
        let zero_checks: [(&'static str, bool); 9] = [
            ("max_concurrent_runs", self.max_concurrent_runs == 0),
            ("claim_batch", self.claim_batch == 0),
            ("lease_ms", self.lease_ms == 0),
            ("renew_every_ms", self.renew_every_ms == 0),
            ("poll_interval_ms", self.poll_interval_ms == 0),
            ("sweep_batch", self.sweep_batch == 0),
            ("retention_every_ms", self.retention_every_ms == 0),
            ("heartbeat_every_ms", self.heartbeat_every_ms == 0),
            ("payload_max_bytes", self.payload_max_bytes == 0),
        ];
        if let Some((field, _)) = zero_checks.iter().find(|(_, bad)| *bad) {
            return Err(ZaaminError::InvalidConfig { field });
        }
        crate::limits::validate_lease_ms(self.lease_ms)?;
        if self.renew_every_ms > self.lease_ms / 2 {
            return Err(ZaaminError::InvalidConfig {
                field: "renew_every_ms",
            });
        }
        if self.retention_ms == Some(0) {
            return Err(ZaaminError::InvalidConfig {
                field: "retention_ms",
            });
        }
        Ok(())
    }
}

/// What one `run_once` pass did.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct PassReport {
    /// Runs claimed and spawned.
    pub claimed: u32,
    /// Whether the last claim returned a full batch (loop again without waiting).
    pub full_batch: bool,
    /// Promises timed out by the sweep.
    pub promises_timed_out: u64,
    /// Runs moved to `version_missing`.
    pub version_missing: u64,
    /// `version_missing` runs requeued because this worker registers their key (every heartbeat period).
    pub requeued: u64,
    /// Cron runs created.
    pub ticks_fired: u64,
    /// Terminal runs deleted by retention.
    pub deleted: u64,
}

impl PassReport {
    /// Whether the pass found work that makes an immediate next pass worthwhile (spec 01 §9.2 step 3b).
    #[must_use]
    pub fn loop_immediately(&self) -> bool {
        self.full_batch || self.promises_timed_out > 0 || self.ticks_fired > 0 || self.requeued > 0
    }
}

/// Executes runs of the registered workflows against a store.
///
/// Cloning is not offered; share a worker through `Arc` if several tasks need it. [`Worker::run`] is the
/// production loop; [`Worker::run_once`] performs one pass and awaits the executions it started (tests,
/// simulations and embedding applications that drive passes themselves).
pub struct Worker {
    inner: Arc<Inner>,
}

/// State shared by the loop and the spawned executions.
struct Inner {
    deps: Arc<EngineDeps>,
    wake: Arc<dyn WakeSignal>,
    registry: Arc<Registry>,
    config: WorkerConfig,
    /// Worker-clock times of the last heartbeat, requeue and retention pass.
    periodic: Mutex<Periodic>,
    /// Executions spawned by `run`, by a local counter.
    inflight: Mutex<InFlightSet>,
    /// Wakes the loop before its wait ends: a spawned execution ended (a slot was freed), or runs were requeued.
    wake_loop: tokio::sync::Notify,
}

#[derive(Debug, Default, Clone, Copy)]
struct Periodic {
    last_heartbeat_ms: Option<i64>,
    last_requeue_ms: Option<i64>,
    last_retention_ms: Option<i64>,
}

#[derive(Default)]
struct InFlightSet {
    next_key: u64,
    runs: BTreeMap<u64, InFlight>,
}

/// One execution spawned by `run`.
struct InFlight {
    lease: LeaseToken,
    signals: Arc<RunSignals>,
    handle: Option<tokio::task::JoinHandle<()>>,
}

/// Whether a pass awaits its executions (`run_once`) or spawns them (`run`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Mode {
    Inline,
    Spawn,
}

/// How many heartbeats may wait for their answer at the same time, half a period apart.
const MAX_UNANSWERED_HEARTBEATS: usize = 4;

/// How many heartbeat periods a worker row stays live for the version sweep of other workers (spec 01 §9.4).
const WORKER_TTL_HEARTBEATS: u64 = 3;

fn guard<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

impl std::fmt::Debug for Worker {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Worker")
            .field("registry", &self.inner.registry)
            .field("config", &self.inner.config)
            .field("in_flight", &guard(&self.inner.inflight).runs.len())
            .finish_non_exhaustive()
    }
}

impl Worker {
    /// Validates `config` (`InvalidConfig`) and builds a worker. The injected clock, ids and entropy feed the
    /// journaled values; the sleeper drives attempt timeouts, inline backoff, renewal and the shutdown grace.
    #[allow(clippy::too_many_arguments)] // signature fixed by spec 01 §9.2
    pub fn new(
        store: Arc<dyn JournalStore>,
        wake: Arc<dyn WakeSignal>,
        registry: Arc<Registry>,
        clock: Arc<dyn Clock>,
        ids: Arc<dyn IdGen>,
        entropy: Arc<dyn Entropy>,
        sleeper: Arc<dyn Sleeper>,
        config: WorkerConfig,
    ) -> Result<Self, ZaaminError> {
        config.validate()?;
        let deps = Arc::new(EngineDeps {
            store,
            clock,
            ids,
            entropy,
            sleeper,
            payload_max_bytes: config.payload_max_bytes,
            inline_backoff_max_ms: config.inline_backoff_max_ms,
        });
        Ok(Self {
            inner: Arc::new(Inner {
                deps,
                wake,
                registry,
                config,
                periodic: Mutex::new(Periodic::default()),
                inflight: Mutex::new(InFlightSet::default()),
                wake_loop: tokio::sync::Notify::new(),
            }),
        })
    }

    /// The validated configuration.
    #[must_use]
    pub fn config(&self) -> &WorkerConfig {
        &self.inner.config
    }

    /// Runs until `shutdown` fires: heartbeat, subscribe (listen first), requeue version-missing runs, then loop
    /// over passes and wake waits; on shutdown stop claiming, give in-flight runs `shutdown_grace_ms`, then fire
    /// their cancel signals, drop them and `release_lease` each, and `stop_worker` (spec 01 §9.2).
    ///
    /// Startup errors (heartbeat, subscribe, requeue) are returned; errors of later passes are logged and the loop
    /// continues after the next wait. Executions are spawned on the current tokio runtime.
    pub async fn run(&self, shutdown: CancelSignal) -> Result<(), ZaaminError> {
        let inner = &self.inner;
        inner.heartbeat().await?;
        let work = async {
            let started = async {
                let sub = inner.wake.subscribe().await?;
                inner.requeue().await?;
                Ok::<_, ZaaminError>(sub)
            };
            let mut sub = tokio::select! {
                biased;
                () = shutdown.cancelled() => return Ok(()),
                sub = started => sub?,
            };
            loop {
                if shutdown.is_cancelled() {
                    break;
                }
                // Before the pass: what becomes due while it runs is not the pass's business any more.
                let began = inner.deps.store.store_now_ms().await.ok();
                match inner.loop_pass().await {
                    Ok(report) if report.loop_immediately() => {
                        tokio::task::yield_now().await;
                        continue;
                    }
                    Ok(_) => {}
                    Err(e) => tracing::warn!(error = %e, "zaamin worker pass failed"),
                }
                let wait_ms = inner.wait_ms(began).await;
                tokio::select! {
                    biased;
                    () = shutdown.cancelled() => break,
                    () = inner.wake_loop.notified() => {}
                    ev = sub.wait(wait_ms) => {
                        if ev == WakeEvent::Gap {
                            tracing::info!("zaamin wake subscription reported a gap; rescanning");
                        }
                    }
                }
            }
            inner.shutdown_inflight().await;
            Ok::<(), ZaaminError>(())
        };
        // Beside everything else, from the startup until the last run has ended.
        let every = inner.config.heartbeat_every_ms;
        let beside = futures::future::join(inner.keep_beating(every), inner.keep_requeueing());
        match futures::future::select(std::pin::pin!(work), std::pin::pin!(beside)).await {
            Either::Left((started, _)) => started?,
            Either::Right(_) => {} // they go on for ever
        }
        inner.deps.store.stop_worker(&inner.config.worker_id).await
    }

    /// One claim + execute + maintenance pass, without waiting for wake events: claims up to
    /// `min(free slots, claim_batch)` due runs, executes them concurrently until each parks, finishes or loses its
    /// lease, then sweeps expired promises, marks due runs `version_missing` whose key no live worker registers,
    /// materializes due cron ticks, and runs retention when its period has passed. At the end it requeues this
    /// worker's `version_missing` runs and heartbeats, each when its period has passed and also when an earlier step
    /// failed; the first failure is returned. A pass that takes longer than a heartbeat period heartbeats meanwhile.
    ///
    /// For tests and tools. A worker that is driven by `run_once` heartbeats only while it is in a pass, and for the
    /// first time at the end of its first pass (or after `heartbeat_every_ms`). Until then, and between passes, other
    /// workers may take it for dead and park its due runs `version_missing`; a later pass requeues them. With several
    /// workers, use [`Worker::run`].
    pub async fn run_once(&self) -> Result<PassReport, ZaaminError> {
        self.inner.single_pass().await
    }

    /// Startup lease takeover (spec 01 §9.5): expires the leases of runs held by `previous` workers of a crashed
    /// process on this host, so they are claimable at once instead of after `lease_ms`. Call it only after the
    /// embedding application holds its single-instance locks. This worker's own id is ignored. Returns the count.
    pub async fn take_over_leases(&self, previous: &[WorkerId]) -> Result<u64, ZaaminError> {
        let others: Vec<WorkerId> = previous
            .iter()
            .filter(|w| **w != self.inner.config.worker_id)
            .cloned()
            .collect();
        if others.is_empty() {
            return Ok(0);
        }
        self.inner.deps.store.expire_worker_leases(&others).await
    }
}

impl Inner {
    fn worker_info(&self) -> WorkerInfo {
        WorkerInfo {
            worker_id: self.config.worker_id.clone(),
            host: self.config.host.clone(),
            pid: self.config.pid,
            registered: self.registry.keys(),
        }
    }

    /// `heartbeat_worker`. It stays due unless it succeeds.
    async fn heartbeat(&self) -> Result<(), ZaaminError> {
        let began = self.deps.clock.now_ms();
        self.deps
            .store
            .heartbeat_worker(&self.worker_info())
            .await?;
        guard(&self.periodic).last_heartbeat_ms = Some(began);
        Ok(())
    }

    /// `requeue_version_missing` of this worker's keys: a run that another worker parked (this worker's heartbeat had
    /// lapsed, or it started after the sweep) goes on while this worker is already running (spec 01 §9.2). It stays
    /// due unless it succeeds.
    async fn requeue(&self) -> Result<u64, ZaaminError> {
        let began = self.deps.clock.now_ms();
        let requeued = self
            .deps
            .store
            .requeue_version_missing(&self.registry.keys())
            .await?;
        guard(&self.periodic).last_requeue_ms = Some(began);
        if requeued > 0 {
            tracing::info!(requeued, "zaamin requeued version_missing runs");
        }
        Ok(requeued)
    }

    /// Heartbeats for ever, first after `wait` ms, then every `heartbeat_every_ms`. It runs beside the worker's other
    /// work, so nothing that work does can delay it: other workers park the runs of a worker that has not
    /// heartbeated for [`WORKER_TTL_HEARTBEATS`] periods (spec 01 §9.4). One that has not answered after half a period
    /// gets another one beside it, and one that fails is sent again after at most half a period, so neither a lost
    /// call nor a slow store costs the worker its liveness, whatever the poll interval.
    async fn keep_beating(&self, wait: u64) {
        let every = self.config.heartbeat_every_ms;
        let half = (every / 2).max(1);
        let sleeper = &self.deps.sleeper;
        let mut calls = FuturesUnordered::new();
        let mut pause = sleeper.sleep_ms(wait);
        loop {
            tokio::select! {
                biased;
                Some(answer) = calls.next(), if !calls.is_empty() => {
                    let next = match answer {
                        Ok(()) => every,
                        Err(e) => {
                            tracing::warn!(error = %e, "zaamin heartbeat failed");
                            half.min(self.config.poll_interval_ms)
                        }
                    };
                    pause = sleeper.sleep_ms(next);
                }
                () = &mut pause => {
                    if calls.len() >= MAX_UNANSWERED_HEARTBEATS {
                        tracing::warn!("zaamin heartbeats do not answer; giving up the outstanding ones");
                        calls.clear();
                    }
                    calls.push(self.heartbeat());
                    pause = sleeper.sleep_ms(half);
                }
            }
        }
    }

    /// Requeues for ever, every `heartbeat_every_ms`, and wakes the loop when it found runs. Beside the heartbeat, so
    /// that a long requeue does not delay it.
    async fn keep_requeueing(&self) {
        let mut wait = self.config.heartbeat_every_ms;
        loop {
            self.deps.sleeper.sleep_ms(wait).await;
            wait = match self.requeue().await {
                Ok(n) => {
                    if n > 0 {
                        self.wake_loop.notify_one();
                    }
                    self.config.heartbeat_every_ms
                }
                Err(e) => {
                    tracing::warn!(error = %e, "zaamin requeue of version_missing runs failed");
                    self.config
                        .heartbeat_every_ms
                        .min(self.config.poll_interval_ms)
                }
            };
        }
    }

    /// Milliseconds until something last done at `last` is due again, by the worker clock: 0 when it was never done,
    /// or when the clock was set back behind it.
    fn due_in_ms(&self, last: Option<i64>, every_ms: u64) -> u64 {
        let now = self.deps.clock.now_ms();
        last.map_or(0, |last| {
            let age = u64::try_from(now.saturating_sub(last)).unwrap_or(u64::MAX);
            every_ms.saturating_sub(age)
        })
    }

    /// Spawned executions still running.
    fn inflight_count(&self) -> usize {
        guard(&self.inflight).runs.len()
    }

    /// One pass of `run_once`: the work, then the heartbeat and the requeue, each if it is due and also when an earlier
    /// step failed, with heartbeats beside it all once it takes longer than a heartbeat period. The first failure is
    /// returned.
    async fn single_pass(self: &Arc<Self>) -> Result<PassReport, ZaaminError> {
        let every = self.config.heartbeat_every_ms;
        let before = *guard(&self.periodic);
        let steps = async {
            let mut report = PassReport::default();
            let work = self.work(Mode::Inline, &mut report).await;
            let last = *guard(&self.periodic);
            let mut beat = Ok(());
            if self.due_in_ms(last.last_heartbeat_ms, every) == 0 {
                beat = self.heartbeat().await;
            }
            let mut requeued = Ok(0);
            if self.due_in_ms(last.last_requeue_ms, every) == 0 {
                requeued = self.requeue().await;
            }
            work.and(beat)?;
            report.requeued = requeued?;
            Ok(report)
        };
        let first = before
            .last_heartbeat_ms
            .map_or(every, |at| self.due_in_ms(Some(at), every));
        let beats = self.keep_beating(first);
        match futures::future::select(std::pin::pin!(steps), std::pin::pin!(beats)).await {
            Either::Left((done, _)) => done,
            Either::Right(((), _)) => Ok(PassReport::default()), // it beats for ever
        }
    }

    /// One pass of `run`, whose heartbeats go their own way.
    async fn loop_pass(self: &Arc<Self>) -> Result<PassReport, ZaaminError> {
        let mut report = PassReport::default();
        self.work(Mode::Spawn, &mut report).await?;
        Ok(report)
    }

    /// Claims and executes, then does the maintenance.
    async fn work(
        self: &Arc<Self>,
        mode: Mode,
        report: &mut PassReport,
    ) -> Result<(), ZaaminError> {
        let max = usize::try_from(self.config.max_concurrent_runs).unwrap_or(usize::MAX);
        let free = max.saturating_sub(self.inflight_count());
        let want = u32::try_from(free)
            .unwrap_or(u32::MAX)
            .min(self.config.claim_batch);
        if want > 0 {
            let claimed = self
                .deps
                .store
                .claim(
                    &self.config.worker_id,
                    &self.registry.keys(),
                    want,
                    self.config.lease_ms,
                )
                .await?;
            report.claimed = u32::try_from(claimed.len()).unwrap_or(u32::MAX);
            report.full_batch = report.claimed == want;
            match mode {
                Mode::Inline => {
                    let runs = claimed.into_iter().map(|c| {
                        let signals = RunSignals::new(c.cancel_requested);
                        let inner = Arc::clone(self);
                        async move { inner.execute(c, signals).await }
                    });
                    futures::future::join_all(runs).await;
                }
                Mode::Spawn => {
                    for c in claimed {
                        self.spawn_execution(c);
                    }
                }
            }
        }
        self.maintenance(report).await
    }

    fn spawn_execution(self: &Arc<Self>, claimed: crate::store::ClaimedRun) {
        let signals = RunSignals::new(claimed.cancel_requested);
        let key = {
            let mut set = guard(&self.inflight);
            let key = set.next_key;
            set.next_key = key.wrapping_add(1);
            set.runs.insert(
                key,
                InFlight {
                    lease: claimed.lease.clone(),
                    signals: Arc::clone(&signals),
                    handle: None,
                },
            );
            key
        };
        let inner = Arc::clone(self);
        let handle = tokio::spawn(async move {
            inner.execute(claimed, signals).await;
            guard(&inner.inflight).runs.remove(&key);
            inner.wake_loop.notify_one();
        });
        if let Some(run) = guard(&self.inflight).runs.get_mut(&key) {
            run.handle = Some(handle);
        }
    }

    async fn maintenance(&self, report: &mut PassReport) -> Result<(), ZaaminError> {
        let store = &self.deps.store;
        let batch = self.config.sweep_batch;
        report.promises_timed_out = store.sweep_expired_promises(batch).await?;
        // A key that another live worker serves is not missing (spec 01 §9.4).
        let ttl = self
            .config
            .heartbeat_every_ms
            .saturating_mul(WORKER_TTL_HEARTBEATS);
        report.version_missing = store
            .mark_version_missing(&self.registry.keys(), ttl, batch)
            .await?;
        let ticks = store
            .materialize_due_ticks(&self.registry.current_keys(), batch)
            .await?;
        for t in &ticks {
            report.ticks_fired = report
                .ticks_fired
                .saturating_add(u64::try_from(t.fired.len()).unwrap_or(u64::MAX));
        }
        let last = guard(&self.periodic).last_retention_ms;
        if let Some(retention_ms) = self.config.retention_ms
            && self.due_in_ms(last, self.config.retention_every_ms) == 0
        {
            guard(&self.periodic).last_retention_ms = Some(self.deps.clock.now_ms());
            let now = store.store_now_ms().await?;
            let cutoff = now.saturating_sub(i64::try_from(retention_ms).unwrap_or(i64::MAX));
            report.deleted = store.delete_terminal_before(cutoff, batch).await?;
        }
        Ok(())
    }

    /// `clamp(next_due_at(began) − store_now, 0, poll_interval_ms)`, where `began` is the store time before the last
    /// pass; the poll interval if nothing becomes due later, or if a store call failed. What was due by `began` and
    /// is still due could not be taken by that pass (slots full, rows locked elsewhere, schedules left due): it does
    /// not make the loop spin, and it does not hide the next due time.
    async fn wait_ms(&self, began: Option<i64>) -> u64 {
        let poll = self.config.poll_interval_ms;
        let store = &self.deps.store;
        let Some(began) = began else {
            return poll;
        };
        let (Ok(Some(next)), Ok(now)) = (
            store.next_due_at(Some(began)).await,
            store.store_now_ms().await,
        ) else {
            return poll;
        };
        u64::try_from(next.saturating_sub(now))
            .unwrap_or(0)
            .min(poll)
    }

    /// Shutdown (spec 01 §9.2 step 4): wait up to `shutdown_grace_ms` for spawned executions to end, then fire
    /// the remaining runs' cancel signals, drop them and release their leases.
    async fn shutdown_inflight(&self) {
        let all_done = async {
            while self.inflight_count() > 0 {
                self.wake_loop.notified().await;
            }
        };
        let grace = self.deps.sleeper.sleep_ms(self.config.shutdown_grace_ms);
        futures::future::select(std::pin::pin!(all_done), grace).await;
        let remaining: Vec<InFlight> = std::mem::take(&mut guard(&self.inflight).runs)
            .into_values()
            .collect();
        for run in remaining {
            run.signals.fire_step_cancel();
            if let Some(handle) = run.handle {
                handle.abort();
                let _ = handle.await;
            }
            if let Err(e) = self.deps.store.release_lease(&run.lease).await {
                tracing::debug!(run_id = %run.lease.run_id, error = %e, "zaamin release_lease at shutdown failed");
            }
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;

    fn cfg() -> WorkerConfig {
        WorkerConfig::new(WorkerId::new("host-1-abcdef01").unwrap(), "host", 1)
    }

    #[test]
    fn defaults_pass() {
        assert_eq!(cfg().validate(), Ok(()));
        assert_eq!(cfg().retention_ms, Some(2_592_000_000));
    }

    #[test]
    fn each_zero_field_is_named() {
        type Setter = fn(&mut WorkerConfig);
        let cases: [(&str, Setter); 9] = [
            ("max_concurrent_runs", |c| c.max_concurrent_runs = 0),
            ("claim_batch", |c| c.claim_batch = 0),
            ("lease_ms", |c| c.lease_ms = 0),
            ("renew_every_ms", |c| c.renew_every_ms = 0),
            ("poll_interval_ms", |c| c.poll_interval_ms = 0),
            ("sweep_batch", |c| c.sweep_batch = 0),
            ("retention_every_ms", |c| c.retention_every_ms = 0),
            ("heartbeat_every_ms", |c| c.heartbeat_every_ms = 0),
            ("payload_max_bytes", |c| c.payload_max_bytes = 0),
        ];
        for (field, set) in cases {
            let mut c = cfg();
            set(&mut c);
            assert_eq!(
                c.validate(),
                Err(ZaaminError::InvalidConfig { field }),
                "{field}"
            );
        }
    }

    #[test]
    fn renew_and_retention_rules() {
        let mut c = cfg();
        c.renew_every_ms = c.lease_ms / 2;
        assert_eq!(c.validate(), Ok(()));
        c.renew_every_ms = c.lease_ms / 2 + 1;
        assert_eq!(
            c.validate(),
            Err(ZaaminError::InvalidConfig {
                field: "renew_every_ms"
            })
        );
        let mut c = cfg();
        c.retention_ms = Some(0);
        assert_eq!(
            c.validate(),
            Err(ZaaminError::InvalidConfig {
                field: "retention_ms"
            })
        );
        c.retention_ms = None;
        c.inline_backoff_max_ms = 0;
        assert_eq!(c.validate(), Ok(()));
        let mut c = cfg();
        c.worker_id = WorkerId("bad id".into());
        assert_eq!(
            c.validate(),
            Err(ZaaminError::InvalidName { what: "worker_id" })
        );
    }

    #[test]
    fn lease_ms_is_at_most_i64_max() {
        let mut c = cfg();
        c.lease_ms = i64::MAX.unsigned_abs();
        assert_eq!(c.validate(), Ok(()));
        c.lease_ms += 1;
        assert_eq!(
            c.validate(),
            Err(ZaaminError::InvalidConfig { field: "lease_ms" })
        );
    }

    #[test]
    fn pass_report_loop_rule() {
        assert!(!PassReport::default().loop_immediately());
        assert!(
            PassReport {
                full_batch: true,
                ..PassReport::default()
            }
            .loop_immediately()
        );
        assert!(
            PassReport {
                promises_timed_out: 1,
                ..PassReport::default()
            }
            .loop_immediately()
        );
        assert!(
            PassReport {
                ticks_fired: 1,
                ..PassReport::default()
            }
            .loop_immediately()
        );
    }
}
