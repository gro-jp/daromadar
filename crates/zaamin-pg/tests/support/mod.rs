//! Integration harness (spec 11 §5.3–§5.4). This file is the reference copied by the other adapters' harnesses;
//! only [`ENGINE`], [`SCHEMA`] and [`TestDb::create`]'s migration call are crate-specific. The environment variables
//! are those of spec 11 §5.3 and no others.
//!
//! Included from `tests/integration/main.rs` as `#[cfg(test)] #[path = "../support/mod.rs"] mod support;`, so the
//! SKIP lines printed by [`service_url`] and [`live_provider`] count as test code for `allow-print-in-tests`.
// Not every crate that copies this harness uses every helper.
#![allow(dead_code)]

use std::sync::atomic::{AtomicU64, Ordering};

/// Engine prefix of this crate's variables (`ZAAMIN_IT_PG_URL`, `ZAAMIN_IT_REQUIRED`, spec 11 §5.3).
pub const ENGINE: Option<&str> = Some("ZAAMIN");

/// The PostgreSQL schema of this crate.
pub const SCHEMA: &str = "zaamin";

/// Owner role created by `cargo xtask it-setup` (password = role name, test servers only).
pub const OWNER_ROLE: &str = "daromadar_owner";
/// DML role created by `cargo xtask it-setup` (password = role name, test servers only).
pub const APP_ROLE: &str = "daromadar_app";

/// An external service of the integration tier.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Service {
    /// PostgreSQL (`DAROMADAR_IT_PG_URL`).
    Pg,
    /// Qdrant (`DAROMADAR_IT_QDRANT_URL`).
    Qdrant,
    /// Valkey (`DAROMADAR_IT_VALKEY_URL`).
    Valkey,
    /// ClickHouse (`DAROMADAR_IT_CLICKHOUSE_URL`).
    ClickHouse,
    /// OTLP collector (`DAROMADAR_IT_OTLP_URL`).
    Otlp,
    /// Container runtime (`DAROMADAR_IT_DOCKER_HOST`).
    Docker,
    /// Model cache (`DAROMADAR_IT_MODELS_DIR`).
    Models,
}

impl Service {
    /// `(engine variable suffix, DAROMADAR_IT_* name)`.
    fn vars(self) -> (&'static str, &'static str) {
        match self {
            Self::Pg => ("PG_URL", "DAROMADAR_IT_PG_URL"),
            Self::Qdrant => ("QDRANT_URL", "DAROMADAR_IT_QDRANT_URL"),
            Self::Valkey => ("VALKEY_URL", "DAROMADAR_IT_VALKEY_URL"),
            Self::ClickHouse => ("CLICKHOUSE_URL", "DAROMADAR_IT_CLICKHOUSE_URL"),
            Self::Otlp => ("OTLP_URL", "DAROMADAR_IT_OTLP_URL"),
            Self::Docker => ("DOCKER_HOST", "DAROMADAR_IT_DOCKER_HOST"),
            Self::Models => ("MODELS_DIR", "DAROMADAR_IT_MODELS_DIR"),
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::Pg => "pg",
            Self::Qdrant => "qdrant",
            Self::Valkey => "valkey",
            Self::ClickHouse => "clickhouse",
            Self::Otlp => "otlp",
            Self::Docker => "docker",
            Self::Models => "models",
        }
    }
}

/// The environment, read only here (spec 00 §5: environment reads live in a `system` module).
pub mod system {
    /// A non-empty environment variable.
    #[allow(clippy::disallowed_methods)] // SYSTEM: the integration gate reads DAROMADAR_IT_* (spec 11 §5.3)
    pub fn var(name: &str) -> Option<String> {
        std::env::var(name).ok().filter(|v| !v.is_empty())
    }

    /// This process's id (test database names, spec 11 §5.4).
    pub fn pid() -> u32 {
        std::process::id()
    }

    /// Starts this test binary again as a helper process that runs only the test `name` (libtest `--exact`), with
    /// `marker` as one more argument (see [`has_arg`]) and `line` on its standard input (see [`stdin_line`]). Its
    /// stdout is discarded; its stderr is the caller's.
    #[allow(clippy::disallowed_methods)] // SYSTEM: crash tests kill a worker in another process (spec 11 §3.3)
    pub fn spawn_self(
        name: &str,
        marker: &str,
        line: &str,
    ) -> std::io::Result<std::process::Child> {
        use std::io::Write as _;
        let exe = std::env::current_exe()?;
        let mut child = std::process::Command::new(exe)
            .args([
                "--exact",
                name,
                marker,
                "--nocapture",
                "--test-threads",
                "1",
            ])
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::inherit())
            .spawn()?;
        let written = match child.stdin.take() {
            Some(mut stdin) => writeln!(stdin, "{line}"),
            None => Ok(()),
        };
        if let Err(e) = written {
            let _ = child.kill();
            let _ = child.wait();
            return Err(e);
        }
        Ok(child)
    }

    /// Whether this process was started with the argument `arg` (a helper of [`spawn_self`]).
    pub fn has_arg(arg: &str) -> bool {
        std::env::args().any(|a| a == arg)
    }

    /// The first line of standard input, if there is one.
    pub fn stdin_line() -> Option<String> {
        let mut line = String::new();
        std::io::stdin().read_line(&mut line).ok()?;
        Some(line.trim_end().to_owned()).filter(|l| !l.is_empty())
    }
}

