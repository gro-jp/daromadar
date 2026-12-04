//! Spec 13's probes as tests (spec 13 Tests "Probes as tests"; probes PZ-13-1 to PZ-13-6, all settled, repeated
//! here on every server of the integration matrix, PostgreSQL 16 and 18).

use daromadar_store_pg::{
    EXPECTED_VERSION, MIGRATIONS, MigrateError, Migration, PgPool, apply_grants, migrate_with,
};

use crate::support::{APP_ROLE, TestDb, exec, sqlstate};

const WS: &str = "00000000-0000-7000-8000-000000000001";
const OWNER: &str = "00000000-0000-7000-8000-000000000002";
const RUN: &str = "00000000-0000-7000-8000-000000000004";

/// A workspace, its owner actor, a policy version and one queued run (owner role).
const SEED: [&str; 4] = [
    "INSERT INTO daromadar.workspaces (workspace_id, slug, display_name, time_zone, created_at_ms) \
     VALUES ('00000000-0000-7000-8000-000000000001', 'default', 'Default', 'UTC', 1)",
    "INSERT INTO daromadar.actors (actor_id, workspace_id, kind, role, handle, display_name, created_at_ms) \
     VALUES ('00000000-0000-7000-8000-000000000002', '00000000-0000-7000-8000-000000000001', 'human', 'owner', \
     'owner', 'Owner', 1)",
    "INSERT INTO daromadar.policy_versions (policy_version_id, version_no, policy_hash, source_toml, cedar_text, \
     loaded_by_actor_id, created_at_ms) VALUES ('00000000-0000-7000-8000-000000000003', 1, \
     decode(repeat('ab', 32), 'hex'), '', '', '00000000-0000-7000-8000-000000000002', 1)",
    "INSERT INTO daromadar.runs (run_id, workspace_id, actor_id, trigger_origin, title, routing_role, workflow_name, \
     workflow_version, policy_version_id, status, created_at_ms, updated_at_ms) VALUES \
     ('00000000-0000-7000-8000-000000000004', '00000000-0000-7000-8000-000000000001', \
     '00000000-0000-7000-8000-000000000002', 'interactive', 'probe', 'default', 'agent_run', 1, \
     '00000000-0000-7000-8000-000000000003', 'queued', 1, 1)",
];

async fn seeded(admin: &str) -> (TestDb, PgPool) {
    let db = TestDb::create(admin).await;
    let owner = db.owner().await;
    for stmt in SEED {
        exec(&owner, stmt)
            .await
            .unwrap_or_else(|e| panic!("{stmt}: {e}"));
    }
    (db, owner)
}

async fn scalar_bool(pool: &PgPool, sql: &str) -> bool {
    sqlx::query_scalar(sqlx::AssertSqlSafe(sql.to_owned()))
        .fetch_one(pool)
        .await
        .unwrap_or_else(|e| panic!("{sql}: {e}"))
}

