//! Contract cases: full `Worker` scenarios over the store (spec 01 §13.2 "worker scenarios").
//!
//! The workers run `run_once` passes (or `run` for the shutdown case) with a [`SimulatedClock`] that the case
//! moves in lockstep with the store clock. A "crash" drops the worker's pass future while a step closure hangs at
//! a probe point; the lease then expires and another worker reclaims the run.

use std::sync::Arc;
use std::sync::atomic::Ordering;

use serde_json::{Value, json};

use super::ContractEnv;
use super::fixture::{Fx, LEASE_MS, Must, acquire, req, step, wf_unregistered};
use crate::admin::PromiseResolver;
use crate::cancel::CancelSignal;
use crate::ids::RunId;
use crate::inject::Clock;
use crate::interrupt::BlockReason;
use crate::state::{EntryKind, EntryState, RunStatus, WaitKind};
use crate::store::{CancelOutcome, EnqueueRequest, LockOutcome, NewEntry, ResolveOutcome};
use crate::testkit::clock::{SeqEntropy, SeqIdGen, SimulatedClock};
use crate::testkit::workflows::{Probe, Scripted};
use crate::worker::{PassReport, Worker, WorkerConfig};
use crate::workflow::{Registry, Workflow, WorkflowError};

const RENEW_MS: u64 = 10_000;
const GRACE_MS: u64 = 5_000;

/// A store, a worker clock in lockstep with the store clock, and the scripted workflow.
struct Sim<'a> {
    fx: Fx<'a>,
    clock: Arc<SimulatedClock>,
    probe: Arc<Probe>,
    registry: Arc<Registry>,
}

impl<'a> Sim<'a> {
    async fn new(env: &'a dyn ContractEnv) -> Self {
        let fx = Fx::new(env);
        let clock = SimulatedClock::new(fx.now().await);
        let probe = Arc::new(Probe::default());
        let mut registry = Registry::new();
        registry
            .register(Scripted {
                probe: Arc::clone(&probe),
            })
            .must("register");
        Self {
            fx,
            clock,
            probe,
            registry: Arc::new(registry),
        }
    }

    fn config(n: u32) -> WorkerConfig {
        WorkerConfig {
            lease_ms: LEASE_MS,
            renew_every_ms: RENEW_MS,
            inline_backoff_max_ms: 0,
            shutdown_grace_ms: GRACE_MS,
            ..WorkerConfig::new(super::fixture::worker(n), "contract-host", n)
        }
    }

    fn worker_with(&self, config: WorkerConfig) -> Worker {
        Worker::new(
            self.fx.store.clone(),
            self.fx.env.wake(),
            Arc::clone(&self.registry),
            self.clock.clone(),
            Arc::new(SeqIdGen::new()),
            Arc::new(SeqEntropy::new(7)),
            self.clock.clone(),
            config,
        )
        .must("worker")
    }

    fn worker(&self, n: u32) -> Worker {
        self.worker_with(Self::config(n))
    }

    async fn advance(&self, ms: u64) {
        self.fx.advance(ms).await;
        self.clock.advance_ms(ms);
    }

    async fn start(&self, input: Value) -> RunId {
        self.fx.start_req(req(input)).await
    }

    /// One pass.
    async fn pass(&self, w: &Worker) -> PassReport {
        w.run_once().await.must("run_once")
    }

    /// Runs a pass until point `name` is reached (it must hang there) and drops it: a crash.
    async fn crash_at(&self, w: &Worker, name: &str) {
        let pass = w.run_once();
        tokio::pin!(pass);
        tokio::select! {
            biased;
            r = &mut pass => panic!("the pass ended before reaching {name}: {r:?}"),
            () = self.probe.entered(name) => {}
        }
    }

    /// Lets the current lease expire by both clocks.
    async fn expire_lease(&self) {
        self.advance(LEASE_MS).await;
    }

