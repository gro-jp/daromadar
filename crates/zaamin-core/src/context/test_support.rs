//! Engine test harness over `MemJournal` and `SimulatedClock` (unit tests only).

use std::future::Future;
use std::sync::Arc;

use serde_json::json;

use super::{EngineDeps, RunSignals, WorkflowContext};
use crate::admin::{PromiseResolver, RunAdmin, StartOptions};
use crate::canon;
use crate::ids::{LeaseToken, RunId, WorkerId, WorkflowKey};
use crate::inject::{Clock, Entropy, IdGen, Sleeper};
use crate::mem::{MemJournal, MemWake};
use crate::state::EntryKind;
use crate::store::{ClaimedRun, EnqueueRequest, JournalEntry, JournalStore, RunRecord};
use crate::testkit::{SeqEntropy, SeqIdGen, SimulatedClock};
use crate::worker::{Worker, WorkerConfig};
use crate::workflow::{Registry, Workflow};

/// Start of the simulated clock.
pub(crate) const T0: i64 = 1_000_000;

/// A context over a `MemJournal` that knows nothing of its lease (every store write is `LeaseLost`).
pub(crate) fn detached_context() -> WorkflowContext {
    let clock = SimulatedClock::new(T0);
    let ids: Arc<dyn IdGen> = Arc::new(SeqIdGen::new());
    let store: Arc<dyn JournalStore> = MemJournal::new(clock.clone(), Arc::clone(&ids));
    let deps = Arc::new(EngineDeps {
        store,
        clock: clock.clone(),
        ids,
        entropy: Arc::new(SeqEntropy::new(7)),
        sleeper: clock,
        payload_max_bytes: crate::limits::DEFAULT_PAYLOAD_MAX_BYTES,
        inline_backoff_max_ms: 2_000,
    });
    let run_id = RunId(uuid::Uuid::from_u128(1));
    let claimed = ClaimedRun {
        lease: LeaseToken {
            run_id,
            worker_id: WorkerId("detached".into()),
            epoch: 1,
            incarnation: 1,
        },
        workflow: WorkflowKey {
            name: "test".into(),
            version: 1,
        },
        input: json!(null),
        unreadable: false,
        lease_expires_at_ms: T0 + 30_000,
        db_now_ms: T0,
        reclaim_count: 0,
        cancel_requested: false,
        claim_count: 1,
        labels: json!({}),
        schedule: None,
    };
    WorkflowContext::new(deps, &claimed, Vec::new(), RunSignals::new(false))
}

/// A worker over a `MemJournal` with a simulated clock.
pub(crate) struct Harness {
    pub(crate) clock: Arc<SimulatedClock>,
    pub(crate) mem: Arc<MemJournal>,
    pub(crate) store: Arc<dyn JournalStore>,
    pub(crate) wake: MemWake,
    pub(crate) ids: Arc<dyn IdGen>,
    pub(crate) registry: Arc<Registry>,
    pub(crate) worker: Worker,
    pub(crate) admin: RunAdmin,
    pub(crate) resolver: PromiseResolver,
}

/// The test worker's config: id `w1`, §9.1 defaults otherwise.
pub(crate) fn test_config() -> WorkerConfig {
    WorkerConfig::new(WorkerId("w1".into()), "host", 1)
}

impl Harness {
    /// A harness with the default test config.
    pub(crate) fn new(register: impl FnOnce(&mut Registry)) -> Self {
        Self::with_config(register, |_| {})
    }

    /// A harness whose config is adjusted by `tweak`.
    pub(crate) fn with_config(
        register: impl FnOnce(&mut Registry),
        tweak: impl FnOnce(&mut WorkerConfig),
    ) -> Self {
        let clock = SimulatedClock::new(T0);
        let ids: Arc<dyn IdGen> = Arc::new(SeqIdGen::new());
        let mem = MemJournal::new(clock.clone(), Arc::clone(&ids));
        let store: Arc<dyn JournalStore> = mem.clone();
        let wake = mem.wake();
        let mut reg = Registry::new();
        register(&mut reg);
        let registry = Arc::new(reg);
        let mut cfg = test_config();
        tweak(&mut cfg);
        let worker = Self::worker_with(&clock, &store, &wake, &ids, &registry, cfg);
        let admin = RunAdmin::new(Arc::clone(&store), Arc::clone(&registry), None);
        let resolver = PromiseResolver::new(Arc::clone(&store), None);
        Self {
            clock,
            mem,
            store,
            wake,
            ids,
            registry,
            worker,
            admin,
            resolver,
        }
    }

    /// Another worker over the same store, clock and id generator (ids never collide with the store's).
    pub(crate) fn worker_with(
        clock: &Arc<SimulatedClock>,
        store: &Arc<dyn JournalStore>,
        wake: &MemWake,
        ids: &Arc<dyn IdGen>,
        registry: &Arc<Registry>,
        cfg: WorkerConfig,
    ) -> Worker {
        let c: Arc<dyn Clock> = clock.clone();
        let s: Arc<dyn Sleeper> = clock.clone();
        let ids = Arc::clone(ids);
        let entropy: Arc<dyn Entropy> = Arc::new(SeqEntropy::new(42));
        Worker::new(
            Arc::clone(store),
            Arc::new(wake.with_sleeper(Arc::clone(&s))),
            Arc::clone(registry),
            c,
            ids,
            entropy,
            s,
            cfg,
        )
        .unwrap()
    }

    /// Starts a run of `W` and returns its id.
    pub(crate) async fn start<W: Workflow>(&self, input: &W::Input) -> RunId {
        self.admin
            .start::<W>(input, StartOptions::default())
            .await
            .unwrap()
            .run_id()
    }

