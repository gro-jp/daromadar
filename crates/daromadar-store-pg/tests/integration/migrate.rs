//! The migrator against a real server (spec 13 §3.3, §3.4; spec 13 Tests "migrate_*" and the start-up cases).

use std::time::Duration;

use daromadar_store_pg::{
    EXPECTED_VERSION, MIGRATIONS, MigrateError, Migration, OuterMigrationLock, PgConfig, PgPool,
    apply_grants, check_schema, connect_pool, migrate, migrate_with,
};

use crate::support::{
    APP_ROLE, OWNER_ROLE, TestDb, exec, password_file, rewrite_url, url_without_password,
};

/// Spec 10 §5.2's outer orchestration lock (ASCII "daromadr").
const MIGRATE_LOCK_KEY: i64 = 0x6461_726f_6d61_6472;

/// A migration after the embedded ones (a newer binary).
const EXTRA: Migration = Migration::embedded(
    EXPECTED_VERSION + 1,
    "extra",
    "CREATE TABLE daromadar.extra (id integer);\n",
);

fn all_versions() -> Vec<i32> {
    (1..=EXPECTED_VERSION).collect()
}

async fn table_exists(pool: &PgPool, name: &str) -> bool {
    sqlx::query_scalar("SELECT to_regclass($1) IS NOT NULL")
        .bind(name)
        .fetch_one(pool)
        .await
        .expect("regclass")
}

async fn applied(owner: &PgPool) -> Vec<i32> {
    sqlx::query_scalar("SELECT version FROM daromadar._migrations ORDER BY version")
        .fetch_all(owner)
        .await
        .expect("_migrations")
}