    async fn status(&self, id: RunId) -> RunStatus {
        self.fx.status(id).await
    }
}

fn script(name: &str) -> Value {
    json!({ "script": name })
}

/// A crash after a committed step: the replay returns the stored result and runs only the rest.
pub async fn replay_after_crash_between_steps(env: &dyn ContractEnv) {
    let sim = Sim::new(env).await;
    let id = sim.start(script("two_steps")).await;
    sim.probe.set_hang("b", true);
    sim.crash_at(&sim.worker(1), "b").await;
    assert_eq!(sim.fx.entry(id, 0).await.state, EntryState::Completed);
    sim.probe.set_hang("b", false);
    sim.expire_lease().await;
    sim.pass(&sim.worker(2)).await;
    let r = sim.fx.run(id).await;
    assert_eq!(r.status, RunStatus::Completed);
    assert_eq!(r.output, Some(json!({"a": "a", "b": "b"})));
    assert_eq!(sim.probe.count("a"), 1, "committed step not re-run");
    assert_eq!(sim.probe.count("b"), 2);
    assert_eq!(r.reclaim_count, 1);
}

/// Parks the `variant` script on `p` under variant 0, switches the code to `variant` and wakes the run.
async fn diverge(sim: &Sim<'_>, variant: u32) -> (RunId, BlockReason) {
    let id = sim.start(script("variant")).await;
    let w = sim.worker(1);
    sim.pass(&w).await;
    assert_eq!(sim.fx.run(id).await.wait_kind, Some(WaitKind::Promise));
    sim.probe.variant.store(variant, Ordering::SeqCst);
    sim.fx
        .store
        .resolve_promise(&id, "p", json!(1), "contract")
        .await
        .must("resolve");
    sim.pass(&w).await;
    let r = sim.fx.run(id).await;
    assert_eq!(r.status, RunStatus::Nondeterministic);
    (id, r.block_reason().must("block reason"))
}

fn violation(b: BlockReason) -> crate::interrupt::DeterminismViolation {
    match b {
        BlockReason::DeterminismViolation(v) => *v,
    }
}

/// Code that requests another step name at a recorded position parks the run `nondeterministic`.
pub async fn determinism_violation_by_name(env: &dyn ContractEnv) {
    let sim = Sim::new(env).await;
    let (id, b) = diverge(&sim, 1).await;
    let v = violation(b);
    assert_eq!((v.run_id, v.seq), (id, 0));
    let (rec, req) = (v.recorded.must("recorded"), v.requested.must("requested"));
    assert_eq!((rec.name.as_str(), req.name.as_str()), ("a", "x"));
}

/// Code that passes another input at a recorded position parks the run `nondeterministic`.
pub async fn determinism_violation_by_input_hash(env: &dyn ContractEnv) {
    let sim = Sim::new(env).await;
    let (_, b) = diverge(&sim, 2).await;
    let v = violation(b);
    let (rec, req) = (v.recorded.must("recorded"), v.requested.must("requested"));
    assert_eq!((rec.kind, rec.name.as_str()), (req.kind, req.name.as_str()));
    assert_ne!(rec.input_hash, req.input_hash);
}

/// Code that requests another kind of operation at a recorded position parks the run `nondeterministic`.
pub async fn determinism_violation_by_kind(env: &dyn ContractEnv) {
    let sim = Sim::new(env).await;
    let (_, b) = diverge(&sim, 3).await;
    let v = violation(b);
    let (rec, req) = (v.recorded.must("recorded"), v.requested.must("requested"));
    assert_eq!((rec.kind, req.kind), (EntryKind::Step, EntryKind::Timer));
}

/// A body that returns while recorded entries remain parks the run `nondeterministic` (trailing entries).
pub async fn trailing_entries_violation(env: &dyn ContractEnv) {
    let sim = Sim::new(env).await;
    let (_, b) = diverge(&sim, 4).await;
    let v = violation(b);
    assert_eq!(v.seq, 1);
    assert_eq!(v.recorded.must("recorded").kind, EntryKind::PromiseAwait);
    assert_eq!(v.requested, None);
}