/// PZ-13-4: `ON DELETE SET NULL (column)` on a composite foreign key clears only that column.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn set_null_column_list_on_composite_fk() {
    let admin = crate::it_require_pg!();
    let (db, owner) = seeded(&admin).await;
    for stmt in [
        "INSERT INTO daromadar.artifacts (artifact_id, workspace_id, run_id, sha256, size_bytes, mime, path, \
         sensitivity, created_at_ms) VALUES ('00000000-0000-7000-8000-000000000005', \
         '00000000-0000-7000-8000-000000000001', '00000000-0000-7000-8000-000000000004', \
         decode(repeat('cd', 32), 'hex'), 1, 'text/plain', 'cd/' || repeat('cd', 32), 'normal', 1)",
        "INSERT INTO daromadar.messages (workspace_id, run_id, seq, message_id, kind, role, trust, content, \
         content_digest, artifact_id, created_at_ms) VALUES ('00000000-0000-7000-8000-000000000001', \
         '00000000-0000-7000-8000-000000000004', 1, '00000000-0000-7000-8000-000000000006', 'notice', 'daemon', \
         'daemon', '{}', decode(repeat('ef', 32), 'hex'), '00000000-0000-7000-8000-000000000005', 1)",
        "DELETE FROM daromadar.artifacts WHERE artifact_id = '00000000-0000-7000-8000-000000000005'",
    ] {
        exec(&owner, stmt)
            .await
            .unwrap_or_else(|e| panic!("{stmt}: {e}"));
    }
    let (ws, artifact): (String, Option<String>) = sqlx::query_as(
        "SELECT workspace_id::text, artifact_id::text FROM daromadar.messages WHERE seq = 1",
    )
    .fetch_one(&owner)
    .await
    .unwrap();
    assert_eq!((ws.as_str(), artifact), (WS, None));
    assert!(
        scalar_bool(
            &owner,
            "SELECT EXISTS (SELECT 1 FROM pg_catalog.pg_constraint WHERE conrelid = 'daromadar.messages'::regclass \
             AND contype = 'f' AND pg_get_constraintdef(oid) LIKE '%ON DELETE SET NULL (artifact_id)')"
        )
        .await
    );
    owner.close().await;
    db.teardown().await;
}

/// PZ-13-6: the `STORED` generated `to_tsvector('simple'::regconfig, …)` column of `memory_lexical_docs`.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn generated_tsvector_column() {
    let admin = crate::it_require_pg!();
    let (db, owner) = seeded(&admin).await;
    assert!(
        scalar_bool(
            &owner,
            "SELECT attgenerated = 's' FROM pg_catalog.pg_attribute \
             WHERE attrelid = 'daromadar.memory_lexical_docs'::regclass AND attname = 'tsv'"
        )
        .await
    );
    for stmt in [
        "INSERT INTO daromadar.memory_index_generations (workspace_id, generation_no, model_id, dims, \
         lexical_analyzer_id, collection, collection_spec, collection_spec_sha256, backend_id, graph_store_id, state, \
         created_at_ms) VALUES ('00000000-0000-7000-8000-000000000001', 1, 'hash@1', 8, 'lexical:simple-v1', \
         'daromadar.mem.00000000-0000-7000-8000-000000000001.g1', '{}', decode(repeat('55', 32), 'hex'), 'hnsw+pg', \
         'pg', 'building', 1)",
        "INSERT INTO daromadar.memory_lexical_docs (workspace_id, generation_no, item_kind, item_id, revision, \
         chunk_no, ns, state, analyzed, updated_at_ms) VALUES ('00000000-0000-7000-8000-000000000001', 1, 'note', \
         '00000000-0000-7000-8000-000000000009', 0, 0, 'main', 'open', 'alpha beta', 1)",
    ] {
        exec(&owner, stmt)
            .await
            .unwrap_or_else(|e| panic!("{stmt}: {e}"));
    }
    let tsv: String = sqlx::query_scalar("SELECT tsv::text FROM daromadar.memory_lexical_docs")
        .fetch_one(&owner)
        .await
        .unwrap();
    assert_eq!(tsv, "'alpha':1 'beta':2");
    assert!(
        scalar_bool(
            &owner,
            "SELECT tsv @@ to_tsquery('simple', 'alpha') FROM daromadar.memory_lexical_docs"
        )
        .await
    );
    // An update recomputes it, and the session's text search configuration does not change it.
    let mut conn = owner.acquire().await.unwrap();
    for stmt in [
        "SET default_text_search_config = 'english'",
        "UPDATE daromadar.memory_lexical_docs SET analyzed = 'running dogs'",
    ] {
        sqlx::raw_sql(sqlx::AssertSqlSafe(stmt))
            .execute(&mut *conn)
            .await
            .unwrap();
    }
    let tsv: String = sqlx::query_scalar("SELECT tsv::text FROM daromadar.memory_lexical_docs")
        .fetch_one(&mut *conn)
        .await
        .unwrap();
    assert_eq!(tsv, "'dogs':2 'running':1", "simple: no stemming");
    drop(conn);
    owner.close().await;
    db.teardown().await;
}

