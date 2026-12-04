//! What the composition root needs to reach PostgreSQL without naming `sqlx` (spec 13 §3.3, spec 00 §3.3,
//! spec 10 §5.4): the pool type, the connection settings, the one pool constructor and the outer migration lock of
//! spec 10 §5.2 step 1.
//!
//! A password is read from its file and handed to the connection options. It never appears in a URL, an argv, a
//! log line or an error (spec 14 INV-02, INV-19): every failure here is a SQLSTATE or [`MigrateError::Unavailable`].
//! sqlx's `PgConnectOptions` prints its password in `Debug`, so no options value is ever formatted.

use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::time::Duration;

use sqlx::postgres::{PgConnectOptions, PgPoolOptions, PgSslMode};
use sqlx::{ConnectOptions, Connection, PgConnection};

use crate::error::{MigrateError, sql_err};

/// The one pool type: the daemon builds one app pool with [`connect_pool`] and passes clones of it to every pg
/// adapter (the engine migrators take `&sqlx::PgPool`, which is this type).
pub use sqlx::PgPool;

/// Connection settings, built by the daemon from spec 10 §9.2's `[db]` keys.
///
/// `Debug` shows the URL only when it carries no password (one that does is refused at connect time anyway).
#[derive(Clone, PartialEq, Eq)]
pub struct PgConfig {
    /// `db.url` or `db.owner_url`. It carries no password; the password comes from [`PgConfig::password_file`]. A URL
    /// with a `user:password@` part or a `password` parameter is refused ([`MigrateError::Unavailable`]).
    pub url: String,
    /// `db.password_file` or `db.owner_password_file`, read at connect time.
    pub password_file: Option<PathBuf>,
    /// `disable`, `require` or `verify-full` (spec 10 §9.2).
    pub sslmode: String,
    /// Largest pool size.
    pub pool_max: u32,
    /// Connections kept open.
    pub pool_min: u32,
    /// How long a connect, or the wait for a pooled connection, may take.
    pub connect_timeout_ms: u64,
}

impl std::fmt::Debug for PgConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let url = if url_carries_password(&self.url) {
            "<redacted: carries a password>"
        } else {
            self.url.as_str()
        };
        f.debug_struct("PgConfig")
            .field("url", &url)
            .field("password_file", &self.password_file)
            .field("sslmode", &self.sslmode)
            .field("pool_max", &self.pool_max)
            .field("pool_min", &self.pool_min)
            .field("connect_timeout_ms", &self.connect_timeout_ms)
            .finish()
    }
}

/// `text` with `%XX` escapes decoded and `+` read as a space, as sqlx reads URL query keys.
fn percent_decoded(text: &str) -> Vec<u8> {
    let bytes = text.as_bytes();
    let hex = |b: u8| char::from(b).to_digit(16);
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        let escaped = match bytes.get(i..i + 3) {
            Some([b'%', hi, lo]) => hex(*hi).zip(hex(*lo)),
            _ => None,
        };
        if let Some((hi, lo)) = escaped {
            // Two hex digits: at most 255.
            out.extend(u8::try_from(hi * 16 + lo));
            i += 3;
        } else {
            out.push(if bytes[i] == b'+' { b' ' } else { bytes[i] });
            i += 1;
        }
    }
    out
}

/// True when `url` carries a password, which spec 13 §3.3 forbids: a `user:password@` part in its authority (an
/// empty password included), or a `password` query parameter (its key percent-decoded, as sqlx reads it). Tabs and
/// line ends are dropped first, as the URL parser drops them.
fn url_carries_password(url: &str) -> bool {
    let url: String = url
        .chars()
        .filter(|c| !matches!(c, '\t' | '\n' | '\r'))
        .collect();
    let rest = url.split_once("://").map_or(url.as_str(), |(_, r)| r);
    let authority_end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    if rest[..authority_end]
        .rsplit_once('@')
        .is_some_and(|(userinfo, _)| userinfo.contains(':'))
    {
        return true;
    }
    let query = rest
        .split_once('?')
        .map(|(_, q)| q.split_once('#').map_or(q, |(q, _)| q));
    query.into_iter().flat_map(|q| q.split('&')).any(|pair| {
        let key = pair.split_once('=').map_or(pair, |(k, _)| k);
        percent_decoded(key) == b"password"
    })
}

/// Reads a password file: its content without one trailing line end (`\n` or `\r\n`). An unreadable or empty file
/// is [`MigrateError::Unavailable`]; the path and the content appear in no error.
pub(crate) fn read_password(path: &Path) -> Result<String, MigrateError> {
    let text = std::fs::read_to_string(path).map_err(|_| MigrateError::Unavailable)?;
    let password = text
        .strip_suffix("\r\n")
        .or_else(|| text.strip_suffix('\n'))
        .unwrap_or(&text);
    if password.is_empty() {
        return Err(MigrateError::Unavailable);
    }
    Ok(password.to_owned())
}