/// A crash after the at-most-once effect but before its result: the replay records `indeterminate` and never
/// invokes the closure again (fake recipient counter = 1).
pub async fn at_most_once_crash_after_effect_indeterminate(env: &dyn ContractEnv) {
    let sim = Sim::new(env).await;
    let id = sim.start(script("amo")).await;
    sim.probe.set_hang("send", true);
    sim.crash_at(&sim.worker(1), "send").await;
    assert_eq!(sim.fx.entry(id, 1).await.state, EntryState::Started);
    sim.probe.set_hang("send", false);
    sim.expire_lease().await;
    sim.pass(&sim.worker(2)).await;
    let r = sim.fx.run(id).await;
    assert_eq!(
        (r.status, r.output),
        (RunStatus::Completed, Some(json!("indeterminate")))
    );
    assert_eq!(sim.fx.entry(id, 1).await.state, EntryState::Indeterminate);
    assert_eq!(sim.probe.count("send"), 1);
}

/// A crash before the at-most-once marker: the replay executes the closure exactly once.
pub async fn at_most_once_crash_before_marker_reexecutes_once(env: &dyn ContractEnv) {
    let sim = Sim::new(env).await;
    let id = sim.start(script("amo")).await;
    sim.probe.set_hang("pre", true);
    sim.crash_at(&sim.worker(1), "pre").await;
    assert!(
        sim.fx.journal(id).await.is_empty(),
        "no marker before the crash"
    );
    sim.probe.set_hang("pre", false);
    sim.expire_lease().await;
    sim.pass(&sim.worker(2)).await;
    let r = sim.fx.run(id).await;
    assert_eq!(
        (r.status, r.output),
        (RunStatus::Completed, Some(json!("ok")))
    );
    assert_eq!(sim.probe.count("send"), 1);
    assert_eq!(sim.probe.count("pre"), 2);
}

/// An approval parked before a restart is resolved afterwards and completes on a new worker.
pub async fn approval_flow_resolve_after_restart(env: &dyn ContractEnv) {
    let sim = Sim::new(env).await;
    let id = sim.start(script("approval")).await;
    sim.pass(&sim.worker(1)).await;
    let r = sim.fx.run(id).await;
    assert_eq!(
        (r.status, r.wait_ref.as_deref()),
        (RunStatus::Waiting, Some("approval"))
    );
    let resolver = PromiseResolver::new(sim.fx.store.clone(), Some(sim.fx.env.wake()));
    assert_eq!(
        resolver
            .resolve(&id, "approval", &json!({"approved": true}), "owner")
            .await
            .must("resolve"),
        ResolveOutcome::Settled
    );
    sim.pass(&sim.worker(2)).await;
    let r = sim.fx.run(id).await;
    assert_eq!(
        (r.status, r.output),
        (RunStatus::Completed, Some(json!({"approved": true})))
    );
}

/// A `sleep_until` survives a restart: nothing runs before the wake time, the run completes at it.
pub async fn quota_sleep_until_survives_restart(env: &dyn ContractEnv) {
    let sim = Sim::new(env).await;
    let at = sim.fx.now().await + 60_000;
    let id = sim.start(json!({"script": "sleep_until", "at": at})).await;
    sim.pass(&sim.worker(1)).await;
    let r = sim.fx.run(id).await;
    assert_eq!(
        (r.wait_kind, r.next_wake_at_ms),
        (Some(WaitKind::Timer), Some(at))
    );
    let w2 = sim.worker(2);
    sim.advance(59_999).await;
    assert_eq!(sim.pass(&w2).await.claimed, 0);
    sim.advance(1).await;
    sim.pass(&w2).await;
    let r = sim.fx.run(id).await;
    assert_eq!(
        (r.status, r.output),
        (RunStatus::Completed, Some(json!("woke")))
    );
    assert_eq!(sim.fx.entry(id, 0).await.wake_at_ms, Some(at));
}