/// `<ENGINE>_<suffix>` first, then the `DAROMADAR_IT_*` name.
fn lookup(engine_prefix: Option<&str>, suffix: &str, daromadar: &str) -> Option<String> {
    engine_prefix
        .and_then(|p| system::var(&format!("{p}_IT_{suffix}")))
        .or_else(|| system::var(daromadar))
}

/// True when `<ENGINE>_IT_REQUIRED` or `DAROMADAR_IT_REQUIRED` is `1`.
pub fn required(engine_prefix: Option<&str>) -> bool {
    lookup(engine_prefix, "REQUIRED", "DAROMADAR_IT_REQUIRED").as_deref() == Some("1")
}

/// `Some(url)` when configured; `None` after printing the SKIP line. Panics when REQUIRED=1 and unset.
pub fn service_url(engine_prefix: Option<&str>, service: Service) -> Option<String> {
    let (suffix, name) = service.vars();
    if let Some(v) = lookup(engine_prefix, suffix, name) {
        return Some(v);
    }
    assert!(
        !required(engine_prefix),
        "{} required but {name} is unset",
        service.label()
    );
    println!("SKIP {}: {name} unset", service.label());
    None
}

/// The live gate: true when `DAROMADAR_IT_LIVE_PROVIDERS` lists `provider`.
pub fn live_provider(provider: &str) -> bool {
    let listed = system::var("DAROMADAR_IT_LIVE_PROVIDERS")
        .is_some_and(|v| v.split(',').any(|p| p.trim() == provider));
    if !listed {
        println!("SKIP live {provider}: DAROMADAR_IT_LIVE_PROVIDERS does not list it");
    }
    listed
}

/// Early-returns from the calling test when the service is not configured; evaluates to the URL.
#[macro_export]
macro_rules! it_require {
    ($svc:expr) => {
        match $crate::support::service_url($crate::support::ENGINE, $svc) {
            Some(u) => u,
            None => return,
        }
    };
}

/// Replaces the user (and password) and the database of a `postgres://` URL. Query parameters that would override
/// them (`dbname`, and with a new user `user` and `password`) are removed; the others are kept.
pub fn rewrite_url(url: &str, user: Option<(&str, &str)>, database: &str) -> String {
    let (scheme, rest) = url.split_once("://").unwrap_or(("postgres", url));
    let (before_query, query) = match rest.split_once('?') {
        Some((a, q)) => (a, Some(q)),
        None => (rest, None),
    };
    let authority = before_query.split('/').next().unwrap_or_default();
    let host = authority.rsplit_once('@').map_or(authority, |(_, h)| h);
    let userinfo = match user {
        Some((u, p)) => format!("{u}:{p}@"),
        None => authority
            .rsplit_once('@')
            .map(|(ui, _)| format!("{ui}@"))
            .unwrap_or_default(),
    };
    let mut out = format!("{scheme}://{userinfo}{host}/{database}");
    let overrides = |pair: &&str| match pair.split_once('=').map_or(*pair, |(k, _)| k) {
        "dbname" => true,
        "user" | "password" => user.is_some(),
        _ => false,
    };
    let kept: Vec<&str> = query
        .into_iter()
        .flat_map(|q| q.split('&'))
        .filter(|pair| !pair.is_empty() && !overrides(pair))
        .collect();
    if !kept.is_empty() {
        out.push('?');
        out.push_str(&kept.join("&"));
    }
    out
}

/// The URL of the app role on database `name`: `<ENGINE>_IT_PG_APP_URL` or `DAROMADAR_IT_PG_APP_URL`, else the test
/// role that `it-setup` created on the server of `admin_url`. `DAROMADAR_IT_PG_APP_URL` belongs to the server of
/// `DAROMADAR_IT_PG_URL`, so it does not apply when `<ENGINE>_IT_PG_URL` names the server.
pub fn app_url(
    admin_url: &str,
    engine_server: Option<String>,
    engine_app: Option<String>,
    daromadar_app: Option<String>,
    name: &str,
) -> String {
    let given = engine_app.or(daromadar_app.filter(|_| engine_server.is_none()));
    match given {
        Some(u) => rewrite_url(&u, None, name),
        None => rewrite_url(admin_url, Some((APP_ROLE, APP_ROLE)), name),
    }
}

