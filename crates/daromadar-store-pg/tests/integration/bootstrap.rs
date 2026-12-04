//! `run_bootstrap` against a real server (spec 13 §4.2, spec 10 §5.1): the database is created with its ACL and the
//! app role's settings, roles that exist already are left alone (several worktrees share one integration server),
//! a second run changes nothing, and an administrator that is not a superuser is refused before any `CREATE`.

use daromadar_store_pg::{MigrateError, PgConfig, PgPool, run_bootstrap};

use crate::support::{
    APP_ROLE, OWNER_ROLE, exec, next_name, password_file, rewrite_url, split_password, system,
    url_without_password,
};

/// The administrator's settings: a password in the admin URL moves into a file (spec 13 §3.3).
fn admin_config(admin: &str) -> PgConfig {
    let (url, password) = split_password(admin);
    PgConfig {
        url,
        password_file: password.map(|p| password_file("bootstrap-admin.pass", &format!("{p}\n"))),
        sslmode: "disable".to_owned(),
        pool_max: 2,
        pool_min: 0,
        connect_timeout_ms: 10_000,
    }
}

/// The database of a `postgres://` URL (the part after the authority, before any parameter).
fn database_of(url: &str) -> String {
    let rest = url.split_once("://").map_or(url, |(_, r)| r);
    let path = rest.split_once('/').map_or("", |(_, p)| p);
    path.split_once('?').map_or(path, |(d, _)| d).to_owned()
}

async fn database_exists(admin: &PgPool, name: &str) -> bool {
    sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM pg_catalog.pg_database WHERE datname = $1)")
        .bind(name)
        .fetch_one(admin)
        .await
        .unwrap()
}

/// A database name of the harness shape that does not exist yet.
async fn unused_name(admin: &PgPool) -> String {
    loop {
        let name = next_name();
        if !database_exists(admin, &name).await {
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

/// Spec 14 INV-02: the bootstrap's admin session first turns the server's statement logging off, which needs a
/// superuser (spec 10 §5.1), so a `CREATE ROLE … PASSWORD` never reaches the server log. A role that is not a superuser
/// is refused with 42501 at that first step. This one could create the database itself (`CREATEDB`, member of the
/// owner role; checked below), so the refusal can only come from the first step, before any `CREATE` was sent.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn run_bootstrap_refuses_a_non_superuser_before_any_create() {
    let admin_url = crate::it_require_pg!();
    let admin = PgPool::connect(&admin_url).await.expect("admin connect");
    let role = format!("it_daromadar_store_pg_nosuper_{}", system::pid());
    let maintenance = database_of(&admin_url);
    exec(&admin, &format!("DROP ROLE IF EXISTS {role}"))
        .await
        .unwrap();
    // Test servers only: the password is the role name, as for the roles of `it-setup`.
    exec(
        &admin,
        &format!("CREATE ROLE {role} LOGIN CREATEDB PASSWORD '{role}' IN ROLE {OWNER_ROLE}"),
    )
    .await
    .unwrap();
    let cfg = PgConfig {
        url: url_without_password(&admin_url, &role, &maintenance),
        password_file: Some(password_file(
            "bootstrap-nosuper.pass",
            &format!("{role}\n"),
        )),
        ..admin_config(&admin_url)
    };
    let name = unused_name(&admin).await;
    let files = password_file("bootstrap-nosuper-roles.pass", "x\n");
    let refused = run_bootstrap(&cfg, &name, &files, &files).await;
    let created_by_bootstrap = database_exists(&admin, &name).await;

    // The control: the same role creates the database when it asks directly.
    let direct = PgPool::connect(&rewrite_url(
        &admin_url,
        Some((role.as_str(), role.as_str())),
        &maintenance,
    ))
    .await
    .expect("the test role connects");
    let direct_create = exec(
        &direct,
        &format!("CREATE DATABASE {name} OWNER {OWNER_ROLE}"),
    )
    .await;
    direct.close().await;
    let created_directly = database_exists(&admin, &name).await;

    exec(&admin, &format!("DROP DATABASE IF EXISTS {name}"))
        .await
        .unwrap();
    exec(&admin, &format!("DROP ROLE {role}")).await.unwrap();
    admin.close().await;

    assert_eq!(
        refused,
        Err(MigrateError::Sql {
            version: 0,
            sqlstate: "42501".into()
        })
    );
    assert!(!created_by_bootstrap, "nothing was created");
    assert!(
        direct_create.is_ok() && created_directly,
        "the role could have created the database: {direct_create:?}"
    );
}