/// Awaiting a promise while holding a lock fails the run (`lock_held_across_suspend`) and releases the lock.
pub async fn lock_held_across_await_fails_run(env: &dyn ContractEnv) {
    let sim = Sim::new(env).await;
    let id = sim.start(script("lock_await")).await;
    sim.pass(&sim.worker(1)).await;
    let r = sim.fx.run(id).await;
    assert_eq!(r.status, RunStatus::Failed);
    assert_eq!(r.failure.must("failure").code, "lock_held_across_suspend");
    // The key is free again.
    let (_, lease) = sim.fx.running(json!("other")).await;
    assert_eq!(
        sim.fx
            .store
            .lock_acquire(&lease, &[], super::fixture::acquire(0, "k"), "k")
            .await
            .must("acquire"),
        crate::store::LockOutcome::Granted
    );
}

/// A run that keeps killing its worker fails with `reclaim_limit` instead of looping.
pub async fn reclaim_limit_fails_run(env: &dyn ContractEnv) {
    let sim = Sim::new(env).await;
    let id = sim.start(script("hang")).await;
    sim.probe.set_hang("h", true);
    let config = |n| WorkerConfig {
        max_reclaims: 1,
        ..Sim::config(n)
    };
    for n in 1..=2 {
        sim.crash_at(&sim.worker_with(config(n)), "h").await;
        sim.expire_lease().await;
    }
    sim.pass(&sim.worker_with(config(3))).await;
    let r = sim.fx.run(id).await;
    assert_eq!(r.status, RunStatus::Failed);
    assert_eq!(r.failure.must("failure").code, "reclaim_limit");
    assert_eq!(r.reclaim_count, 2);
    assert_eq!(
        sim.probe.count("h"),
        2,
        "the body is not replayed at the limit"
    );
}

/// A panic in the workflow body fails the run with code `panic`.
pub async fn panic_in_body_fails_run(env: &dyn ContractEnv) {
    let sim = Sim::new(env).await;
    let id = sim.start(script("panic_body")).await;
    sim.pass(&sim.worker(1)).await;
    let r = sim.fx.run(id).await;
    assert_eq!(r.status, RunStatus::Failed);
    assert_eq!(r.failure.must("failure").code, "panic");
}

/// A panic inside a step closure is a retryable attempt error; the step succeeds on its retry.
pub async fn panic_in_step_retried(env: &dyn ContractEnv) {
    let sim = Sim::new(env).await;
    let id = sim.start(script("panic_step")).await;
    let w = sim.worker(1);
    sim.pass(&w).await;
    let r = sim.fx.run(id).await;
    assert_eq!(
        (r.status, r.wait_kind),
        (RunStatus::Waiting, Some(WaitKind::Retry))
    );
    let e = sim.fx.entry(id, 0).await;
    assert_eq!(
        (e.state, e.failure.must("failure").code.as_str()),
        (EntryState::RetryWait, "panic")
    );
    sim.advance(1_000).await;
    sim.pass(&w).await;
    let r = sim.fx.run(id).await;
    assert_eq!((r.status, r.output), (RunStatus::Completed, Some(json!(2))));
    assert_eq!(sim.probe.count("s"), 2);
}

/// Runs `work` (a worker pass or loop) together with `driver`. A `work` that ends before `driver` is a failure
/// (the driver would wait forever).
async fn drive<T: std::fmt::Debug>(
    work: impl std::future::Future<Output = Result<T, crate::error::ZaaminError>>,
    driver: impl std::future::Future<Output = ()>,
) -> T {
    tokio::pin!(work);
    tokio::select! {
        biased;
        r = &mut work => panic!("the worker ended before the case's driver: {r:?}"),
        () = driver => {}
    }
    work.await.must("worker")
}