/// The owner's settings with the password in a file and none in the URL.
fn owner_config(db: &TestDb, admin: &str) -> PgConfig {
    PgConfig {
        url: url_without_password(admin, OWNER_ROLE, &db.name),
        password_file: Some(password_file("owner.pass", &format!("{OWNER_ROLE}\n"))),
        sslmode: "disable".to_owned(),
        pool_max: 2,
        pool_min: 0,
        connect_timeout_ms: 10_000,
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn migrate_is_idempotent() {
    let admin = crate::it_require_pg!();
    let db = TestDb::create_empty(&admin).await;
    let owner = db.owner().await;
    let app = db.app().await;
    assert_eq!(check_schema(&app).await.unwrap().db_version, 0);
    let r = migrate(&owner).await.unwrap();
    assert_eq!((r.applied, r.already), (all_versions(), vec![]));
    let r = migrate(&owner).await.unwrap();
    assert_eq!((r.applied, r.already), (vec![], all_versions()));
    let rows: Vec<(i32, String, Vec<u8>, i64, i64, String)> = sqlx::query_as(
        "SELECT version, name, checksum, applied_at_ms, execution_ms, binary_version \
         FROM daromadar._migrations ORDER BY version",
    )
    .fetch_all(&owner)
    .await
    .unwrap();
    assert_eq!(rows.len(), MIGRATIONS.len());
    for (row, m) in rows.iter().zip(MIGRATIONS) {
        assert_eq!((row.0, row.1.as_str()), (m.version, m.name));
        assert_eq!(row.2, m.checksum().to_vec());
        assert!(row.3 > 1_700_000_000_000, "applied_at_ms is epoch ms");
        assert!(row.4 >= 0);
        assert_eq!(row.5, env!("CARGO_PKG_VERSION"));
    }
    apply_grants(&owner, APP_ROLE).await.unwrap();
    let v = check_schema(&app).await.unwrap();
    assert_eq!(
        (v.db_version, v.expected),
        (EXPECTED_VERSION, EXPECTED_VERSION)
    );
    assert_eq!(v.require_current(), Ok(()));
    app.close().await;
    owner.close().await;
    db.teardown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn checksum_mismatch_refuses() {
    let admin = crate::it_require_pg!();
    let db = TestDb::create(&admin).await;
    let owner = db.owner().await;
    exec(&owner, "UPDATE daromadar._migrations SET checksum = '\\x00'::bytea || substring(checksum FROM 2) WHERE version = 3")
        .await
        .unwrap();
    assert_eq!(
        migrate(&owner).await,
        Err(MigrateError::ChecksumMismatch { version: 3 })
    );
    sqlx::query("UPDATE daromadar._migrations SET checksum = $1 WHERE version = 3")
        .bind(MIGRATIONS[2].checksum().to_vec())
        .execute(&owner)
        .await
        .unwrap();
    assert_eq!(migrate(&owner).await.unwrap().applied, Vec::<i32>::new());
    // An edited embedded file is the same case seen from the binary.
    let mut edited = MIGRATIONS.to_vec();
    edited[0] = Migration::embedded(1, "tenancy", "SELECT 1;\n");
    assert_eq!(
        migrate_with(&owner, &edited).await,
        Err(MigrateError::ChecksumMismatch { version: 1 })
    );
    assert_eq!(applied(&owner).await, all_versions());
    owner.close().await;
    db.teardown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn database_ahead_refuses() {
    let admin = crate::it_require_pg!();
    let db = TestDb::create(&admin).await;
    let owner = db.owner().await;
    let mut newer = MIGRATIONS.to_vec();
    newer.push(EXTRA);
    let r = migrate_with(&owner, &newer).await.unwrap();
    assert_eq!(r.applied, vec![EXPECTED_VERSION + 1]);
    assert_eq!(
        migrate(&owner).await,
        Err(MigrateError::DatabaseAhead {
            db: EXPECTED_VERSION + 1,
            binary: EXPECTED_VERSION
        })
    );
    apply_grants(&owner, APP_ROLE).await.unwrap();
    let app = db.app().await;
    let v = check_schema(&app).await.unwrap();
    assert_eq!(v.db_version, EXPECTED_VERSION + 1);
    assert_eq!(
        v.require_current(),
        Err(MigrateError::DatabaseAhead {
            db: EXPECTED_VERSION + 1,
            binary: EXPECTED_VERSION
        })
    );
    // A gap in the applied set is refused too, and nothing is applied.
    exec(
        &owner,
        "DELETE FROM daromadar._migrations WHERE version = 4",
    )
    .await
    .unwrap();
    assert_eq!(
        migrate_with(&owner, &newer).await,
        Err(MigrateError::Gap { missing: 4 })
    );
    app.close().await;
    owner.close().await;
    db.teardown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn concurrent_migrators_serialise() {
    let admin = crate::it_require_pg!();
    let db = TestDb::create_empty(&admin).await;
    let owner = db.owner().await;
    // Another session holds spec 10's outer key: the per-schema key differs, so both passes run and serialise on it.
    let mut outer = owner.acquire().await.unwrap();
    sqlx::query("SELECT pg_advisory_lock($1)")
        .bind(MIGRATE_LOCK_KEY)
        .execute(&mut *outer)
        .await
        .unwrap();
    let (a, b) = tokio::join!(migrate(&owner), migrate(&owner));
    let (a, b) = (a.unwrap(), b.unwrap());
    let mut passes = [a.applied, b.applied];
    passes.sort();
    assert_eq!(
        passes,
        [vec![], all_versions()],
        "one pass applies all, the other none"
    );
    drop(outer);
    assert_eq!(applied(&owner).await, all_versions());
    owner.close().await;
    db.teardown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn daromadar_migrates_without_engine_schemas() {
    let admin = crate::it_require_pg!();
    let db = TestDb::create_empty(&admin).await;
    let owner = db.owner().await;
    migrate(&owner).await.unwrap();
    let schemas: Vec<String> = sqlx::query_scalar(
        "SELECT nspname::text FROM pg_catalog.pg_namespace \
         WHERE nspname NOT LIKE 'pg\\_%' AND nspname NOT IN ('information_schema', 'public') ORDER BY 1",
    )
    .fetch_all(&owner)
    .await
    .unwrap();
    assert_eq!(schemas, vec!["daromadar".to_owned()]);
    let tables: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM pg_catalog.pg_tables WHERE schemaname = 'daromadar'",
    )
    .fetch_one(&owner)
    .await
    .unwrap();
    assert_eq!(tables, 31, "the 30 tables of spec 13 §5 plus _migrations");
    owner.close().await;
    db.teardown().await;
}

/// The database one migration behind, with the grants an older binary's pass would have left on `_migrations`.
async fn one_behind(db: &TestDb) -> PgPool {
    let owner = db.owner().await;
    let r = migrate_with(&owner, &MIGRATIONS[..MIGRATIONS.len() - 1])
        .await
        .unwrap();
    assert_eq!(r.applied.len(), MIGRATIONS.len() - 1);
    for stmt in [
        format!("GRANT USAGE ON SCHEMA daromadar TO {APP_ROLE}"),
        format!("GRANT SELECT ON daromadar._migrations TO {APP_ROLE}"),
    ] {
        exec(&owner, &stmt).await.unwrap();
    }
    owner
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn startup_check_mode_refuses_behind_schema() {
    let admin = crate::it_require_pg!();
    let db = TestDb::create_empty(&admin).await;
    let owner = one_behind(&db).await;
    let app = db.app().await;
    let v = check_schema(&app).await.unwrap();
    assert_eq!(
        v.require_current(),
        Err(MigrateError::DatabaseBehind {
            db: EXPECTED_VERSION - 1,
            binary: EXPECTED_VERSION
        })
    );
    assert!(
        v.require_current()
            .unwrap_err()
            .to_string()
            .ends_with("run `daromadar db migrate`")
    );
    // The check ran no DDL: the last migration's table is still missing, and the app role could not add it.
    assert!(!table_exists(&owner, "daromadar.sandbox_volumes").await);
    assert_eq!(applied(&owner).await.last(), Some(&(EXPECTED_VERSION - 1)));
    app.close().await;
    owner.close().await;
    db.teardown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn startup_auto_mode_migrates() {
    let admin = crate::it_require_pg!();
    let db = TestDb::create_empty(&admin).await;
    let owner = one_behind(&db).await;
    let app = db.app().await;
    assert!(matches!(
        check_schema(&app).await.unwrap().require_current(),
        Err(MigrateError::DatabaseBehind { .. })
    ));
    // Under "auto" the owner-role pass runs (this crate's part of it: migrate, then the grant pass).
    let r = migrate(&owner).await.unwrap();
    assert_eq!(r.applied, vec![EXPECTED_VERSION]);
    apply_grants(&owner, APP_ROLE).await.unwrap();
    assert_eq!(check_schema(&app).await.unwrap().require_current(), Ok(()));
    assert!(table_exists(&app, "daromadar.sandbox_volumes").await);
    app.close().await;
    owner.close().await;
    db.teardown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn no_transaction_migration_runs_outside_a_transaction() {
    let admin = crate::it_require_pg!();
    let db = TestDb::create(&admin).await;
    let owner = db.owner().await;
    // CREATE INDEX CONCURRENTLY fails inside a transaction block (25001), so applying it proves the path.
    let concurrent = Migration::embedded(
        EXPECTED_VERSION + 1,
        "concurrent_index",
        "-- daromadar:no-transaction\nCREATE INDEX CONCURRENTLY workspaces_created ON daromadar.workspaces (created_at_ms)\n",
    );
    assert!(concurrent.no_transaction);
    let mut list = MIGRATIONS.to_vec();
    list.push(concurrent);
    let r = migrate_with(&owner, &list).await.unwrap();
    assert_eq!(r.applied, vec![EXPECTED_VERSION + 1]);
    assert!(table_exists(&owner, "daromadar.workspaces_created").await);
    // The same statement as a normal migration is refused by the server and rolled back.
    let in_tx = Migration::embedded(
        EXPECTED_VERSION + 2,
        "concurrent_in_tx",
        "CREATE INDEX CONCURRENTLY workspaces_slug2 ON daromadar.workspaces (slug)\n",
    );
    list.push(in_tx);
    assert_eq!(
        migrate_with(&owner, &list).await,
        Err(MigrateError::Sql {
            version: EXPECTED_VERSION + 2,
            sqlstate: "25001".into()
        })
    );
    owner.close().await;
    db.teardown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn outer_migration_lock_waits_and_drop_releases() {
    let admin = crate::it_require_pg!();
    let db = TestDb::create(&admin).await;
    let cfg = owner_config(&db, &admin);
    let first = OuterMigrationLock::acquire(&cfg, MIGRATE_LOCK_KEY)
        .await
        .unwrap();
    let waiter = tokio::spawn({
        let cfg = cfg.clone();
        async move { OuterMigrationLock::acquire(&cfg, MIGRATE_LOCK_KEY).await }
    });
    tokio::time::sleep(Duration::from_millis(1_200)).await;
    assert!(!waiter.is_finished(), "the second pass waits for the lock");
    first.release().await.unwrap();
    let second = tokio::time::timeout(Duration::from_secs(5), waiter)
        .await
        .expect("acquired after the release")
        .unwrap()
        .unwrap();
    // Dropping the lock closes its connection, which releases it.
    drop(second);
    let third = tokio::time::timeout(
        Duration::from_secs(5),
        OuterMigrationLock::acquire(&cfg, MIGRATE_LOCK_KEY),
    )
    .await
    .expect("acquired after the drop")
    .unwrap();
    third.release().await.unwrap();
    db.teardown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn connect_pool_reads_the_password_file() {
    let admin = crate::it_require_pg!();
    let db = TestDb::create(&admin).await;
    let cfg = owner_config(&db, &admin);
    assert!(
        !cfg.url.contains(&format!("{OWNER_ROLE}:")),
        "no password in the URL"
    );
    let pool = connect_pool(&cfg).await.unwrap();
    let user: String = sqlx::query_scalar("SELECT current_user::text")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(user, OWNER_ROLE);
    pool.close().await;
    let missing = PgConfig {
        url: rewrite_url(&cfg.url, None, "it_daromadar_store_pg_no_such_database"),
        ..cfg.clone()
    };
    assert_eq!(
        connect_pool(&missing).await.err(),
        Some(MigrateError::Sql {
            version: 0,
            sqlstate: "3D000".into()
        })
    );
    let unreachable = PgConfig {
        url: "postgres://nobody@127.0.0.1:1/none".to_owned(),
        connect_timeout_ms: 500,
        password_file: None,
        ..cfg
    };
    assert_eq!(
        connect_pool(&unreachable).await.err(),
        Some(MigrateError::Unavailable)
    );
    db.teardown().await;
}
