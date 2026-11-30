//! `PgEnv`: a migrated test database with the fake clock of spec 01 §13.2, the generic grant rule of spec 13
//! §4.3 applied for `daromadar_app`, and a `PgJournal` whose pool connects as that role with `search_path = ''`
//! (as in production, spec 13 §4.2), so every unqualified name in the adapter's SQL would fail.

use std::sync::Arc;

use serde_json::{Value, json};
use sqlx::postgres::PgPoolOptions;
use sqlx::{Executor, PgPool};
use zaamin_core::testkit::SeqIdGen;
use zaamin_core::{
    ClaimedRun, EnqueueOutcome, EnqueueRequest, EntryKind, EntryState, JournalStore, LeaseToken,
    NewEntry, RunId, RunRecord, RunStatus, WorkerId, WorkflowKey, canon,
};
use zaamin_pg::PgJournal;

use crate::support::{Service, TestDb, service_url};

/// Start of the fake clock: the contract's start (2026-01-01T00:00:00Z, minute-aligned for the cron tests).
pub const START_MS: i64 = zaamin_core::testkit::CONTRACT_START_MS;
/// Lease length used by the tests.
pub const LEASE_MS: u64 = 30_000;

/// Spec 13 §4.3's generic engine rule for schema `zaamin` (a test constant copied from spec 13).
pub const GRANT_RULE: [&str; 4] = [
    "GRANT USAGE ON SCHEMA zaamin TO daromadar_app",
    "GRANT SELECT, INSERT, UPDATE, DELETE ON ALL TABLES IN SCHEMA zaamin TO daromadar_app",
    "GRANT USAGE, SELECT ON ALL SEQUENCES IN SCHEMA zaamin TO daromadar_app",
    "REVOKE INSERT, UPDATE, DELETE ON zaamin._migrations FROM daromadar_app",
];

/// Replaces `zaamin.now_ms()` with a function reading `zaamin_test.fake_clock`.
const FAKE_CLOCK: [&str; 5] = [
    "CREATE SCHEMA zaamin_test",
    "CREATE TABLE zaamin_test.fake_clock (ms BIGINT NOT NULL)",
    "CREATE OR REPLACE FUNCTION zaamin.now_ms() RETURNS BIGINT LANGUAGE sql VOLATILE \
     AS $$ SELECT ms FROM zaamin_test.fake_clock $$",
    "GRANT USAGE ON SCHEMA zaamin_test TO daromadar_app",
    "GRANT SELECT ON zaamin_test.fake_clock TO daromadar_app",
];

/// The workflow the tests run.
pub fn wf() -> WorkflowKey {
    WorkflowKey::new("it.w", 1).expect("key")
}

/// The keys the tests' workers register.
pub fn registered() -> Vec<WorkflowKey> {
    vec![wf()]
}

/// Worker `n`.
pub fn worker(n: u32) -> WorkerId {
    WorkerId(format!("it-worker-{n}"))
}

/// A plain enqueue request of [`wf`].
pub fn req(input: Value) -> EnqueueRequest {
    EnqueueRequest {
        workflow: wf(),
        input,
        run_id: None,
        idempotency_key: None,
        priority: 0,
        not_before_ms: None,
        labels: json!({}),
        parent: None,
        schedule: None,
    }
}

/// A journal entry.
pub fn entry(seq: u32, kind: EntryKind, name: &str, input: &Value, state: EntryState) -> NewEntry {
    NewEntry {
        seq,
        kind,
        name: name.to_owned(),
        input_hash: canon::digest(kind.as_str(), name, input),
        state,
        output: None,
        attempt: 0,
    }
}

/// A local `now` entry.
pub fn local(seq: u32, v: i64) -> NewEntry {
    NewEntry {
        output: Some(json!(v)),
        ..entry(seq, EntryKind::Now, "", &Value::Null, EntryState::Completed)
    }
}

/// A `step` entry.
pub fn step(seq: u32, name: &str, state: EntryState, output: Option<Value>) -> NewEntry {
    NewEntry {
        output,
        ..entry(seq, EntryKind::Step, name, &json!({"step": name}), state)
    }
}

/// A `step_amo` entry.
pub fn amo(seq: u32, name: &str, state: EntryState, output: Option<Value>) -> NewEntry {
    NewEntry {
        output,
        ..entry(seq, EntryKind::StepAmo, name, &json!({"amo": name}), state)
    }
}

/// A promise entry of `kind`.
pub fn promise(seq: u32, kind: EntryKind, name: &str) -> NewEntry {
    let state = if kind == EntryKind::PromiseAwait {
        EntryState::Waiting
    } else {
        EntryState::Completed
    };
    entry(seq, kind, name, &Value::Null, state)
}

/// A timer entry.
pub fn timer(seq: u32, name: &str) -> NewEntry {
    entry(
        seq,
        EntryKind::Timer,
        name,
        &Value::Null,
        EntryState::Waiting,
    )
}