/// Drives a pass while the case requests cancel once point `c` is reached and lets one renewal happen.
async fn cancel_during_closure(sim: &Sim<'_>, id: RunId) {
    let w = sim.worker(1);
    let driver = async {
        sim.probe.entered("c").await;
        assert_eq!(
            sim.fx.store.cancel_run(&id, "user").await.must("cancel"),
            CancelOutcome::Requested
        );
        sim.advance(RENEW_MS).await;
    };
    drive(w.run_once(), driver).await;
}

/// A cancel request reaches a running step closure through `StepCtx::cancel` at the next renewal.
pub async fn cancel_signal_reaches_step_closure(env: &dyn ContractEnv) {
    let sim = Sim::new(env).await;
    let id = sim.start(script("cancel_step")).await;
    cancel_during_closure(&sim, id).await;
    assert!(sim.probe.cancel_seen.load(Ordering::SeqCst));
    assert_eq!(sim.status(id).await, RunStatus::Cancelled);
    let e = sim.fx.entry(id, 0).await;
    assert_eq!(
        (e.state, e.output),
        (EntryState::Completed, Some(json!("stopped")))
    );
}

/// A cancel while an at-most-once closure runs: the closure's result is recorded, then the run is cancelled.
pub async fn amo_cancel_during_closure_records_result(env: &dyn ContractEnv) {
    let sim = Sim::new(env).await;
    let id = sim.start(script("amo_cancel")).await;
    cancel_during_closure(&sim, id).await;
    assert_eq!(sim.status(id).await, RunStatus::Cancelled);
    let e = sim.fx.entry(id, 0).await;
    assert_eq!(
        (e.kind, e.state),
        (EntryKind::StepAmo, EntryState::Completed)
    );
    assert_eq!(e.output, Some(json!("stopped")));
}

/// Cancel requested, then the worker dies inside an at-most-once closure: after restart the run is cancelled
/// without replay and the marker is `indeterminate`.
pub async fn amo_cancel_then_crash_finalizes_indeterminate(env: &dyn ContractEnv) {
    let sim = Sim::new(env).await;
    let id = sim.start(script("amo_hang")).await;
    sim.probe.set_hang("c", true);
    sim.crash_at(&sim.worker(1), "c").await;
    assert_eq!(
        sim.fx.store.cancel_run(&id, "user").await.must("cancel"),
        CancelOutcome::Requested
    );
    sim.probe.set_hang("c", false);
    sim.expire_lease().await;
    sim.pass(&sim.worker(2)).await;
    assert_eq!(sim.status(id).await, RunStatus::Cancelled);
    assert_eq!(sim.fx.entry(id, 0).await.state, EntryState::Indeterminate);
    assert_eq!(sim.probe.count("c"), 1, "not replayed");
}

/// A cancel requested after the claim and before a `Deadline::None` await (no renewal, no hint, no resolve):
/// the run is cancelled within the same pass.
pub async fn cancel_between_renewal_and_park_finalizes(env: &dyn ContractEnv) {
    let sim = Sim::new(env).await;
    let id = sim.start(script("gate_then_await")).await;
    let w = sim.worker(1);
    let driver = async {
        sim.probe.entered("gate").await;
        assert_eq!(
            sim.fx.store.cancel_run(&id, "user").await.must("cancel"),
            CancelOutcome::Requested
        );
        sim.probe.release.notify_one();
    };
    drive(w.run_once(), driver).await;
    assert_eq!(sim.status(id).await, RunStatus::Cancelled);
    assert_eq!(
        sim.fx.settlement(id, "p").await,
        Some(crate::promise::PromiseSettlement::Cancelled)
    );
}

