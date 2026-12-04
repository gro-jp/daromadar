//! The grant pass (spec 13 §3.4 step 6, §4.3) and the harness rule that the app role runs no DDL (spec 11 §5.4).

use daromadar_store_pg::{
    MigrateError, PgPool, apply_engine_grants, apply_grants, check_schema, migrate,
};

use crate::support::{APP_ROLE, SCHEMA, TestDb, exec, sqlstate};

/// A stand-in for an engine schema as its migrator leaves it: its own `_migrations`, a table with an identity
/// column and a sequence, and no privileges for the app role (engine migrations grant nothing, spec 00 §11.5).
const ENGINE_LIKE: [&str; 4] = [
    "CREATE SCHEMA zaamin",
    "CREATE TABLE zaamin._migrations (version integer PRIMARY KEY, checksum bytea NOT NULL)",
    "CREATE TABLE zaamin.runs (id bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY, note text)",
    "CREATE SEQUENCE zaamin.lock_waiter_order",
];

async fn denied(app: &PgPool, stmt: &str) {
    let e = exec(app, stmt).await.expect_err(stmt);
    assert_eq!(sqlstate(&e).as_deref(), Some("42501"), "{stmt}: {e}");
}

async fn allowed(app: &PgPool, stmt: &str) {
    exec(app, stmt)
        .await
        .unwrap_or_else(|e| panic!("{stmt}: {e}"));
}

async fn table_privilege(app: &PgPool, table: &str, privilege: &str) -> bool {
    sqlx::query_scalar("SELECT has_table_privilege(current_user, $1, $2)")
        .bind(table)
        .bind(privilege)
        .fetch_one(app)
        .await
        .expect("has_table_privilege")
}

async fn column_privilege(app: &PgPool, table: &str, column: &str, privilege: &str) -> bool {
    sqlx::query_scalar("SELECT has_column_privilege(current_user, $1, $2, $3)")
        .bind(table)
        .bind(column)
        .bind(privilege)
        .fetch_one(app)
        .await
        .expect("has_column_privilege")
}

