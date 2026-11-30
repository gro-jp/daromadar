//! `kill -9` of a worker process in the middle of a step (spec 11 §3.3 M1 integration exit): a helper process
//! claims the run, commits step `one`, enters step `two` and hangs; the test kills it with SIGKILL, lets the lease
//! expire by the database clock, and a second worker in this process completes the run without re-running the
//! committed step.
//!
//! The helper is this test binary running the same test again: the argument [`HELPER_ARG`] says that it is the
//! helper, and the database URL comes on its standard input (no environment variable: spec 11 §5.3 lists them all).

use std::sync::Arc;
use std::time::Duration;

use serde_json::{Value, json};
use sqlx::PgPool;
use zaamin_core::system::{OsEntropy, SystemClock, TokioSleeper, UuidV7Gen};
use zaamin_core::{
    AttemptError, EnqueueRequest, EntryState, JournalStore, MemWake, Registry, RunFailure,
    RunStatus, StepOptions, Worker, WorkerConfig, WorkerId, Workflow, WorkflowContext,
    WorkflowError, WorkflowKey,
};
use zaamin_pg::PgJournal;

use super::env::{LEASE_MS, PgEnv, app_pool};
use crate::support::system;

/// Extra argument of the helper process. libtest takes it for one more test name, which no test has.
const HELPER_ARG: &str = "zaamin-crash-helper";
/// The test's libtest name.
const TEST_NAME: &str = "pg::crash::kill_9_mid_step_then_second_worker_completes";
/// The helper's worker id.
const HELPER_WORKER: &str = "crash-helper";

/// `it.crash` v1: steps `one`, `two`, `three`; each closure records its effect in `zaamin_test.effects` (the
/// fake recipient) before returning, and the step named by `hang_at` then never returns.
struct Recorder {
    effects: PgPool,
    hang_at: Option<&'static str>,
}

#[async_trait::async_trait]
impl Workflow for Recorder {
    type Input = Value;
    type Output = Value;
    const NAME: &'static str = "it.crash";
    const VERSION: u32 = 1;

    async fn run(&self, ctx: &mut WorkflowContext, _input: Value) -> Result<Value, WorkflowError> {
        let mut out = Vec::new();
        for name in ["one", "two", "three"] {
            let pool = self.effects.clone();
            let hang = self.hang_at == Some(name);
            let v = ctx
                .step(name, &name, StepOptions::default(), move |sc| {
                    let pool = pool.clone();
                    async move {
                        sqlx::query("INSERT INTO zaamin_test.effects (step, pid) VALUES ($1, $2)")
                            .bind(&sc.name)
                            .bind(i32::try_from(system::pid()).unwrap_or(-1))
                            .execute(&pool)
                            .await
                            .map_err(|e| AttemptError::retryable("effects", e.to_string()))?;
                        if hang {
                            std::future::pending::<()>().await;
                        }
                        Ok::<_, AttemptError>(json!(sc.name))
                    }
                })
                .await?
                .map_err(|f| WorkflowError::Failed(RunFailure::new(f.code, f.message).unwrap()))?;
            out.push(v);
        }
        Ok(json!(out))
    }
}

fn worker(
    store: Arc<dyn JournalStore>,
    effects: PgPool,
    hang_at: Option<&'static str>,
    id: &str,
) -> Worker {
    let mut registry = Registry::new();
    registry.register(Recorder { effects, hang_at }).unwrap();
    Worker::new(
        store,
        Arc::new(MemWake::new()),
        Arc::new(registry),
        Arc::new(SystemClock),
        Arc::new(UuidV7Gen),
        Arc::new(OsEntropy),
        Arc::new(TokioSleeper),
        WorkerConfig {
            lease_ms: LEASE_MS,
            renew_every_ms: 10_000,
            ..WorkerConfig::new(WorkerId(id.to_owned()), "it-host", system::pid())
        },
    )
    .unwrap()
}

/// The helper process: claims the run and hangs inside step `two` until it is killed.
async fn helper_worker_process() {
    let url = system::stdin_line().expect("database URL");
    let pool = app_pool(&url, 4).await;
    let store = Arc::new(PgJournal::new(pool.clone(), Arc::new(UuidV7Gen)));
    let w = worker(store, pool, Some("two"), HELPER_WORKER);
    // Bounded, so a helper whose parent died does not linger.
    let _ = tokio::time::timeout(Duration::from_secs(120), w.run_once()).await;
}

async fn effects(env: &PgEnv, step: &str) -> (i64, i64) {
    sqlx::query_as("SELECT count(*), count(DISTINCT pid) FROM zaamin_test.effects WHERE step = $1")
        .bind(step)
        .fetch_one(&env.owner)
        .await
        .unwrap()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn kill_9_mid_step_then_second_worker_completes() {
    if system::has_arg(HELPER_ARG) {
        helper_worker_process().await;
        // The parent kills the helper inside step `two`; a helper that gets here must not look like a pass.
        panic!("the helper was not killed");
    }
    let Some(env) = PgEnv::new().await else {
        return;
    };
    for stmt in [
        "CREATE TABLE zaamin_test.effects (step TEXT NOT NULL, pid INTEGER NOT NULL)",
        "GRANT SELECT, INSERT ON zaamin_test.effects TO daromadar_app",
    ] {
        sqlx::query(stmt).execute(&env.owner).await.unwrap();
    }
    let id = env
        .store
        .enqueue(EnqueueRequest {
            workflow: WorkflowKey::new(Recorder::NAME, Recorder::VERSION).unwrap(),
            ..super::env::req(json!(null))
        })
        .await
        .unwrap()
        .run_id();
    let mut child = system::spawn_self(TEST_NAME, HELPER_ARG, &env.db.app_url).unwrap();
    // Wait (real time) until the helper committed step `one` and is inside step `two`.
    let mut inside = false;
    for _ in 0..1_200 {
        if effects(&env, "one").await.0 == 1 && effects(&env, "two").await.0 == 1 {
            inside = true;
            break;
        }
        assert!(
            child.try_wait().unwrap().is_none(),
            "the helper exited early"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(inside, "the helper never reached step two");
    let journal = env.store.load_journal_unfenced(&id).await.unwrap();
    assert_eq!(journal.len(), 1, "only step one is committed");
    assert_eq!(journal[0].state, EntryState::Completed);
    // kill -9 (std's Child::kill sends SIGKILL on Unix).
    child.kill().unwrap();
    let status = child.wait().unwrap();
    assert!(!status.success());
    let r = env.run(id).await;
    assert_eq!(
        (r.status, r.lease_worker_id),
        (RunStatus::Running, Some(WorkerId(HELPER_WORKER.to_owned())))
    );
    // The dead worker's lease expires by the database clock; a second worker reclaims and completes the run.
    env.advance(LEASE_MS + 1).await;
    let second = worker(env.dyn_store(), env.app.clone(), None, "crash-survivor");
    let pass = second.run_once().await.unwrap();
    assert_eq!(pass.claimed, 1);
    let r = env.run(id).await;
    assert_eq!(r.status, RunStatus::Completed);
    assert_eq!(r.output, Some(json!(["one", "two", "three"])));
    assert_eq!((r.claim_count, r.reclaim_count), (2, 1));
    // Committed step `one` was not re-run; the interrupted step `two` ran again in this process.
    assert_eq!(effects(&env, "one").await, (1, 1));
    assert_eq!(effects(&env, "two").await, (2, 2));
    assert_eq!(effects(&env, "three").await, (1, 1));
    env.teardown().await;
}