/// Graceful shutdown: in-flight runs get the grace period, then their leases are released (run `queued`).
pub async fn graceful_shutdown_releases_leases(env: &dyn ContractEnv) {
    let sim = Sim::new(env).await;
    let id = sim.start(script("hang")).await;
    sim.probe.set_hang("h", true);
    let w = sim.worker(1);
    let (source, shutdown) = CancelSignal::pair();
    let driver = async {
        sim.probe.entered("h").await;
        source.fire();
        let grace_end = sim.clock.now_ms() + i64::try_from(GRACE_MS).unwrap_or(0);
        let mut spins = 0;
        while sim.clock.next_sleeper_deadline() != Some(grace_end) {
            spins += 1;
            assert!(
                spins < 100_000,
                "the worker never started its shutdown grace"
            );
            tokio::task::yield_now().await;
        }
        sim.advance(GRACE_MS).await;
    };
    drive(w.run(shutdown), driver).await;
    let r = sim.fx.run(id).await;
    assert_eq!(r.status, RunStatus::Queued);
    assert_eq!((r.lease_worker_id, r.lease_expires_at_ms), (None, None));
    assert_eq!(r.lease_epoch, 1);
}

/// A step output with U+0000 is a recorded `output_encode` step failure (the closure ran once, no reclaim
/// loop); a run output with it fails the run `nul_character`; a failure message with it is stored without it.
pub async fn nul_outputs_fail_cleanly(env: &dyn ContractEnv) {
    let sim = Sim::new(env).await;
    let w = sim.worker(1);
    let id = sim.start(script("nul")).await;
    sim.pass(&w).await;
    let r = sim.fx.run(id).await;
    assert_eq!(
        (r.status, r.failure.map(|f| f.code)),
        (RunStatus::Failed, Some("nul_character".to_owned()))
    );
    let e = sim.fx.entry(id, 0).await;
    assert_eq!(
        (e.state, e.failure.map(|f| f.code)),
        (EntryState::Failed, Some("output_encode".to_owned()))
    );
    assert_eq!(sim.probe.count("n"), 1);
    let id = sim.start(script("nul_failure")).await;
    sim.pass(&w).await;
    let r = sim.fx.run(id).await;
    assert_eq!(r.status, RunStatus::Failed);
    assert_eq!(
        r.failure.map(|f| (f.code, f.message)),
        Some(("own".to_owned(), "ab".to_owned()))
    );
}

/// A run output the worker accepts but the store refuses (the worker's `payload_max_bytes` is larger than the
/// store's default limit) fails the run with the refusal's code at once, instead of leaving it `running` until
/// lease expiry and replaying it into `reclaim_limit`.
pub async fn store_refused_output_fails_run(env: &dyn ContractEnv) {
    let sim = Sim::new(env).await;
    let store_max = crate::limits::DEFAULT_PAYLOAD_MAX_BYTES;
    let w = sim.worker_with(WorkerConfig {
        payload_max_bytes: store_max.saturating_mul(2),
        ..Sim::config(1)
    });
    let id = sim
        .start(json!({"script": "big_output", "bytes": store_max}))
        .await;
    sim.pass(&w).await;
    let r = sim.fx.run(id).await;
    assert_eq!(
        (r.status, r.failure.map(|f| f.code), r.output),
        (
            RunStatus::Failed,
            Some("payload_too_large".to_owned()),
            None
        )
    );
    assert_eq!(r.reclaim_count, 0);
}

/// `contract.other` v1: completes at once (a second workflow for multi-worker cases).
struct Other;

#[async_trait::async_trait]
impl Workflow for Other {
    type Input = Value;
    type Output = Value;
    const NAME: &'static str = "contract.other";
    const VERSION: u32 = 1;

    async fn run(
        &self,
        _ctx: &mut crate::context::WorkflowContext,
        input: Value,
    ) -> Result<Value, WorkflowError> {
        Ok(input)
    }
}