/// The `sslmode` values of spec 10 §9.2.
fn ssl_mode(value: &str) -> Result<PgSslMode, MigrateError> {
    match value {
        "disable" => Ok(PgSslMode::Disable),
        "require" => Ok(PgSslMode::Require),
        "verify-full" => Ok(PgSslMode::VerifyFull),
        _ => Err(MigrateError::Unavailable),
    }
}

/// Connection options for `cfg`, with the password from its file. A URL that carries a password is refused before
/// it is parsed. Statement logging is off: no statement text of these connections reaches a client-side log, the
/// bootstrap's password literals included.
pub(crate) fn connect_options(cfg: &PgConfig) -> Result<PgConnectOptions, MigrateError> {
    if url_carries_password(&cfg.url) {
        return Err(MigrateError::Unavailable);
    }
    let mut opts: PgConnectOptions = cfg.url.parse().map_err(|_| MigrateError::Unavailable)?;
    opts = opts.ssl_mode(ssl_mode(&cfg.sslmode)?);
    if let Some(file) = &cfg.password_file {
        opts = opts.password(&read_password(file)?);
    }
    Ok(opts.disable_statement_logging())
}

/// Opens the pool for `cfg` and one connection of it, so a wrong setting fails here.
///
/// # Errors
///
/// [`MigrateError::Sql`] (version 0) when the server refuses (for example `28P01` for a wrong password, `3D000`
/// for a missing database); [`MigrateError::Unavailable`] when it cannot be reached in `connect_timeout_ms` or the
/// settings cannot be used.
pub async fn connect_pool(cfg: &PgConfig) -> Result<PgPool, MigrateError> {
    let opts = connect_options(cfg)?;
    let max = cfg.pool_max.max(1);
    PgPoolOptions::new()
        .max_connections(max)
        .min_connections(cfg.pool_min.min(max))
        .acquire_timeout(Duration::from_millis(cfg.connect_timeout_ms))
        .connect_with(opts)
        .await
        .map_err(|e| sql_err(0, &e))
}

/// Opens one connection outside any pool, within `cfg.connect_timeout_ms` ([`MigrateError::Unavailable`] after it).
pub(crate) async fn connect_one(
    cfg: &PgConfig,
    opts: &PgConnectOptions,
) -> Result<PgConnection, MigrateError> {
    let timeout = Duration::from_millis(cfg.connect_timeout_ms);
    match tokio::time::timeout(timeout, PgConnection::connect_with(opts)).await {
        Ok(connected) => connected.map_err(|e| sql_err(0, &e)),
        Err(_) => Err(MigrateError::Unavailable),
    }
}

/// Spec 10 §5.2 step 1: the poll interval of the outer lock.
const LOCK_POLL: Duration = Duration::from_millis(500);
/// Spec 10 §5.2 step 1: tries at 0, 0.5, …, 60 s, then [`MigrateError::LockTimeout`].
const LOCK_TRIES: u32 = 121;

/// Spec 10 §5.2 step 1: the outer advisory lock of the migration pass, on its own owner connection (never taken from
/// a pool). It is held until [`OuterMigrationLock::release`]; dropping it closes the connection, which releases the
/// lock with the session.
pub struct OuterMigrationLock {
    conn: PgConnection,
    key: i64,
}

impl std::fmt::Debug for OuterMigrationLock {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("OuterMigrationLock")
            .field("key", &self.key)
            .finish_non_exhaustive()
    }
}

/// One try of `pg_try_advisory_lock` on a connection.
type TryLock = for<'a> fn(
    &'a mut PgConnection,
    i64,
) -> Pin<Box<dyn Future<Output = Result<bool, MigrateError>> + Send + 'a>>;

fn try_advisory_lock(
    conn: &mut PgConnection,
    key: i64,
) -> Pin<Box<dyn Future<Output = Result<bool, MigrateError>> + Send + '_>> {
    Box::pin(async move {
        sqlx::query_scalar("SELECT pg_try_advisory_lock($1)")
            .bind(key)
            .fetch_one(conn)
            .await
            .map_err(|e| sql_err(0, &e))
    })
}

