//! Integration harness (spec 11 §5.3–§5.4), copied from zaamin-pg's and extended with the migrated template
//! database of spec 11 §5.4: [`TestDb::create`] clones `it_daromadar_store_pg_tmpl_<d>`, which is built once per
//! migration content, instead of migrating every test database again. The environment variables are those of spec
//! 11 §5.3 and no others: the tier is gated by `DAROMADAR_IT_PG_URL`; databases are created and dropped through
//! `DAROMADAR_IT_PG_ADMIN_URL` (unset: `DAROMADAR_IT_PG_URL`); the app role is `DAROMADAR_IT_PG_APP_URL` (unset: the
//! test role `it-setup` created).
//!
//! Included from `tests/integration/main.rs` as `#[cfg(test)] #[path = "../support/mod.rs"] mod support;`, so the
//! SKIP lines printed by [`service_url`] and [`live_provider`] count as test code for `allow-print-in-tests`.
// Not every test module uses every helper.
#![allow(dead_code)]

use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use daromadar_store_pg::{MIGRATIONS, PgPool};

/// Engine prefix of this crate's variables: none, daromadar crates read the `DAROMADAR_IT_*` names only.
pub const ENGINE: Option<&str> = None;

/// The PostgreSQL schema of this crate.
pub const SCHEMA: &str = "daromadar";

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

/// Early-returns from the calling test when the service is not configured; evaluates to its URL (spec 11 §5.4).
#[macro_export]
macro_rules! it_require {
    ($svc:expr) => {
        match $crate::support::service_url($crate::support::ENGINE, $svc) {
            Some(u) => u,
            None => return,
        }
    };
}

/// [`it_require!`] for PostgreSQL, evaluating to the admin URL instead: spec 13 Tests create and drop databases
/// through `DAROMADAR_IT_PG_ADMIN_URL`, which falls back to `DAROMADAR_IT_PG_URL`.
#[macro_export]
macro_rules! it_require_pg {
    () => {
        $crate::support::admin_url($crate::it_require!($crate::support::Service::Pg))
    };
}

