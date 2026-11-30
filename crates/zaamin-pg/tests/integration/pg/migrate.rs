//! Migration runner against a real server (spec 01 §Tests "Migrations").

use sqlx::{Executor, PgPool};
use zaamin_pg::{
    EXPECTED_VERSION, MIGRATIONS, MigrateError, Migration, check_schema, migrate, migrate_with,
};

use super::env::{app_pool, apply_grants};
use crate::support::{Service, TestDb, service_url};

/// Spec 10 §5's outer orchestration lock (ASCII "daromadr").
const MIGRATE_LOCK_KEY: i64 = 0x6461_726f_6d61_6472;

const EXTRA: Migration = Migration {
    version: 2,
    name: "extra",
    sql: "CREATE TABLE zaamin.extra (id INTEGER)",
};

async fn fresh() -> Option<(TestDb, PgPool)> {
    let url = service_url(crate::support::ENGINE, Service::Pg)?;
    let db = TestDb::create_empty(&url).await;
    let owner = PgPool::connect(&db.url).await.expect("owner");
    Some((db, owner))
}

async fn table_exists(owner: &PgPool, name: &str) -> bool {
    sqlx::query_scalar("SELECT to_regclass($1) IS NOT NULL")
        .bind(name)
        .fetch_one(owner)
        .await
        .expect("regclass")
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn fresh_database_then_idempotent_and_check_schema() {
    let Some((db, owner)) = fresh().await else {
        return;
    };
    let app = app_pool(&db.app_url, 2).await;
    assert_eq!(check_schema(&app).await.unwrap().db_version, 0);
    let r = migrate(&owner).await.unwrap();
    assert_eq!((r.applied, r.already), (vec![1], vec![]));
    let r = migrate(&owner).await.unwrap();
    assert_eq!((r.applied, r.already), (vec![], vec![1]));
    apply_grants(&owner).await;
    let s = check_schema(&app).await.unwrap();
    assert_eq!(
        (s.db_version, s.expected),
        (EXPECTED_VERSION, EXPECTED_VERSION)
    );
    let rows: Vec<(i32, String, Vec<u8>)> =
        sqlx::query_as("SELECT version, name, checksum FROM zaamin._migrations")
            .fetch_all(&owner)
            .await
            .unwrap();
    assert_eq!(
        rows,
        vec![(1, "init".to_owned(), MIGRATIONS[0].checksum().to_vec())]
    );
    app.close().await;
    owner.close().await;
    db.teardown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn refusals_apply_nothing() {
    let Some((db, owner)) = fresh().await else {
        return;
    };
    // Gap: only version 2 recorded.
    migrate_with(&owner, &[]).await.unwrap();
    sqlx::query("INSERT INTO zaamin._migrations VALUES (2, 'extra', $1, 0)")
        .bind(EXTRA.checksum().to_vec())
        .execute(&owner)
        .await
        .unwrap();
    assert_eq!(
        migrate_with(&owner, &[MIGRATIONS[0], EXTRA]).await,
        Err(MigrateError::Gap { missing: 1 })
    );
    assert!(!table_exists(&owner, "zaamin.runs").await);
    owner
        .execute("DELETE FROM zaamin._migrations")
        .await
        .unwrap();
    // A newer binary applied version 2: this binary refuses.
    let r = migrate_with(&owner, &[MIGRATIONS[0], EXTRA]).await.unwrap();
    assert_eq!(r.applied, vec![1, 2]);
    assert_eq!(
        migrate(&owner).await,
        Err(MigrateError::DatabaseAhead { db: 2, binary: 1 })
    );
    // An edited file: checksum mismatch.
    owner
        .execute("DELETE FROM zaamin._migrations WHERE version = 2")
        .await
        .unwrap();
    owner
        .execute("UPDATE zaamin._migrations SET checksum = '\\x00'::bytea WHERE version = 1")
        .await
        .unwrap();
    assert_eq!(
        migrate(&owner).await,
        Err(MigrateError::ChecksumMismatch { version: 1 })
    );
    // A failing file rolls back and reports its SQLSTATE; earlier files stay.
    owner
        .execute("DELETE FROM zaamin._migrations")
        .await
        .unwrap();
    owner.execute("DROP TABLE zaamin.extra").await.unwrap();
    let bad = Migration {
        version: 2,
        name: "bad",
        sql: "CREATE TABLE zaamin.ok_part (id INTEGER); SELECT * FROM zaamin.missing_table",
    };
    sqlx::query("INSERT INTO zaamin._migrations VALUES (1, 'init', $1, 0)")
        .bind(MIGRATIONS[0].checksum().to_vec())
        .execute(&owner)
        .await
        .unwrap();
    assert_eq!(
        migrate_with(&owner, &[MIGRATIONS[0], bad]).await,
        Err(MigrateError::Sql {
            version: 2,
            sqlstate: "42P01".into()
        })
    );
    assert!(!table_exists(&owner, "zaamin.ok_part").await);
    // The advisory lock was released on every path: a new pass can take it immediately.
    assert_eq!(migrate(&owner).await.unwrap().already, vec![1]);
    owner.close().await;
    db.teardown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn concurrent_and_nested_in_outer_lock() {
    let Some((db, owner)) = fresh().await else {
        return;
    };
    // Another session holds spec 10's outer key: the per-schema key differs, so migrate completes.
    let mut outer = owner.acquire().await.unwrap();
    sqlx::query("SELECT pg_advisory_lock($1)")
        .bind(MIGRATE_LOCK_KEY)
        .execute(&mut *outer)
        .await
        .unwrap();
    let (a, b) = tokio::join!(migrate(&owner), migrate(&owner));
    let (a, b) = (a.unwrap(), b.unwrap());
    let mut applied = [a.applied, b.applied];
    applied.sort();
    assert_eq!(applied, [vec![], vec![1]], "the two passes serialize");
    sqlx::query("SELECT pg_advisory_unlock($1)")
        .bind(MIGRATE_LOCK_KEY)
        .execute(&mut *outer)
        .await
        .unwrap();
    drop(outer);
    owner.close().await;
    db.teardown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn unreachable_server_is_unavailable() {
    let Some(_) = service_url(crate::support::ENGINE, Service::Pg) else {
        return;
    };
    let pool = sqlx::postgres::PgPoolOptions::new()
        .acquire_timeout(std::time::Duration::from_millis(300))
        .connect_lazy("postgres://nobody@127.0.0.1:1/none")
        .unwrap();
    assert_eq!(migrate(&pool).await, Err(MigrateError::Unavailable));
    assert!(check_schema(&pool).await.is_err());
}

/// Sessions of `db` that wait for a lock.
async fn lock_waiters(observer: &PgPool) -> i64 {
    sqlx::query_scalar(
        "SELECT count(DISTINCT l.pid) FROM pg_locks l JOIN pg_stat_activity a ON a.pid = l.pid \
         WHERE NOT l.granted AND a.datname = current_database()",
    )
    .fetch_one(observer)
    .await
    .expect("pg_locks")
}

/// A migration pass dropped while it holds the per-schema lock (codex M1 review Part 1 #12): its session must not
/// go back into the owner pool still holding the lock, so another session gets the lock afterwards.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn aborted_migration_releases_its_lock() {
    let Some((db, owner)) = fresh().await else {
        return;
    };
    migrate(&owner).await.unwrap();
    let observer = PgPool::connect(&db.url).await.expect("observer");
    // Another session blocks the pass inside the lock: it locks the bookkeeping table the pass reads.
    let mut blocker = observer.begin().await.unwrap();
    blocker
        .execute("LOCK TABLE zaamin._migrations IN ACCESS EXCLUSIVE MODE")
        .await
        .unwrap();
    let before = lock_waiters(&observer).await;
    let pass = tokio::spawn({
        let owner = owner.clone();
        async move { migrate(&owner).await }
    });
    let mut queued = false;
    for _ in 0..3_000 {
        if lock_waiters(&observer).await > before {
            queued = true;
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    assert!(queued, "the pass never queued on the table lock");
    pass.abort();
    assert!(pass.await.unwrap_err().is_cancelled());
    blocker.commit().await.unwrap();
    // A session outside the owner pool takes the migration lock (real time, at most 30 s).
    let mut got = false;
    for _ in 0..300 {
        let ok: bool = sqlx::query_scalar(
            "SELECT pg_try_advisory_lock(hashtextextended('zaamin._migrations', 0))",
        )
        .fetch_one(&observer)
        .await
        .unwrap();
        if ok {
            got = true;
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    assert!(got, "the dropped pass left the migration lock held");
    observer.close().await;
    // The owner pool can run a pass again.
    let r = tokio::time::timeout(std::time::Duration::from_secs(30), migrate(&owner))
        .await
        .expect("migrate after the abort does not hang")
        .unwrap();
    assert_eq!(r.already, vec![1]);
    owner.close().await;
    db.teardown().await;
}