/// PZ-13-2: referential actions run with the privileges of the referencing table's owner, so the app role's run
/// delete cascades into `grants` (no `DELETE` for it) and sets `memory_notes.run_id` to NULL (no `UPDATE` on it).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn fk_cascade_and_set_null_without_child_privileges() {
    let admin = crate::it_require_pg!();
    let (db, owner) = seeded(&admin).await;
    for stmt in [
        "INSERT INTO daromadar.approvals (approval_id, workspace_id, run_id, kind, budget_threshold, obligations, card, \
         policy_version_id, promise_name, state, decision, decided_by_actor_id, decided_via, settled_at_ms, \
         deadline_ms, inline_wait_ms, created_at_ms, control_mac) VALUES ('00000000-0000-7000-8000-000000000007', \
         '00000000-0000-7000-8000-000000000001', '00000000-0000-7000-8000-000000000004', 'budget', 1000, \
         '[{\"kind\":\"soft_budget\"}]', '{}', '00000000-0000-7000-8000-000000000003', \
         'approval:00000000-0000-7000-8000-000000000007', 'approved', 'allow_for_run', \
         '00000000-0000-7000-8000-000000000002', 'cli', 2, 100, 0, 1, decode(repeat('11', 32), 'hex'))",
        "INSERT INTO daromadar.grants (grant_id, workspace_id, actor_id, granted_by_actor_id, source_approval_id, \
         scope, run_id, obligation_kind, rule_id, cedar_action, resource_constraint, policy_hash_at_creation, \
         grant_digest, created_at_ms, control_mac) VALUES ('00000000-0000-7000-8000-000000000008', \
         '00000000-0000-7000-8000-000000000001', '00000000-0000-7000-8000-000000000002', \
         '00000000-0000-7000-8000-000000000002', '00000000-0000-7000-8000-000000000007', 'run', \
         '00000000-0000-7000-8000-000000000004', 'rule_ask', 'rule-1', 'dev_effect', '{\"kind\":\"any_resource\"}', \
         decode(repeat('ab', 32), 'hex'), decode(repeat('22', 32), 'hex'), 3, decode(repeat('33', 32), 'hex'))",
        "INSERT INTO daromadar.memory_notes (workspace_id, note_id, revision, kind, status, trust, origin_trust, body, \
         entity_ns, provenance, content_sha256, chunk_count, tx_from_ms, created_by_actor_id, run_id, \
         status_changed_at_ms) VALUES ('00000000-0000-7000-8000-000000000001', \
         '00000000-0000-7000-8000-000000000009', 1, 'note', 'active', 'trusted', 'owner', 'body', 'main', '{}', \
         decode(repeat('44', 32), 'hex'), 1, 1, '00000000-0000-7000-8000-000000000002', \
         '00000000-0000-7000-8000-000000000004', 1)",
    ] {
        exec(&owner, stmt)
            .await
            .unwrap_or_else(|e| panic!("{stmt}: {e}"));
    }
    apply_grants(&owner, APP_ROLE).await.unwrap();
    let app = db.app().await;
    for stmt in [
        "DELETE FROM daromadar.grants",
        "UPDATE daromadar.memory_notes SET run_id = NULL",
    ] {
        let e = exec(&app, stmt).await.expect_err(stmt);
        assert_eq!(sqlstate(&e).as_deref(), Some("42501"), "{stmt}");
    }
    exec(
        &app,
        &format!("DELETE FROM daromadar.runs WHERE run_id = '{RUN}'"),
    )
    .await
    .unwrap();
    let grants: i64 = sqlx::query_scalar("SELECT count(*) FROM daromadar.grants")
        .fetch_one(&owner)
        .await
        .unwrap();
    assert_eq!(grants, 0, "cascaded from runs");
    let (run, by): (Option<String>, String) = sqlx::query_as(
        "SELECT run_id::text, created_by_actor_id::text FROM daromadar.memory_notes",
    )
    .fetch_one(&owner)
    .await
    .unwrap();
    assert_eq!((run, by.as_str()), (None, OWNER));
    app.close().await;
    owner.close().await;
    db.teardown().await;
}