/// A `lock_acquire` entry.
pub fn acquire(seq: u32, key: &str) -> NewEntry {
    entry(
        seq,
        EntryKind::LockAcquire,
        key,
        &json!(key),
        EntryState::Waiting,
    )
}

/// A `lock_release` entry.
pub fn release(seq: u32, key: &str) -> NewEntry {
    entry(
        seq,
        EntryKind::LockRelease,
        key,
        &json!(key),
        EntryState::Completed,
    )
}

/// One test database with its pools and store.
pub struct PgEnv {
    /// The database.
    pub db: TestDb,
    /// Owner connection (fake clock, DDL checks).
    pub owner: PgPool,
    /// App-role pool used by the store.
    pub app: PgPool,
    /// The store under test.
    pub store: Arc<PgJournal>,
}

impl std::fmt::Debug for PgEnv {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PgEnv").field("db", &self.db.name).finish()
    }
}

/// An app-role pool with `search_path = ''`.
pub async fn app_pool(url: &str, max: u32) -> PgPool {
    PgPoolOptions::new()
        .max_connections(max)
        .after_connect(|conn, _| {
            Box::pin(async move {
                conn.execute("SET search_path TO ''").await?;
                Ok(())
            })
        })
        .connect(url)
        .await
        .expect("app connect")
}

/// Applies the generic grant rule as the owner.
pub async fn apply_grants(owner: &PgPool) {
    for stmt in GRANT_RULE {
        owner.execute(stmt).await.expect("grant rule");
    }
}

impl PgEnv {
    /// A fresh environment, or `None` (after the SKIP line) when PostgreSQL is not configured.
    pub async fn new() -> Option<PgEnv> {
        let url = service_url(crate::support::ENGINE, Service::Pg)?;
        let db = TestDb::create(&url).await;
        let owner = PgPool::connect(&db.url).await.expect("owner connect");
        for stmt in FAKE_CLOCK {
            owner.execute(stmt).await.expect("fake clock");
        }
        sqlx::query("INSERT INTO zaamin_test.fake_clock VALUES ($1)")
            .bind(START_MS)
            .execute(&owner)
            .await
            .expect("clock row");
        apply_grants(&owner).await;
        let app = app_pool(&db.app_url, 16).await;
        let store = Arc::new(PgJournal::new(app.clone(), Arc::new(SeqIdGen::new())));
        Some(PgEnv {
            db,
            owner,
            app,
            store,
        })
    }

    /// The store as a trait object.
    pub fn dyn_store(&self) -> Arc<dyn JournalStore> {
        self.store.clone()
    }

    /// The fake clock.
    pub async fn now(&self) -> i64 {
        sqlx::query_scalar("SELECT ms FROM zaamin_test.fake_clock")
            .fetch_one(&self.owner)
            .await
            .expect("clock")
    }

    /// Moves the fake clock forward.
    pub async fn advance(&self, ms: u64) {
        sqlx::query("UPDATE zaamin_test.fake_clock SET ms = ms + $1")
            .bind(i64::try_from(ms).expect("ms"))
            .execute(&self.owner)
            .await
            .expect("advance");
    }

    /// Closes the pools and drops the database.
    pub async fn teardown(self) {
        self.app.close().await;
        self.owner.close().await;
        self.db.teardown().await;
    }

    /// Enqueues `input` and returns the id.
    pub async fn start(&self, input: Value) -> RunId {
        match self.store.enqueue(req(input)).await.expect("enqueue") {
            EnqueueOutcome::Created(id) => id,
            other => panic!("expected Created, got {other:?}"),
        }
    }

    /// Claims exactly `id` with worker `w` (it must be the only due run).
    pub async fn claim(&self, id: RunId, w: u32) -> ClaimedRun {
        let mut c = self
            .store
            .claim(&worker(w), &registered(), 10, LEASE_MS)
            .await
            .expect("claim");
        assert_eq!(c.len(), 1, "expected one claimable run");
        let c = c.remove(0);
        assert_eq!(c.lease.run_id, id);
        c
    }

    /// Enqueues and claims a run: `(id, lease)`.
    pub async fn running(&self, input: Value) -> (RunId, LeaseToken) {
        let id = self.start(input).await;
        let c = self.claim(id, 1).await;
        (id, c.lease)
    }

    /// The run row.
    pub async fn run(&self, id: RunId) -> RunRecord {
        self.store
            .get_run(&id)
            .await
            .expect("get")
            .expect("run row")
    }

    /// The run's status.
    pub async fn status(&self, id: RunId) -> RunStatus {
        self.run(id).await.status
    }

    /// Expires `id`'s lease and reclaims it with worker `w`.
    pub async fn reclaim(&self, id: RunId, w: u32) -> LeaseToken {
        self.advance(LEASE_MS + 1).await;
        self.claim(id, w).await.lease
    }
}