/// `DAROMADAR_IT_PG_ADMIN_URL`, or `pg_url` when it is unset (spec 11 §5.3).
pub fn admin_url(pg_url: String) -> String {
    system::var("DAROMADAR_IT_PG_ADMIN_URL").unwrap_or(pg_url)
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

/// `text` with its `%XX` escapes decoded (a URL's userinfo or query value).
fn percent_decode(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        let escaped = bytes
            .get(i + 1..i + 3)
            .filter(|h| bytes[i] == b'%' && h.iter().all(u8::is_ascii_hexdigit))
            .and_then(|h| std::str::from_utf8(h).ok())
            .and_then(|h| u8::from_str_radix(h, 16).ok());
        match escaped {
            Some(b) => {
                out.push(b);
                i += 3;
            }
            None => {
                out.push(bytes[i]);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// `url` without its password, and that password (decoded) when the userinfo or a `password` parameter held one. A
/// `PgConfig` URL never carries a password (spec 13 §3.3), so tests that hand the admin URL to the crate move it into
/// a file.
pub fn split_password(url: &str) -> (String, Option<String>) {
    let (scheme, rest) = url.split_once("://").unwrap_or(("postgres", url));
    let (before_query, query) = match rest.split_once('?') {
        Some((a, q)) => (a, Some(q)),
        None => (rest, None),
    };
    let (authority, path) =
        before_query.split_at(before_query.find('/').unwrap_or(before_query.len()));
    let mut password = None;
    let authority = match authority.rsplit_once('@') {
        Some((userinfo, host)) => match userinfo.split_once(':') {
            Some((user, pw)) => {
                password = Some(percent_decode(pw));
                format!("{user}@{host}")
            }
            None => authority.to_owned(),
        },
        None => authority.to_owned(),
    };
    let mut kept = Vec::new();
    for pair in query
        .into_iter()
        .flat_map(|q| q.split('&'))
        .filter(|p| !p.is_empty())
    {
        match pair.split_once('=') {
            Some(("password", value)) => password = Some(percent_decode(value)),
            _ => kept.push(pair),
        }
    }
    let mut out = format!("{scheme}://{authority}{path}");
    if !kept.is_empty() {
        out.push('?');
        out.push_str(&kept.join("&"));
    }
    (out, password)
}

/// `url` with `user` and no password (the password goes in a file, spec 13 §3.3) on database `name`.
pub fn url_without_password(url: &str, user: &str, name: &str) -> String {
    rewrite_url(url, Some((user, "")), name).replacen(&format!("{user}:@"), &format!("{user}@"), 1)
}

/// A file with `content` under the integration target's own directory (`CARGO_TARGET_TMPDIR`), named per process.
pub fn password_file(name: &str, content: &str) -> std::path::PathBuf {
    let dir = std::path::Path::new(env!("CARGO_TARGET_TMPDIR")).join("store-pg-it");
    std::fs::create_dir_all(&dir).expect("tmp dir");
    let path = dir.join(format!("{name}-{}", system::pid()));
    std::fs::write(&path, content).expect("write file");
    path
}

/// The URL of the app role on database `name`: `DAROMADAR_IT_PG_APP_URL` when set, else the test role that
/// `it-setup` created on the server of `admin_url`.
pub fn app_url(admin_url: &str, given: Option<String>, name: &str) -> String {
    match given {
        Some(u) => rewrite_url(&u, None, name),
        None => rewrite_url(admin_url, Some((APP_ROLE, APP_ROLE)), name),
    }
}

/// The SQLSTATE of a failed statement.
pub fn sqlstate(e: &sqlx::Error) -> Option<String> {
    e.as_database_error()
        .and_then(|d| d.code())
        .map(|c| c.into_owned())
}

/// Runs one dynamic statement (test DDL and DCL built from constants).
pub async fn exec(pool: &PgPool, sql: &str) -> Result<(), sqlx::Error> {
    sqlx::raw_sql(sqlx::AssertSqlSafe(sql.to_owned()))
        .execute(pool)
        .await
        .map(|_| ())
}

/// This crate's package name as a database-name part (`daromadar_store_pg`).
fn crate_part() -> String {
    env!("CARGO_PKG_NAME").replace('-', "_")
}

/// The first 16 lowercase hex digits of SHA-256 over the embedded migrations (`NNNN_<name>.sql <checksum hex>`
/// per line, in order): one template per migration content (spec 11 §5.4).
pub fn migrations_digest16() -> String {
    let mut text = String::new();
    for m in MIGRATIONS {
        let hex: String = m.checksum().iter().map(|b| format!("{b:02x}")).collect();
        text.push_str(&format!("{:04}_{}.sql {hex}\n", m.version, m.name));
    }
    daromadar_types::canon::sha256(text.as_bytes())
        .iter()
        .take(8)
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// `it_<crate>_tmpl_<d>`.
pub fn template_name() -> String {
    format!("it_{}_tmpl_{}", crate_part(), migrations_digest16())
}

static DB_COUNTER: AtomicU64 = AtomicU64::new(0);

/// SQLSTATE `42P04` (duplicate_database).
const DUPLICATE_DATABASE: &str = "42P04";
/// SQLSTATE `55006` (object_in_use): the template has a session.
const OBJECT_IN_USE: &str = "55006";
/// SQLSTATE `3D000` (invalid_catalog_name): the template is gone.
const NO_SUCH_DATABASE: &str = "3D000";

/// The next name of the harness shape `it_<crate>_<pid>_<n>`, without creating anything (the bootstrap test
/// creates its database through `run_bootstrap`).
pub fn next_name() -> String {
    let n = DB_COUNTER.fetch_add(1, Ordering::Relaxed);
    format!("it_{}_{}_{n}", crate_part(), system::pid())
}

/// Creates `it_<crate>_<pid>_<n>` with `extra` appended to `CREATE DATABASE <name> OWNER daromadar_owner` (for
/// example ` TEMPLATE …`), taking the next counter value while the name exists (42P04).
async fn create_named(admin: &PgPool, extra: &str) -> Result<String, sqlx::Error> {
    loop {
        let name = next_name();
        let sql = format!("CREATE DATABASE {name}{extra} OWNER {OWNER_ROLE}");
        match exec(admin, &sql).await {
            Ok(()) => return Ok(name),
            Err(e) if sqlstate(&e).as_deref() == Some(DUPLICATE_DATABASE) => {}
            Err(e) => return Err(e),
        }
    }
}

/// A fresh database owned by `daromadar_owner`. [`TestDb::create`] clones the migrated template;
/// [`TestDb::create_empty`] leaves it empty (migration and snapshot tests). Dropped by [`TestDb::teardown`] unless
/// `DAROMADAR_IT_KEEP=1`.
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
    /// A database migrated with this crate's migrations (and only those), cloned from the template.
    pub async fn create(admin_url: &str) -> TestDb {
        let admin = PgPool::connect(admin_url)
            .await
            .expect("admin connect (DAROMADAR_IT_PG_ADMIN_URL or DAROMADAR_IT_PG_URL)");
        let name = clone_template(&admin, admin_url).await;
        admin.close().await;
        Self::named(admin_url, name)
    }

    /// A database without any migration.
    pub async fn create_empty(admin_url: &str) -> TestDb {
        let admin = PgPool::connect(admin_url)
            .await
            .expect("admin connect (DAROMADAR_IT_PG_ADMIN_URL or DAROMADAR_IT_PG_URL)");
        let name = create_named(&admin, "")
            .await
            .expect("create test database");
        admin.close().await;
        Self::named(admin_url, name)
    }

    fn named(admin_url: &str, name: String) -> TestDb {
        TestDb {
            url: rewrite_url(admin_url, Some((OWNER_ROLE, OWNER_ROLE)), &name),
            app_url: app_url(admin_url, system::var("DAROMADAR_IT_PG_APP_URL"), &name),
            name,
            admin_url: admin_url.to_owned(),
        }
    }

    /// A pool on this database as `daromadar_owner`.
    pub async fn owner(&self) -> PgPool {
        PgPool::connect(&self.url).await.expect("owner connect")
    }

    /// A pool on this database as `daromadar_app`.
    pub async fn app(&self) -> PgPool {
        PgPool::connect(&self.app_url).await.expect("app connect")
    }

    /// Drops the database (unless `DAROMADAR_IT_KEEP=1`). Close every pool on it first.
    pub async fn teardown(self) {
        if system::var("DAROMADAR_IT_KEEP").as_deref() == Some("1") {
            println!("KEEP database {}", self.name);
            return;
        }
        let admin = PgPool::connect(&self.admin_url)
            .await
            .expect("admin connect");
        let plain = format!("DROP DATABASE IF EXISTS {}", self.name);
        if exec(&admin, &plain).await.is_err() {
            // A pool that was dropped, not closed, may still be ending its sessions; the database is this test's own.
            let force = format!("DROP DATABASE IF EXISTS {} WITH (FORCE)", self.name);
            exec(&admin, &force).await.expect("drop database");
        }
        admin.close().await;
    }
}

/// `CREATE DATABASE it_<crate>_<pid>_<n> TEMPLATE <template> OWNER daromadar_owner`, building the template first when
/// it is missing (spec 11 §5.4). A clone refused because the template is in use (another process is cloning it) is
/// retried with backoff for up to 10 s; a clone that finds the template gone (`it-clean` ran in between) builds it
/// again.
async fn clone_template(admin: &PgPool, admin_url: &str) -> String {
    let template = template_name();
    let mut waited = Duration::ZERO;
    let mut backoff = Duration::from_millis(20);
    loop {
        match create_named(admin, &format!(" TEMPLATE {template}")).await {
            Ok(name) => return name,
            Err(e) if sqlstate(&e).as_deref() == Some(NO_SUCH_DATABASE) => {
                build_template(admin, admin_url, &template).await;
            }
            Err(e)
                if sqlstate(&e).as_deref() == Some(OBJECT_IN_USE)
                    && waited < Duration::from_secs(10) =>
            {
                tokio::time::sleep(backoff).await;
                waited += backoff;
                backoff = (backoff * 2).min(Duration::from_millis(500));
            }
            Err(e) => panic!("clone {template}: {e}"),
        }
    }
}

/// Builds the template under a test-database name of this process, migrates it, closes every connection to it and
/// renames it. When another process renamed its copy first (42P04), this copy is dropped and theirs is used, so the
/// template name only ever names a complete template.
async fn build_template(admin: &PgPool, admin_url: &str, template: &str) {
    let name = create_named(admin, "").await.expect("create template copy");
    let owner = PgPool::connect(&rewrite_url(
        admin_url,
        Some((OWNER_ROLE, OWNER_ROLE)),
        &name,
    ))
    .await
    .expect("owner connect to the template copy");
    daromadar_store_pg::migrate(&owner)
        .await
        .expect("migrate the template copy");
    owner.close().await;
    // A closed session may still be ending on the server (55006 for a moment): retry, as for a clone.
    let rename = format!("ALTER DATABASE {name} RENAME TO {template}");
    let mut waited = Duration::ZERO;
    loop {
        match exec(admin, &rename).await {
            Ok(()) => return,
            Err(e) if sqlstate(&e).as_deref() == Some(DUPLICATE_DATABASE) => {
                // Another process was first: use its template. Our copy has no session left that matters.
                let drop = format!("DROP DATABASE IF EXISTS {name} WITH (FORCE)");
                exec(admin, &drop)
                    .await
                    .expect("drop the losing template copy");
                return;
            }
            Err(e)
                if sqlstate(&e).as_deref() == Some(OBJECT_IN_USE)
                    && waited < Duration::from_secs(10) =>
            {
                tokio::time::sleep(Duration::from_millis(50)).await;
                waited += Duration::from_millis(50);
            }
            Err(e) => panic!("rename the template copy {name}: {e}"),
        }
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
        let url = "postgres://h/x?sslmode=disable&user=postgres&password=s3cret&dbname=x";
        assert_eq!(
            rewrite_url(url, Some(("o", "p")), "d"),
            "postgres://o:p@h/d?sslmode=disable"
        );
    }

    #[test]
    fn passwords_split_off() {
        assert_eq!(
            split_password("postgres://postgres:it@127.0.0.1:5432/postgres"),
            (
                "postgres://postgres@127.0.0.1:5432/postgres".to_owned(),
                Some("it".to_owned())
            )
        );
        assert_eq!(
            split_password("postgres://u:p%40ss@h/d?sslmode=disable&password=q&x=1"),
            (
                "postgres://u@h/d?sslmode=disable&x=1".to_owned(),
                Some("q".to_owned())
            )
        );
        assert_eq!(
            split_password("postgres://u:p%40ss@h/d"),
            ("postgres://u@h/d".to_owned(), Some("p@ss".to_owned()))
        );
        assert_eq!(
            split_password("postgres://postgres@127.0.0.1:55432/postgres"),
            (
                "postgres://postgres@127.0.0.1:55432/postgres".to_owned(),
                None
            )
        );
    }

    #[test]
    fn app_url_prefers_the_given_one() {
        let admin = "postgres://postgres@a:1/postgres";
        assert_eq!(
            app_url(admin, Some("postgres://u:p@b:2/x".to_owned()), "d"),
            "postgres://u:p@b:2/d"
        );
        assert_eq!(
            app_url(admin, None, "d"),
            "postgres://daromadar_app:daromadar_app@a:1/d"
        );
    }

    #[test]
    fn template_name_has_the_cleanable_shape() {
        let name = template_name();
        let digest = name
            .strip_prefix("it_daromadar_store_pg_tmpl_")
            .expect("prefix");
        assert_eq!(digest.len(), 16);
        assert!(
            digest
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        );
        assert_eq!(template_name(), name, "stable for one migration set");
    }
}