/// A run of a version no worker registers any more, cancelled while its worker was dead and holding a key: the
/// next pass of any worker finalizes it `cancelled` and hands the key on; nothing parks it `version_missing`.
/// No wake hint is used (run_once passes only).
pub async fn cancel_of_unregistered_version_finalized_by_worker(env: &dyn ContractEnv) {
    let sim = Sim::new(env).await;
    let s = &sim.fx.store;
    let id = sim
        .fx
        .start_req(EnqueueRequest {
            workflow: wf_unregistered(),
            ..req(json!("old code"))
        })
        .await;
    let old = s
        .claim(
            &super::fixture::worker(9),
            &[wf_unregistered()],
            1,
            LEASE_MS,
        )
        .await
        .must("the old worker claims")
        .pop()
        .must("claimed");
    assert_eq!(
        s.lock_acquire(&old.lease, &[], acquire(0, "k"), "k")
            .await
            .must("lock"),
        LockOutcome::Granted
    );
    assert_eq!(
        s.cancel_run(&id, "stop").await.must("cancel"),
        CancelOutcome::Requested
    );
    sim.expire_lease().await;
    let report = sim.pass(&sim.worker(1)).await;
    assert_eq!((report.claimed, report.version_missing), (1, 0));
    assert_eq!(sim.status(id).await, RunStatus::Cancelled);
    let (_, lease) = sim.fx.running(json!("next")).await;
    assert_eq!(
        s.lock_acquire(&lease, &[], acquire(0, "k"), "k")
            .await
            .must("acquire"),
        LockOutcome::Granted,
        "the key is free again"
    );
}

/// Version availability is shared: a worker does not sweep a run whose key another live worker registers, and a
/// worker that is already running requeues `version_missing` runs of its keys at its next heartbeat period
/// (codex M1 review Part 2). No wake hint is used.
pub async fn version_missing_requeued_by_running_worker(env: &dyn ContractEnv) {
    let sim = Sim::new(env).await;
    let mut other = Registry::new();
    other.register(Other).must("register");
    let b = Worker::new(
        sim.fx.store.clone(),
        sim.fx.env.wake(),
        Arc::new(other),
        sim.clock.clone(),
        Arc::new(SeqIdGen::new()),
        Arc::new(SeqEntropy::new(7)),
        sim.clock.clone(),
        Sim::config(2),
    )
    .must("worker b");
    let a = sim.worker(1);
    // Worker b alone: nobody serves contract.w v1, so its run is parked.
    let id = sim.start(script("two_steps")).await;
    assert_eq!(sim.pass(&b).await.version_missing, 1);
    assert_eq!(sim.status(id).await, RunStatus::VersionMissing);
    // Worker a's first pass heartbeats and requeues it; the next pass runs it.
    let first = sim.pass(&a).await;
    assert_eq!(first.requeued, 1);
    assert!(first.loop_immediately());
    sim.pass(&a).await;
    assert_eq!(sim.status(id).await, RunStatus::Completed);
    // While worker a is live, worker b leaves its runs alone.
    let id2 = sim.start(script("two_steps")).await;
    assert_eq!(sim.pass(&b).await.version_missing, 0);
    assert_eq!(sim.status(id2).await, RunStatus::Queued);
    sim.pass(&a).await;
    assert_eq!(sim.status(id2).await, RunStatus::Completed);
}

/// A committed step output and a settlement observed live are the values every replay observes: numbers that
/// PostgreSQL `JSONB` rewrites (`1e18`, `-0.0`) must not change between the first execution and its replay, or a
/// later operation that takes them as input is a false determinism violation (codex M1 review Part 1 #6).
pub async fn step_numbers_replay_identically(env: &dyn ContractEnv) {
    let sim = Sim::new(env).await;
    let id = sim.start(script("numbers")).await;
    let w = sim.worker(1);
    sim.fx
        .store
        .resolve_promise(&id, "v", crate::testkit::workflows::numbers(), "contract")
        .await
        .must("resolve v");
    sim.pass(&w).await;
    let r = sim.fx.run(id).await;
    assert_eq!(
        (r.status, r.wait_ref.as_deref()),
        (RunStatus::Waiting, Some("p"))
    );
    sim.fx
        .store
        .resolve_promise(&id, "p", json!(1), "contract")
        .await
        .must("resolve p");
    sim.pass(&w).await;
    let r = sim.fx.run(id).await;
    assert_eq!(
        (r.status, r.block_detail),
        (RunStatus::Completed, None),
        "the replay observes the numbers of the first execution"
    );
    for step in ["b", "c"] {
        assert_eq!(sim.probe.count(step), 1, "step {step} not re-run");
    }
}

