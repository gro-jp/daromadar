//! Spec 13 §4.3's generic grant rule on schema `zaamin` (spec 01 §10.1 "Grants", §Tests "Grants").

use sqlx::Executor;

use super::env::{PgEnv, apply_grants};
use super::store::pg_test;

fn sqlstate(e: &sqlx::Error) -> Option<String> {
    e.as_database_error()
        .and_then(|d| d.code())
        .map(|c| c.into_owned())
}

pg_test!(grant_rule_is_sufficient_and_idempotent, |env| {
    // PgEnv applied the rule once already; a second pass changes nothing.
    apply_grants(&env.owner).await;
    let app = &env.app;
    let (now, hash, seq, inc): (i64, i64, i64, i64) = sqlx::query_as(
        "SELECT zaamin.now_ms(), zaamin.key_hash('k'), nextval('zaamin.lock_waiter_order'), \
         nextval('zaamin.run_incarnation')",
    )
    .fetch_one(app)
    .await
    .unwrap();
    assert_eq!(now, super::env::START_MS);
    assert_ne!(hash, 0);
    assert!(seq >= 1);
    assert!(inc >= 1);
    let _: Vec<(i32,)> = sqlx::query_as("SELECT version FROM zaamin._migrations")
        .fetch_all(app)
        .await
        .unwrap();
    let _: Vec<(uuid::Uuid,)> = sqlx::query_as("SELECT run_id FROM zaamin.timers")
        .fetch_all(app)
        .await
        .unwrap();
    for stmt in [
        "INSERT INTO zaamin._migrations VALUES (99, 'x', '\\x00'::bytea, 0)",
        "UPDATE zaamin._migrations SET name = 'y'",
        "DELETE FROM zaamin._migrations",
        // The app role runs no DDL in the schema (spec 11 §5.4 harness rule).
        "CREATE TABLE zaamin.not_allowed (id INTEGER)",
        "DROP TABLE zaamin.runs",
    ] {
        let e = app.execute(stmt).await.expect_err(stmt);
        assert_eq!(sqlstate(&e).as_deref(), Some("42501"), "{stmt}");
    }
});

#[test]
fn migrations_contain_no_privilege_statements() {
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("migrations");
    let mut n = 0;
    for f in std::fs::read_dir(dir).unwrap() {
        let text = std::fs::read_to_string(f.unwrap().path())
            .unwrap()
            .to_uppercase();
        for banned in ["GRANT", "REVOKE", "SECURITY DEFINER"] {
            assert!(!text.contains(banned), "{banned}");
        }
        n += 1;
    }
    assert_eq!(n, zaamin_pg::MIGRATIONS.len());
}
