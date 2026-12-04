//! `run_bootstrap` against a real server (spec 13 §4.2, spec 10 §5.1): the database is created with its ACL and the
//! app role's settings, roles that exist already are left alone (several worktrees share one integration server),
//! and a second run changes nothing.

use daromadar_store_pg::{MigrateError, PgConfig, PgPool, run_bootstrap};

use crate::support::{APP_ROLE, OWNER_ROLE, exec, next_name, password_file, rewrite_url};

fn admin_config(admin: &str) -> PgConfig {
    PgConfig {
        url: admin.to_owned(),
        password_file: None,
        sslmode: "disable".to_owned(),
        pool_max: 2,
        pool_min: 0,
        connect_timeout_ms: 10_000,
    }
}

/// A database name of the harness shape that does not exist yet.
async fn unused_name(admin: &PgPool) -> String {
    loop {
        let name = next_name();
        let exists: bool = sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM pg_catalog.pg_database WHERE datname = $1)",
        )
        .bind(&name)
        .fetch_one(admin)
        .await
        .unwrap();
        if !exists {
            return name;
        }
    }
}

async fn settings_of_app_role(admin: &PgPool, name: &str) -> Vec<String> {
    let mut settings: Vec<String> = sqlx::query_scalar(
        "SELECT unnest(s.setconfig) FROM pg_catalog.pg_db_role_setting s \
         JOIN pg_catalog.pg_database d ON d.oid = s.setdatabase \
         JOIN pg_catalog.pg_roles r ON r.oid = s.setrole \
         WHERE d.datname = $1 AND r.rolname = $2",
    )
    .bind(name)
    .bind(APP_ROLE)
    .fetch_all(admin)
    .await
    .unwrap();
    settings.sort();
    settings
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn run_bootstrap_creates_the_database_and_is_idempotent() {
    let admin_url = crate::it_require_pg!();
    let admin = PgPool::connect(&admin_url).await.expect("admin connect");
    let name = unused_name(&admin).await;
    // The roles exist (`it-setup`); the files hold other passwords, which a bootstrap must not apply to them.
    let owner_file = password_file("bootstrap-owner.pass", "not-the-owner-password\n");
    let app_file = password_file("bootstrap-app.pass", "it's\\different\n");
    let cfg = admin_config(&admin_url);
    run_bootstrap(&cfg, &name, &owner_file, &app_file)
        .await
        .unwrap();

    let (owner, acl): (String, String) = sqlx::query_as(
        "SELECT r.rolname::text, coalesce(d.datacl::text, '') FROM pg_catalog.pg_database d \
         JOIN pg_catalog.pg_roles r ON r.oid = d.datdba WHERE d.datname = $1",
    )
    .bind(&name)
    .fetch_one(&admin)
    .await
    .unwrap();
    assert_eq!(owner, OWNER_ROLE);
    assert!(
        acl.contains(&format!("{APP_ROLE}=c/")),
        "CONNECT for the app role: {acl}"
    );
    assert!(
        !acl.contains("{=") && !acl.contains(",="),
        "nothing for PUBLIC: {acl}"
    );
    let settings = vec![
        "idle_in_transaction_session_timeout=60s".to_owned(),
        "search_path=\"\"".to_owned(),
        "statement_timeout=30s".to_owned(),
    ];
    assert_eq!(settings_of_app_role(&admin, &name).await, settings);

    // Existing roles kept their passwords: the test roles still log in with theirs.
    let app = PgPool::connect(&rewrite_url(&admin_url, Some((APP_ROLE, APP_ROLE)), &name))
        .await
        .expect("app connects with its it-setup password");
    let path: String = sqlx::query_scalar("SELECT current_setting('search_path')")
        .fetch_one(&app)
        .await
        .unwrap();
    assert_eq!(path, "\"\"");
    app.close().await;

    // A second run is a no-op.
    run_bootstrap(&cfg, &name, &owner_file, &app_file)
        .await
        .unwrap();
    assert_eq!(settings_of_app_role(&admin, &name).await, settings);

    exec(&admin, &format!("DROP DATABASE {name}"))
        .await
        .unwrap();
    admin.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn run_bootstrap_refuses_before_connecting() {
    let admin_url = crate::it_require_pg!();
    let cfg = admin_config(&admin_url);
    let file = password_file("bootstrap-any.pass", "x\n");
    assert_eq!(
        run_bootstrap(&cfg, "Bad Name", &file, &file).await,
        Err(MigrateError::Sql {
            version: 0,
            sqlstate: "42602".into()
        })
    );
    let missing =
        std::path::Path::new(env!("CARGO_TARGET_TMPDIR")).join("store-pg-it/no-such.pass");
    assert_eq!(
        run_bootstrap(&cfg, "it_daromadar_store_pg_unused", &missing, &file).await,
        Err(MigrateError::Unavailable)
    );
}
