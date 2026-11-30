//! The production `Worker::run` loop over `PgJournal` (spec 01 §Tests "LISTEN/NOTIFY", spec 11 §3.3): a dropped
//! LISTEN connection is reconnected, reported as a gap and followed by a rescan, so a wake whose NOTIFY was lost
//! still runs; and with no notifications at all the poll interval alone keeps runs moving.

use std::sync::Arc;
use std::time::Duration;

use serde_json::{Value, json};
use zaamin_core::system::{OsEntropy, SystemClock, TokioSleeper, UuidV7Gen};
use zaamin_core::{
    CancelSignal, Deadline, EnqueueRequest, JournalStore, MemWake, Registry, ResolveOutcome, RunId,
    RunStatus, Settlement, WaitKind, WakeSignal, Worker, WorkerConfig, WorkerId, Workflow,
    WorkflowContext, WorkflowError, WorkflowKey,
};
use zaamin_pg::{LISTENER_APPLICATION_NAME, PgWakeSignal};

use super::env::{LEASE_MS, PgEnv};
use super::store::pg_test;

/// `it.wake` v1: awaits promise `go` and returns its value.
struct AwaitGo;

#[async_trait::async_trait]
impl Workflow for AwaitGo {
    type Input = Value;
    type Output = Value;
    const NAME: &'static str = "it.wake";
    const VERSION: u32 = 1;

    async fn run(&self, ctx: &mut WorkflowContext, _input: Value) -> Result<Value, WorkflowError> {
        match ctx.await_promise::<Value>("go", Deadline::None).await? {
            Settlement::Resolved(v) => Ok(v),
            other => Ok(json!(format!("{other:?}"))),
        }
    }
}

fn worker(env: &PgEnv, wake: Arc<dyn WakeSignal>, poll_interval_ms: u64) -> Arc<Worker> {
    let mut registry = Registry::new();
    registry.register(AwaitGo).unwrap();
    Arc::new(
        Worker::new(
            env.dyn_store(),
            wake,
            Arc::new(registry),
            Arc::new(SystemClock),
            Arc::new(UuidV7Gen),
            Arc::new(OsEntropy),
            Arc::new(TokioSleeper),
            WorkerConfig {
                lease_ms: LEASE_MS,
                renew_every_ms: 10_000,
                poll_interval_ms,
                ..WorkerConfig::new(WorkerId("it-loop".into()), "it-host", 1)
            },
        )
        .unwrap(),
    )
}

async fn start(env: &PgEnv) -> RunId {
    env.store
        .enqueue(EnqueueRequest {
            workflow: WorkflowKey::new(AwaitGo::NAME, AwaitGo::VERSION).unwrap(),
            ..super::env::req(json!(null))
        })
        .await
        .unwrap()
        .run_id()
}