/// Spec 13 §3.4 steps 5 and 6 in their order: this crate's migrations, the generic rule for each migrated engine
/// schema, then `grants.sql`; the app role then has exactly what §4.3 lists in both kinds of schema.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn orchestrator_applies_engine_grants_then_grants_sql() {
    let admin = crate::it_require_pg!();
    let db = TestDb::create_empty(&admin).await;
    let owner = db.owner().await;
    for stmt in ENGINE_LIKE {
        exec(&owner, stmt).await.unwrap();
    }
    migrate(&owner).await.unwrap();
    let app = db.app().await;
    denied(&app, "SELECT * FROM zaamin.runs").await;
    denied(&app, "SELECT * FROM daromadar._migrations").await;

    apply_engine_grants(&owner, "zaamin", APP_ROLE)
        .await
        .unwrap();
    apply_grants(&owner, APP_ROLE).await.unwrap();
    // Both are idempotent and run on every pass.
    apply_engine_grants(&owner, "zaamin", APP_ROLE)
        .await
        .unwrap();
    apply_grants(&owner, APP_ROLE).await.unwrap();

    // Engine schema: DML on its tables and sequences, read-only `_migrations`.
    allowed(&app, "INSERT INTO zaamin.runs (note) VALUES ('a')").await;
    allowed(&app, "UPDATE zaamin.runs SET note = 'b'").await;
    allowed(&app, "DELETE FROM zaamin.runs").await;
    allowed(&app, "SELECT nextval('zaamin.lock_waiter_order')").await;
    allowed(&app, "SELECT * FROM zaamin._migrations").await;
    denied(&app, "INSERT INTO zaamin._migrations VALUES (1, '\\x00')").await;
    denied(&app, "UPDATE zaamin._migrations SET version = 2").await;
    denied(&app, "DELETE FROM zaamin._migrations").await;

    // Schema daromadar, spot checks of §4.3 (the full matrix is spec 13's `privilege_matrix`).
    assert_eq!(check_schema(&app).await.unwrap().require_current(), Ok(()));
    denied(
        &app,
        "INSERT INTO daromadar._migrations VALUES (99, 'x', '\\x00', 0, 0, 'x')",
    )
    .await;
    allowed(&app, "SELECT daromadar.db_now_ms()").await;
    for (table, privilege, want) in [
        ("daromadar.runs", "DELETE", true),
        ("daromadar.tool_calls", "UPDATE", true),
        ("daromadar.api_tokens", "UPDATE", true),
        ("daromadar.api_tokens", "DELETE", false),
        ("daromadar.grants", "INSERT", true),
        ("daromadar.grants", "DELETE", false),
        ("daromadar.audit_events", "INSERT", true),
        ("daromadar.audit_events", "UPDATE", false),
        ("daromadar.audit_events", "DELETE", false),
        ("daromadar.audit_events", "TRUNCATE", false),
        ("daromadar.audit_payloads", "DELETE", false),
        ("daromadar.memory_notes", "DELETE", false),
        ("daromadar.schedule_ticks", "DELETE", true),
        ("daromadar._migrations", "SELECT", true),
        ("daromadar._migrations", "INSERT", false),
    ] {
        assert_eq!(
            table_privilege(&app, table, privilege).await,
            want,
            "{table} {privilege}"
        );
    }
    for (table, column, want) in [
        ("daromadar.actors", "display_name", true),
        ("daromadar.actors", "role", false),
        ("daromadar.audit_payloads", "payload", true),
        ("daromadar.audit_payloads", "payload_hash", false),
        ("daromadar.audit_checkpoints", "signature", true),
        ("daromadar.audit_checkpoints", "digest", false),
        ("daromadar.grants", "revoked_at_ms", true),
        ("daromadar.grants", "grant_digest", false),
    ] {
        assert_eq!(
            column_privilege(&app, table, column, "UPDATE").await,
            want,
            "{table}.{column}"
        );
    }

    // No default privileges: a table the owner creates after the pass is closed to the app role until the next pass.
    exec(&owner, "CREATE TABLE daromadar.after_the_pass (id integer)")
        .await
        .unwrap();
    denied(&app, "SELECT * FROM daromadar.after_the_pass").await;
    exec(&owner, "CREATE TABLE zaamin.after_the_pass (id integer)")
        .await
        .unwrap();
    denied(&app, "SELECT * FROM zaamin.after_the_pass").await;
    apply_engine_grants(&owner, "zaamin", APP_ROLE)
        .await
        .unwrap();
    allowed(&app, "SELECT * FROM zaamin.after_the_pass").await;

    app.close().await;
    owner.close().await;
    db.teardown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn grant_passes_check_names_and_fail_atomically() {
    let admin = crate::it_require_pg!();
    let db = TestDb::create_empty(&admin).await;
    let owner = db.owner().await;
    let invalid = |sqlstate: &str| {
        Err(MigrateError::Sql {
            version: 0,
            sqlstate: sqlstate.to_owned(),
        })
    };
    assert_eq!(
        apply_engine_grants(&owner, "public", APP_ROLE).await,
        invalid("3F000")
    );
    assert_eq!(
        apply_grants(&owner, "daromadar app").await,
        invalid("42602")
    );
    // An engine schema that was not migrated: the server refuses (3F000) and nothing is granted.
    assert_eq!(
        apply_engine_grants(&owner, "nuqta", APP_ROLE).await,
        invalid("3F000")
    );
    // grants.sql on a schema without the nine migrations fails as a whole (here at `db_now_ms()`, 42883): the schema
    // grant before the failing statement is rolled back too.
    exec(&owner, "CREATE SCHEMA daromadar").await.unwrap();
    assert_eq!(apply_grants(&owner, APP_ROLE).await, invalid("42883"));
    let app = db.app().await;
    let usage: bool =
        sqlx::query_scalar("SELECT has_schema_privilege(current_user, 'daromadar', 'USAGE')")
            .fetch_one(&app)
            .await
            .unwrap();
    assert!(!usage);
    app.close().await;
    owner.close().await;
    db.teardown().await;
}

/// Spec 11 §5.4: each harness checks that the app role cannot run DDL in the crate's schema, with the DML
/// privileges it has in production.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn app_role_cannot_run_ddl_in_the_schema() {
    let admin = crate::it_require_pg!();
    let db = TestDb::create(&admin).await;
    let owner = db.owner().await;
    apply_grants(&owner, APP_ROLE).await.unwrap();
    let app = db.app().await;
    let (role, tables): (String, i64) = sqlx::query_as(
        "SELECT current_user::text, (SELECT count(*) FROM pg_catalog.pg_tables WHERE schemaname = $1)",
    )
    .bind(SCHEMA)
    .fetch_one(&app)
    .await
    .unwrap();
    assert_eq!(role, APP_ROLE);
    assert!(tables > 0, "the template was migrated");
    for stmt in [
        format!("CREATE TABLE {SCHEMA}.harness_ddl (id integer)"),
        format!("ALTER TABLE {SCHEMA}.runs ADD COLUMN harness_ddl integer"),
        format!("CREATE INDEX harness_ddl ON {SCHEMA}.runs ((1))"),
        format!("TRUNCATE {SCHEMA}.runs"),
        format!("DROP TABLE {SCHEMA}.runs"),
        format!(
            "CREATE FUNCTION {SCHEMA}.harness_ddl() RETURNS integer LANGUAGE sql AS 'SELECT 1'"
        ),
        format!(
            "CREATE OR REPLACE FUNCTION {SCHEMA}.db_now_ms() RETURNS bigint LANGUAGE sql AS 'SELECT 0::bigint'"
        ),
        format!("ALTER TABLE {SCHEMA}.runs DISABLE TRIGGER runs_guard"),
        format!("DROP SCHEMA {SCHEMA} CASCADE"),
    ] {
        denied(&app, &stmt).await;
    }
    app.close().await;
    owner.close().await;
    db.teardown().await;
}