/// PZ-13-3: inserting into the `GENERATED ALWAYS AS IDENTITY` table needs no privilege on its sequence (spec 13
/// §4.3 keeps the sequence grant anyway).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn identity_insert_sequence_privilege() {
    let admin = crate::it_require_pg!();
    let db = TestDb::create(&admin).await;
    let owner = db.owner().await;
    apply_grants(&owner, APP_ROLE).await.unwrap();
    exec(
        &owner,
        &format!("REVOKE ALL ON ALL SEQUENCES IN SCHEMA daromadar FROM {APP_ROLE}"),
    )
    .await
    .unwrap();
    let app = db.app().await;
    let usage = "SELECT has_sequence_privilege(current_user, \
                 pg_get_serial_sequence('daromadar.telemetry_outbox', 'id'), 'USAGE')";
    assert!(!scalar_bool(&app, usage).await);
    let id: i64 = sqlx::query_scalar(
        "INSERT INTO daromadar.telemetry_outbox (event_id, target, entity_id, row, created_at_ms, \
         next_attempt_at_ms) VALUES ('00000000-0000-7000-8000-00000000000a', 'llm_turns', \
         '00000000-0000-7000-8000-00000000000b', '{}', 1, 1) RETURNING id",
    )
    .fetch_one(&app)
    .await
    .unwrap();
    assert_eq!(id, 1);
    apply_grants(&owner, APP_ROLE).await.unwrap();
    assert!(
        scalar_bool(&app, usage).await,
        "the grant pass restores the sequence grant"
    );
    app.close().await;
    owner.close().await;
    db.teardown().await;
}

/// PZ-13-5: the column name `row` works unquoted in an insert list, `RETURNING`, `WHERE`, `SET` and a claim of the
/// outbox shape (`UPDATE … WHERE id IN (… FOR UPDATE SKIP LOCKED) RETURNING …, row, …`).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn row_column_name_unquoted() {
    let admin = crate::it_require_pg!();
    let db = TestDb::create(&admin).await;
    let owner = db.owner().await;
    apply_grants(&owner, APP_ROLE).await.unwrap();
    let app = db.app().await;
    let (id, row): (i64, String) = sqlx::query_as(
        "INSERT INTO daromadar.telemetry_outbox (event_id, target, entity_id, row, created_at_ms, \
         next_attempt_at_ms) VALUES ('00000000-0000-7000-8000-00000000000c', 'tool_calls', \
         '00000000-0000-7000-8000-00000000000d', '{\"a\":1}', 1, 1) RETURNING id, row::text",
    )
    .fetch_one(&app)
    .await
    .unwrap();
    assert_eq!(row, "{\"a\": 1}");
    let hit: i64 =
        sqlx::query_scalar("SELECT count(*) FROM daromadar.telemetry_outbox WHERE row ? 'a'")
            .fetch_one(&app)
            .await
            .unwrap();
    assert_eq!(hit, 1);
    exec(
        &app,
        "UPDATE daromadar.telemetry_outbox SET row = '{\"b\":2}'",
    )
    .await
    .unwrap();
    let claimed: Vec<(i64, String, String)> = sqlx::query_as(
        "UPDATE daromadar.telemetry_outbox SET claimed_until_ms = 10, attempts = attempts + 1 \
         WHERE id IN (SELECT id FROM daromadar.telemetry_outbox \
                      WHERE delivered_at_ms IS NULL AND dead_at_ms IS NULL ORDER BY id LIMIT 10 \
                      FOR UPDATE SKIP LOCKED) \
         RETURNING id, target, row::text",
    )
    .fetch_all(&app)
    .await
    .unwrap();
    assert_eq!(
        claimed,
        vec![(id, "tool_calls".to_owned(), "{\"b\": 2}".to_owned())]
    );
    app.close().await;
    owner.close().await;
    db.teardown().await;
}