/// Calls `try_once` up to `tries` times, `interval` apart, until it returns `true`; [`MigrateError::LockTimeout`]
/// when it never does.
async fn poll_lock<S, F>(
    state: &mut S,
    tries: u32,
    interval: Duration,
    mut try_once: F,
) -> Result<(), MigrateError>
where
    F: for<'a> FnMut(
        &'a mut S,
    ) -> Pin<Box<dyn Future<Output = Result<bool, MigrateError>> + Send + 'a>>,
{
    for attempt in 0..tries {
        if attempt > 0 {
            tokio::time::sleep(interval).await;
        }
        if try_once(state).await? {
            return Ok(());
        }
    }
    Err(MigrateError::LockTimeout)
}

impl OuterMigrationLock {
    /// Opens a dedicated connection with `owner` and polls `pg_try_advisory_lock(key)` every 500 ms for up to 60 s.
    ///
    /// # Errors
    ///
    /// [`MigrateError::LockTimeout`] when another session holds the lock for 60 s; [`MigrateError::Sql`] or
    /// [`MigrateError::Unavailable`] when the connection fails or does not open within `connect_timeout_ms`.
    pub async fn acquire(owner: &PgConfig, key: i64) -> Result<OuterMigrationLock, MigrateError> {
        let opts = connect_options(owner)?;
        let mut conn = connect_one(owner, &opts).await?;
        let try_lock: TryLock = try_advisory_lock;
        match poll_lock(&mut conn, LOCK_TRIES, LOCK_POLL, |c| try_lock(c, key)).await {
            Ok(()) => Ok(OuterMigrationLock { conn, key }),
            Err(e) => {
                let _ = conn.close().await;
                Err(e)
            }
        }
    }