static DB_COUNTER: AtomicU64 = AtomicU64::new(0);

/// A fresh database `it_<crate>_<pid>_<n>`, owned by `daromadar_owner` and migrated with this crate's migrations
/// only. Dropped by [`TestDb::teardown`] unless `DAROMADAR_IT_KEEP=1`.
#[derive(Debug, Clone)]
pub struct TestDb {
    /// URL of the database as `daromadar_owner`.
    pub url: String,
    /// URL of the database as `daromadar_app`.
    pub app_url: String,
    /// Database name.
    pub name: String,
    admin_url: String,
}

impl TestDb {
    /// Creates and migrates a database. `admin_url` is a role that can `CREATE DATABASE`.
    pub async fn create(admin_url: &str) -> TestDb {
        let db = Self::create_empty(admin_url).await;
        let owner = sqlx::PgPool::connect(&db.url).await.expect("owner connect");
        zaamin_pg::migrate(&owner).await.expect("migrate");
        owner.close().await;
        db
    }

    /// Creates a database without migrating it (migration tests).
    pub async fn create_empty(admin_url: &str) -> TestDb {
        let admin = sqlx::PgPool::connect(admin_url)
            .await
            .expect("admin connect (DAROMADAR_IT_PG_URL)");
        let crate_name = env!("CARGO_PKG_NAME").replace('-', "_");
        let name = loop {
            let n = DB_COUNTER.fetch_add(1, Ordering::Relaxed);
            let name = format!("it_{crate_name}_{}_{n}", system::pid());
            let sql = format!("CREATE DATABASE {name} OWNER {OWNER_ROLE}");
            match sqlx::raw_sql(sqlx::AssertSqlSafe(sql))
                .execute(&admin)
                .await
            {
                Ok(_) => break name,
                Err(e)
                    if e.as_database_error().and_then(|d| d.code()).as_deref() == Some("42P04") => {
                }
                Err(e) => panic!("create database {name}: {e}"),
            }
        };
        admin.close().await;
        let engine = |suffix: &str| ENGINE.and_then(|p| system::var(&format!("{p}_IT_{suffix}")));
        let app_url = app_url(
            admin_url,
            engine("PG_URL"),
            engine("PG_APP_URL"),
            system::var("DAROMADAR_IT_PG_APP_URL"),
            &name,
        );
        TestDb {
            url: rewrite_url(admin_url, Some((OWNER_ROLE, OWNER_ROLE)), &name),
            app_url,
            name,
            admin_url: admin_url.to_owned(),
        }
    }

    /// [`TestDb::teardown`] from synchronous code (a `Drop` impl): runs on its own thread and runtime.
    pub fn teardown_blocking(self) {
        let joined = std::thread::spawn(move || {
            let rt = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .expect("teardown runtime");
            // The pools were dropped, not closed, so their sessions may still be ending; without FORCE,
            // DROP DATABASE would wait up to 5 s for them. The database is this test's own.
            rt.block_on(self.drop_database(true));
        })
        .join();
        if joined.is_err() {
            println!("teardown failed; `cargo xtask it-clean` drops leftovers");
        }
    }

    /// Drops the database (unless `DAROMADAR_IT_KEEP=1`). Close every pool on it first.
    pub async fn teardown(self) {
        self.drop_database(false).await;
    }