/// Waits (real time, at most `secs`) until the run satisfies `want`.
async fn until(
    env: &PgEnv,
    id: RunId,
    secs: u64,
    what: &str,
    want: impl Fn(&zaamin_core::RunRecord) -> bool,
) {
    for _ in 0..secs * 20 {
        if want(&env.run(id).await) {
            return;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("{what}: run {id} stayed {:?}", env.run(id).await.status);
}

async fn listener_pids(env: &PgEnv) -> Vec<i32> {
    sqlx::query_scalar(
        "SELECT pid FROM pg_stat_activity WHERE datname = current_database() AND application_name = $1",
    )
    .bind(LISTENER_APPLICATION_NAME)
    .fetch_all(&env.owner)
    .await
    .unwrap()
}

async fn connection_limit(env: &PgEnv, limit: i32) {
    let sql = format!("ALTER DATABASE {} CONNECTION LIMIT {limit}", env.db.name);
    sqlx::raw_sql(sqlx::AssertSqlSafe(sql))
        .execute(&env.owner)
        .await
        .unwrap();
}

pg_test!(listen_drop_reconnects_rescans_and_loses_no_wake, |env| {
    // Polling is effectively off (one hour): only a hint or a gap's rescan can wake the parked run.
    let w = worker(&env, Arc::new(PgWakeSignal::from_pool(&env.app)), 3_600_000);
    let (src, shutdown) = CancelSignal::pair();
    let loop_task = {
        let w = Arc::clone(&w);
        tokio::spawn(async move { w.run(shutdown).await })
    };
    let id = start(&env).await;
    // The enqueue's NOTIFY wakes the loop: the run parks on its promise.
    until(&env, id, 30, "park", |r| {
        r.wait_kind == Some(WaitKind::Promise)
    })
    .await;
    // Keep idle connections in the store's pool, then refuse new connections to the database and kill the
    // listener: its reconnect attempts now fail.
    let mut warm = Vec::new();
    for _ in 0..4 {
        warm.push(env.app.acquire().await.unwrap());
    }
    drop(warm);
    connection_limit(&env, 0).await;
    let pids = listener_pids(&env).await;
    assert_eq!(pids.len(), 1, "one dedicated listener connection");
    // Same role as the listener (no pg_signal_backend needed).
    sqlx::query("SELECT pg_terminate_backend($1)")
        .bind(pids[0])
        .execute(&env.app)
        .await
        .unwrap();
    for _ in 0..200 {
        if listener_pids(&env).await.is_empty() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert!(listener_pids(&env).await.is_empty());
    // The resolve's NOTIFY reaches nobody: the wake is lost as a hint.
    assert_eq!(
        env.store
            .resolve_promise(&id, "go", json!("woken"), "it")
            .await
            .unwrap(),
        ResolveOutcome::Settled
    );
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert_eq!(
        env.status(id).await,
        RunStatus::Queued,
        "nothing claimed the run without a hint"
    );
    // Connections are allowed again: the listener reconnects, re-LISTENs, reports a gap, and the worker's rescan
    // claims the queued run.
    connection_limit(&env, -1).await;
    until(&env, id, 30, "complete after the gap", |r| {
        r.status == RunStatus::Completed
    })
    .await;
    assert_eq!(env.run(id).await.output, Some(json!("woken")));
    assert_eq!(listener_pids(&env).await.len(), 1, "listening again");
    src.fire();
    loop_task.await.unwrap().unwrap();
});

pg_test!(worker_liveness_with_notifications_disabled, |env| {
    // A wake signal that never delivers anything: the loop waits out its 100 ms poll interval every time.
    let silent = MemWake::new().with_sleeper(Arc::new(TokioSleeper));
    let w = worker(&env, Arc::new(silent), 100);
    let (src, shutdown) = CancelSignal::pair();
    let loop_task = {
        let w = Arc::clone(&w);
        tokio::spawn(async move { w.run(shutdown).await })
    };
    let id = start(&env).await;
    until(&env, id, 30, "park", |r| {
        r.wait_kind == Some(WaitKind::Promise)
    })
    .await;
    env.store
        .resolve_promise(&id, "go", json!("polled"), "it")
        .await
        .unwrap();
    until(&env, id, 30, "complete by polling", |r| {
        r.status == RunStatus::Completed
    })
    .await;
    assert_eq!(env.run(id).await.output, Some(json!("polled")));
    src.fire();
    loop_task.await.unwrap().unwrap();
});

pg_test!(unreadable_run_fails_and_its_sibling_progresses, |env| {
    let start = || {
        let mut r = super::env::req(json!(1));
        r.workflow = WorkflowKey::new("it.wake", 1).unwrap();
        env.store.enqueue(r)
    };
    let bad = start().await.unwrap().run_id();
    let healthy = start().await.unwrap().run_id();
    sqlx::query("UPDATE zaamin.runs SET input = (repeat('[', 130) || repeat(']', 130))::jsonb WHERE run_id = $1")
        .bind(bad.0)
        .execute(&env.owner)
        .await
        .unwrap();
    let w = worker(&env, Arc::new(MemWake::new()), 1_000);
    w.run_once().await.unwrap();
    assert_eq!(env.run(healthy).await.wait_kind, Some(WaitKind::Promise));
    let (status, code): (String, String) =
        sqlx::query_as("SELECT status, failure->>'code' FROM zaamin.runs WHERE run_id = $1")
            .bind(bad.0)
            .fetch_one(&env.owner)
            .await
            .unwrap();
    assert_eq!((status.as_str(), code.as_str()), ("failed", "input_decode"));
});