    /// Unlocks and closes the connection.
    ///
    /// # Errors
    ///
    /// [`MigrateError::Sql`] or [`MigrateError::Unavailable`] when the unlock fails; the connection is closed
    /// either way, which releases the lock.
    pub async fn release(self) -> Result<(), MigrateError> {
        let OuterMigrationLock { mut conn, key } = self;
        let unlocked = sqlx::query("SELECT pg_advisory_unlock($1)")
            .bind(key)
            .execute(&mut conn)
            .await
            .map(|_| ())
            .map_err(|e| sql_err(0, &e));
        let closed = conn.close().await.map_err(|e| sql_err(0, &e));
        unlocked.and(closed)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch(name: &str) -> PathBuf {
        let dir = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../target/tmp/daromadar-store-pg-unit");
        std::fs::create_dir_all(&dir).unwrap();
        dir.join(format!("{name}-{}", std::process::id()))
    }

    fn cfg(url: &str, sslmode: &str, password_file: Option<PathBuf>) -> PgConfig {
        PgConfig {
            url: url.to_owned(),
            password_file,
            sslmode: sslmode.to_owned(),
            pool_max: 4,
            pool_min: 1,
            connect_timeout_ms: 5_000,
        }
    }

    #[test]
    fn password_files_lose_one_line_end_only() {
        let path = scratch("pw");
        for (content, want) in [
            ("s3cret\n", Some("s3cret")),
            ("s3cret\r\n", Some("s3cret")),
            ("s3cret", Some("s3cret")),
            ("s3cret\n\n", Some("s3cret\n")),
            (" s3cret ", Some(" s3cret ")),
            ("", None),
            ("\n", None),
        ] {
            std::fs::write(&path, content).unwrap();
            assert_eq!(read_password(&path).ok().as_deref(), want, "{content:?}");
        }
        std::fs::remove_file(&path).unwrap();
        assert_eq!(read_password(&path), Err(MigrateError::Unavailable));
    }

    #[test]
    fn options_take_the_password_from_its_file() {
        let path = scratch("pw-opts");
        std::fs::write(&path, "from-file\n").unwrap();
        let with = connect_options(&cfg(
            "postgres://daromadar_app@127.0.0.1:5432/daromadar",
            "disable",
            Some(path.clone()),
        ))
        .unwrap();
        assert_eq!(with.get_username(), "daromadar_app");
        assert_eq!(with.get_database(), Some("daromadar"));
        assert!(matches!(with.get_ssl_mode(), PgSslMode::Disable));
        let require = connect_options(&cfg(
            "postgres://u@127.0.0.1/d",
            "require",
            Some(path.clone()),
        ))
        .unwrap();
        assert!(matches!(require.get_ssl_mode(), PgSslMode::Require));
        std::fs::remove_file(&path).unwrap();
        let verify =
            connect_options(&cfg("postgres://u@127.0.0.1/d", "verify-full", None)).unwrap();
        assert!(matches!(verify.get_ssl_mode(), PgSslMode::VerifyFull));
    }

    #[test]
    fn unusable_settings_are_unavailable() {
        for (url, sslmode) in [
            ("postgres://u@127.0.0.1/d", "prefer"),
            ("postgres://u@127.0.0.1/d", ""),
            ("not a url", "disable"),
            ("postgres://u@127.0.0.1:notaport/d", "disable"),
            // Spec 13 §3.3: the URL never carries a password.
            ("postgres://u:secret@127.0.0.1/d", "disable"),
            ("postgres://u@127.0.0.1/d?password=secret", "disable"),
        ] {
            assert_eq!(
                connect_options(&cfg(url, sslmode, None)).err(),
                Some(MigrateError::Unavailable),
                "{url} {sslmode}"
            );
        }
        let missing = scratch("absent");
        assert_eq!(
            connect_options(&cfg("postgres://u@127.0.0.1/d", "disable", Some(missing))).err(),
            Some(MigrateError::Unavailable)
        );
    }

    #[test]
    fn passwords_in_urls_are_found() {
        for url in [
            "postgres://u:secret@127.0.0.1:5432/d",
            "postgres://u:@127.0.0.1/d",
            "postgres://user@host:pw@127.0.0.1/d",
            "postgres://u@127.0.0.1/d?password=secret",
            "postgres://u@127.0.0.1/d?sslmode=disable&password=",
            "postgres://u@127.0.0.1/d?pass%77ord=secret",
            "postgres://u@127.0.0.1/d?PASS%77ORD=x&pass\nword=secret",
            "postgres://u:se\ncret@127.0.0.1/d",
        ] {
            assert!(url_carries_password(url), "{url:?}");
        }
        for url in [
            "postgres://u@127.0.0.1:5432/d",
            "postgres://127.0.0.1/d",
            "postgres://[::1]:5432/d",
            "postgres://u@[::1]:5432/d?sslmode=disable",
            "postgres://u@127.0.0.1/d?application_name=a:b@c",
            "postgres://u@127.0.0.1/d?passwordx=1&xpassword=2",
            "postgres://u@127.0.0.1/a:b@c",
            "postgres://u@127.0.0.1/d#password=x",
            "postgres://u@%2Ftmp%2Fpg/d",
        ] {
            assert!(!url_carries_password(url), "{url:?}");
        }
        assert_eq!(percent_decoded("a%2Fb+c%zz%4"), b"a/b c%zz%4");
    }

    #[test]
    fn debug_never_shows_a_url_password() {
        let with = cfg("postgres://u:secret@127.0.0.1/d", "disable", None);
        let shown = format!("{with:?}");
        assert!(!shown.contains("secret"), "{shown}");
        assert!(shown.contains("<redacted"), "{shown}");
        let without = cfg("postgres://u@127.0.0.1/d", "disable", None);
        assert!(
            format!("{without:?}").contains("url: \"postgres://u@127.0.0.1/d\""),
            "{without:?}"
        );
    }

    struct Fake {
        calls: u32,
        succeed_at: Option<u32>,
        fail_at: Option<u32>,
    }

    fn fake_try(
        f: &mut Fake,
    ) -> Pin<Box<dyn Future<Output = Result<bool, MigrateError>> + Send + '_>> {
        Box::pin(async move {
            f.calls += 1;
            if f.fail_at == Some(f.calls) {
                return Err(MigrateError::Unavailable);
            }
            Ok(f.succeed_at == Some(f.calls))
        })
    }

    #[tokio::test(start_paused = true)]
    async fn outer_lock_polls_every_500_ms_for_60_s() {
        let start = tokio::time::Instant::now();
        let mut never = Fake {
            calls: 0,
            succeed_at: None,
            fail_at: None,
        };
        assert_eq!(
            poll_lock(&mut never, LOCK_TRIES, LOCK_POLL, fake_try).await,
            Err(MigrateError::LockTimeout)
        );
        assert_eq!(never.calls, 121);
        assert_eq!(start.elapsed(), Duration::from_secs(60));

        let start = tokio::time::Instant::now();
        let mut third = Fake {
            calls: 0,
            succeed_at: Some(3),
            fail_at: None,
        };
        assert_eq!(
            poll_lock(&mut third, LOCK_TRIES, LOCK_POLL, fake_try).await,
            Ok(())
        );
        assert_eq!(third.calls, 3);
        assert_eq!(start.elapsed(), Duration::from_millis(1_000));

        let mut broken = Fake {
            calls: 0,
            succeed_at: None,
            fail_at: Some(2),
        };
        assert_eq!(
            poll_lock(&mut broken, LOCK_TRIES, LOCK_POLL, fake_try).await,
            Err(MigrateError::Unavailable)
        );
        assert_eq!(broken.calls, 2);
    }
}