/// PZ-13-1: `sqlx::raw_sql` runs a multi-statement file inside the migration's transaction, and a failing file is
/// rolled back as a whole; earlier files stay and the lock is released.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn raw_sql_multi_statement_in_tx() {
    let admin = crate::it_require_pg!();
    let db = TestDb::create(&admin).await;
    let owner = db.owner().await;
    // The script joins the open transaction, as the migrator runs it (`begin`, `raw_sql` on the transaction): a
    // rollback afterwards removes both tables. A script that ran as its own implicit transaction would have committed
    // them, which the failing-file case below alone could not tell apart.
    let mut tx = owner.begin().await.unwrap();
    let before: i64 = sqlx::query_scalar("SELECT txid_current()")
        .fetch_one(&mut *tx)
        .await
        .unwrap();
    sqlx::raw_sql(
        "CREATE TABLE daromadar.probe_x (id bigint);\nCREATE TABLE daromadar.probe_y (id integer);\n\
         INSERT INTO daromadar.probe_x SELECT txid_current();\n",
    )
    .execute(&mut *tx)
    .await
    .unwrap();
    let inside: (i64, bool) = sqlx::query_as(
        "SELECT (SELECT id FROM daromadar.probe_x), to_regclass('daromadar.probe_y') IS NOT NULL",
    )
    .fetch_one(&mut *tx)
    .await
    .unwrap();
    assert_eq!(
        inside,
        (before, true),
        "the script ran in the open transaction"
    );
    tx.rollback().await.unwrap();
    let after: (bool, bool) = sqlx::query_as(
        "SELECT to_regclass('daromadar.probe_x') IS NOT NULL, to_regclass('daromadar.probe_y') IS NOT NULL",
    )
    .fetch_one(&owner)
    .await
    .unwrap();
    assert_eq!(after, (false, false), "rolled back with the transaction");

    let many = Migration::embedded(
        EXPECTED_VERSION + 1,
        "probe_many",
        "CREATE TABLE daromadar.probe_a (id integer);\nCREATE TABLE daromadar.probe_b (id integer);\n\
         INSERT INTO daromadar.probe_a VALUES (1);\n",
    );
    let failing = Migration::embedded(
        EXPECTED_VERSION + 2,
        "probe_failing",
        "CREATE TABLE daromadar.probe_c (id integer);\nSELECT * FROM daromadar.probe_missing;\n",
    );
    let mut list = MIGRATIONS.to_vec();
    list.extend([many, failing]);
    assert_eq!(
        migrate_with(&owner, &list).await,
        Err(MigrateError::Sql {
            version: EXPECTED_VERSION + 2,
            sqlstate: "42P01".into()
        })
    );
    let state: (bool, bool, bool, i64, i32) = sqlx::query_as(
        "SELECT to_regclass('daromadar.probe_a') IS NOT NULL, to_regclass('daromadar.probe_b') IS NOT NULL, \
         to_regclass('daromadar.probe_c') IS NOT NULL, (SELECT count(*) FROM daromadar.probe_a), \
         (SELECT max(version) FROM daromadar._migrations)",
    )
    .fetch_one(&owner)
    .await
    .unwrap();
    assert_eq!(state, (true, true, false, 1, EXPECTED_VERSION + 1));
    // The pass released the per-schema lock: the next one starts at once.
    let r = tokio::time::timeout(
        std::time::Duration::from_secs(10),
        migrate_with(&owner, &list[..list.len() - 1]),
    )
    .await
    .expect("lock released")
    .unwrap();
    assert_eq!(r.applied, Vec::<i32>::new());
    owner.close().await;
    db.teardown().await;
}