/// An output that does not decode back into the step's type (a NaN encodes as `null`) is recorded as the step
/// failure `output_encode` instead of a success that fails the replay (codex M1 review Part 1 #6).
pub async fn undecodable_step_output_is_a_step_failure(env: &dyn ContractEnv) {
    let sim = Sim::new(env).await;
    let id = sim.start(script("nan")).await;
    let w = sim.worker(1);
    sim.pass(&w).await;
    let r = sim.fx.run(id).await;
    assert_eq!(
        (r.status, r.wait_ref.as_deref()),
        (RunStatus::Waiting, Some("p"))
    );
    for seq in [0, 1] {
        let e = sim.fx.entry(id, seq).await;
        assert_eq!(e.state, EntryState::Failed);
        assert_eq!(e.failure.must("failure").code, "output_encode");
    }
    sim.fx
        .store
        .resolve_promise(&id, "p", json!(1), "contract")
        .await
        .must("resolve");
    sim.pass(&w).await;
    let r = sim.fx.run(id).await;
    assert_eq!(
        (r.status, r.output),
        (
            RunStatus::Completed,
            Some(json!({"step": "output_encode", "amo": "output_encode"}))
        )
    );
}

/// A journal with a hole (no row at seq 0, a row at seq 1) runs no new code: the run parks `nondeterministic`
/// before any closure is invoked (codex M1 review Part 1 #7, G10).
pub async fn journal_hole_blocks_before_running_code(env: &dyn ContractEnv) {
    let sim = Sim::new(env).await;
    let id = sim.start(script("two_steps")).await;
    let lease = sim.fx.claim_only(id, 1).await.lease;
    let b = NewEntry {
        input_hash: crate::canon::digest("step", "b", &json!(2)),
        ..step(1, "b", EntryState::Completed, Some(json!("b")))
    };
    sim.fx
        .store
        .record_step_result(&lease, &[], b, None)
        .await
        .must("seq 1");
    sim.expire_lease().await;
    sim.pass(&sim.worker(2)).await;
    assert_eq!(sim.probe.count("a"), 0, "no code runs at the hole");
    let r = sim.fx.run(id).await;
    assert_eq!(r.status, RunStatus::Nondeterministic);
    let v = violation(r.block_reason().must("block reason"));
    assert_eq!((v.seq, v.recorded), (0, None));
    assert_eq!(v.requested.must("requested").name, "a");
}

/// Changed code that misuses a held lock where the journal recorded another operation parks the run
/// `nondeterministic` with its locks, instead of failing it and releasing them (codex M1 review Part 1 #7, G10).
pub async fn determinism_checked_before_lock_misuse(env: &dyn ContractEnv) {
    let sim = Sim::new(env).await;
    sim.probe.set_hang("x", true);
    for n in 0..7_u32 {
        sim.probe.variant.store(0, Ordering::SeqCst);
        let id = sim.start(json!({"script": "lock_variant", "n": n})).await;
        sim.crash_at(&sim.worker(1), "x").await;
        sim.probe.variant.store(1, Ordering::SeqCst);
        sim.expire_lease().await;
        sim.pass(&sim.worker(2)).await;
        let r = sim.fx.run(id).await;
        assert_eq!(r.status, RunStatus::Nondeterministic, "variant {n}");
        let v = violation(r.block_reason().must("block reason"));
        assert_eq!((v.seq, v.recorded.must("recorded").name), (1, "a".into()));
    }
}