    /// Enqueues a run under an explicit key (bypassing the registry).
    pub(crate) async fn enqueue_raw(
        &self,
        name: &str,
        version: u32,
        input: serde_json::Value,
    ) -> RunId {
        self.store
            .enqueue(EnqueueRequest {
                workflow: WorkflowKey::new(name, version).unwrap(),
                input,
                run_id: None,
                idempotency_key: None,
                priority: 0,
                not_before_ms: None,
                labels: json!({}),
                parent: None,
                schedule: None,
            })
            .await
            .unwrap()
            .run_id()
    }

    /// The run row.
    pub(crate) async fn run(&self, id: RunId) -> RunRecord {
        self.store.get_run(&id).await.unwrap().unwrap()
    }

    /// The run's journal.
    pub(crate) async fn journal(&self, id: RunId) -> Vec<JournalEntry> {
        self.store.load_journal_unfenced(&id).await.unwrap()
    }

    /// One `run_once` pass, driving the simulated clock whenever every task is blocked on a sleeper.
    pub(crate) async fn pass(&self) -> crate::worker::PassReport {
        drive(&self.clock, self.worker.run_once()).await.unwrap()
    }
}

/// Polls `fut` to completion; whenever it is pending after a yield, advances the clock to the earliest pending
/// sleeper (attempt timeouts, inline backoff, renewal).
pub(crate) async fn drive<F: Future>(clock: &SimulatedClock, fut: F) -> F::Output {
    let mut fut = std::pin::pin!(fut);
    for _ in 0..10_000 {
        tokio::select! {
            biased;
            v = &mut fut => return v,
            () = tokio::task::yield_now() => {}
        }
        // Let other tasks (spawned executions, the test's helpers) run before moving time.
        for _ in 0..8 {
            tokio::task::yield_now().await;
        }
        if let Some(d) = clock.next_sleeper_deadline() {
            clock.set_ms(d.max(clock.now_ms())).unwrap();
        }
    }
    panic!("drive: future did not complete");
}

/// The input hash the context computes for a step.
pub(crate) fn step_hash(kind: EntryKind, name: &str, input: &serde_json::Value) -> [u8; 32] {
    canon::digest(kind.as_str(), name, input)
}

/// A workflow body as a closure.
pub(crate) type ScriptFn = dyn for<'a> Fn(
        &'a mut WorkflowContext,
        serde_json::Value,
    ) -> futures::future::BoxFuture<
        'a,
        Result<serde_json::Value, crate::workflow::WorkflowError>,
    > + Send
    + Sync;

/// Workflow `script` v1 whose body is a closure.
pub(crate) struct Script(pub(crate) Arc<ScriptFn>);

/// Builds a [`Script`].
pub(crate) fn script<F>(f: F) -> Script
where
    F: for<'a> Fn(
            &'a mut WorkflowContext,
            serde_json::Value,
        ) -> futures::future::BoxFuture<
            'a,
            Result<serde_json::Value, crate::workflow::WorkflowError>,
        > + Send
        + Sync
        + 'static,
{
    Script(Arc::new(f))
}

#[async_trait::async_trait]
impl Workflow for Script {
    type Input = serde_json::Value;
    type Output = serde_json::Value;
    const NAME: &'static str = "script";
    const VERSION: u32 = 1;

    async fn run(
        &self,
        ctx: &mut WorkflowContext,
        input: serde_json::Value,
    ) -> Result<serde_json::Value, crate::workflow::WorkflowError> {
        (self.0)(ctx, input).await
    }
}

/// `WorkflowError::Failed` with `code`.
pub(crate) fn failed(code: &str) -> crate::workflow::WorkflowError {
    crate::workflow::WorkflowError::Failed(crate::workflow::RunFailure::new(code, "test").unwrap())
}

/// A context over the harness store for a fabricated claim with `journal` (corrupt-journal tests).
pub(crate) fn context_with_journal(
    journal: Vec<JournalEntry>,
    cancel_requested: bool,
) -> WorkflowContext {
    let mut ctx = detached_context();
    let claimed = ClaimedRun {
        lease: ctx.lease.clone(),
        workflow: ctx.workflow.clone(),
        input: json!(null),
        unreadable: false,
        lease_expires_at_ms: T0 + 30_000,
        db_now_ms: T0,
        reclaim_count: 0,
        cancel_requested,
        claim_count: 1,
        labels: json!({}),
        schedule: None,
    };
    ctx = WorkflowContext::new(
        Arc::clone(&ctx.deps),
        &claimed,
        journal,
        RunSignals::new(false),
    );
    ctx
}

use crate::testkit::FaultyStore;

impl Harness {
    /// A harness whose worker (and admin) go through a [`FaultyStore`] wrapper of the store.
    pub(crate) fn flaky(
        register: impl FnOnce(&mut Registry),
        tweak: impl FnOnce(&mut WorkerConfig),
    ) -> (Self, Arc<FaultyStore>) {
        let mut h = Self::with_config(register, tweak);
        let flaky = FaultyStore::new(Arc::clone(&h.mem) as Arc<dyn JournalStore>);
        h.store = flaky.clone();
        let cfg = h.worker.config().clone();
        h.worker = Self::worker_with(&h.clock, &h.store, &h.wake, &h.ids, &h.registry, cfg);
        h.admin = RunAdmin::new(Arc::clone(&h.store), Arc::clone(&h.registry), None);
        h.resolver = PromiseResolver::new(Arc::clone(&h.store), None);
        (h, flaky)
    }
}