    async fn drop_database(self, force_first: bool) {
        if lookup(ENGINE, "KEEP", "DAROMADAR_IT_KEEP").as_deref() == Some("1") {
            println!("KEEP database {}", self.name);
            return;
        }
        let admin = sqlx::PgPool::connect(&self.admin_url)
            .await
            .expect("admin connect");
        let plain = format!("DROP DATABASE IF EXISTS {}", self.name);
        if force_first
            || sqlx::raw_sql(sqlx::AssertSqlSafe(plain))
                .execute(&admin)
                .await
                .is_err()
        {
            // A listener connection may still be closing; the database is this test's own.
            let force = format!("DROP DATABASE IF EXISTS {} WITH (FORCE)", self.name);
            sqlx::raw_sql(sqlx::AssertSqlSafe(force))
                .execute(&admin)
                .await
                .expect("drop database");
        }
        admin.close().await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls() {
        assert_eq!(
            rewrite_url(
                "postgres://postgres@127.0.0.1:55432/postgres",
                Some(("o", "p")),
                "d"
            ),
            "postgres://o:p@127.0.0.1:55432/d"
        );
        assert_eq!(
            rewrite_url("postgres://a:b@h/x?sslmode=disable", None, "d"),
            "postgres://a:b@h/d?sslmode=disable"
        );
        assert_eq!(rewrite_url("postgres://h:1", None, "d"), "postgres://h:1/d");
    }

    #[test]
    fn urls_with_identity_in_the_query() {
        // The client lets query parameters win, so a kept one would connect as the admin or to its database.
        let url = "postgres://h/x?sslmode=disable&user=postgres&password=s3cret&dbname=x&application_name=a";
        assert_eq!(
            rewrite_url(url, Some(("o", "p")), "d"),
            "postgres://o:p@h/d?sslmode=disable&application_name=a"
        );
        assert_eq!(
            rewrite_url(url, None, "d"),
            "postgres://h/d?sslmode=disable&user=postgres&password=s3cret&application_name=a"
        );
        assert_eq!(
            rewrite_url("postgres://h/x?password=s3cret", Some(("o", "p")), "d"),
            "postgres://o:p@h/d"
        );
        assert_eq!(rewrite_url("postgres://h/x?", None, "d"), "postgres://h/d");
        let opts: sqlx::postgres::PgConnectOptions =
            rewrite_url(url, Some(("o", "p")), "d").parse().unwrap();
        assert_eq!((opts.get_username(), opts.get_database()), ("o", Some("d")));
    }

    #[test]
    fn app_url_follows_the_server_of_the_admin_url() {
        let admin = "postgres://postgres@a:1/postgres";
        let app = || Some("postgres://u:p@b:2/x".to_owned());
        let theirs = "postgres://u:p@b:2/d";
        let derived = "postgres://daromadar_app:daromadar_app@a:1/d";
        let url = |server: Option<&str>, engine_app, app| {
            app_url(admin, server.map(str::to_owned), engine_app, app, "d")
        };
        assert_eq!(url(None, None, app()), theirs);
        assert_eq!(url(None, None, None), derived);
        assert_eq!(url(Some(admin), None, app()), derived);
        assert_eq!(url(Some(admin), app(), None), theirs);
        assert_eq!(url(None, app(), Some(admin.to_owned())), theirs);
    }

    /// Spec 11 §5.4: each harness checks that the app role cannot run DDL in the crate's schema, even with the DML
    /// privileges it has in production.
    #[tokio::test]
    async fn app_role_cannot_run_ddl_in_the_schema() {
        let url = crate::it_require!(Service::Pg);
        let db = TestDb::create(&url).await;
        let owner = sqlx::PgPool::connect(&db.url).await.expect("owner connect");
        for stmt in [
            format!("GRANT USAGE ON SCHEMA {SCHEMA} TO {APP_ROLE}"),
            format!(
                "GRANT SELECT, INSERT, UPDATE, DELETE ON ALL TABLES IN SCHEMA {SCHEMA} TO {APP_ROLE}"
            ),
        ] {
            sqlx::raw_sql(sqlx::AssertSqlSafe(stmt))
                .execute(&owner)
                .await
                .expect("grant");
        }
        let app = sqlx::PgPool::connect(&db.app_url)
            .await
            .expect("app connect");
        let (role, tables): (String, i64) = sqlx::query_as(
            "SELECT current_user::text, (SELECT count(*) FROM pg_tables WHERE schemaname = $1)",
        )
        .bind(SCHEMA)
        .fetch_one(&app)
        .await
        .expect("app query");
        assert_eq!(role, APP_ROLE);
        assert!(tables > 0, "the schema was migrated");
        let first: String = sqlx::query_scalar(
            "SELECT tablename::text FROM pg_tables WHERE schemaname = $1 ORDER BY tablename LIMIT 1",
        )
        .bind(SCHEMA)
        .fetch_one(&app)
        .await
        .expect("table");
        for stmt in [
            format!("CREATE TABLE {SCHEMA}.harness_ddl (id INTEGER)"),
            format!("ALTER TABLE {SCHEMA}.{first} ADD COLUMN harness_ddl INTEGER"),
            format!("CREATE INDEX harness_ddl ON {SCHEMA}.{first} ((1))"),
            format!("TRUNCATE {SCHEMA}.{first}"),
            format!("DROP TABLE {SCHEMA}.{first}"),
            format!(
                "CREATE FUNCTION {SCHEMA}.harness_ddl() RETURNS INTEGER LANGUAGE sql AS 'SELECT 1'"
            ),
            format!("DROP SCHEMA {SCHEMA} CASCADE"),
        ] {
            let e = sqlx::raw_sql(sqlx::AssertSqlSafe(stmt.clone()))
                .execute(&app)
                .await
                .expect_err(&stmt);
            let code = e.as_database_error().and_then(|d| d.code());
            assert_eq!(code.as_deref(), Some("42501"), "{stmt}: {e}");
        }
        app.close().await;
        owner.close().await;
        db.teardown().await;
    }
}
