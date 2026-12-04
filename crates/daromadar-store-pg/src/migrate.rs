//! Migrations of schema `daromadar` with its own `daromadar._migrations` table (spec 13 §3).
//!
//! The runner is this crate's own (spec 00 §11.5, probe PZ-00-3: sqlx's `Migrator` has another table layout and lock
//! key): the nine files of `migrations/` are embedded in order, each recorded with the SHA-256 of its bytes (CRLF
//! read as LF), under the per-schema advisory lock `hashtextextended('daromadar._migrations', 0)` held on one
//! dedicated connection for the whole pass. That connection is closed when the pass ends or its future is dropped,
//! never returned to the pool, so a dropped pass cannot leave the lock held in a pooled session. The migrations
//! contain no `GRANT` or `REVOKE`: privileges come only from `apply_grants` (spec 13 §3.4 step 6).

use daromadar_types::canon;
use sqlx::pool::PoolConnection;
use sqlx::{Connection, PgPool, Postgres, Row};

use crate::error::{MigrateError, sql_err};

/// One embedded migration file `migrations/NNNN_<name>.sql` (spec 13 §3.1, §3.3).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Migration {
    /// `NNNN`; versions start at 1 and are contiguous.
    pub version: i32,
    /// `<name>`.
    pub name: &'static str,
    /// The file contents, executed as one script.
    pub sql: &'static str,
    /// The file's first line is `-- daromadar:no-transaction`: it runs outside a transaction (none in v1).
    pub no_transaction: bool,
}

/// The first line that makes a migration run outside a transaction (spec 13 §3.1).
pub(crate) const NO_TRANSACTION_HEADER: &str = "-- daromadar:no-transaction";

impl Migration {
    /// A migration whose `no_transaction` flag is read from its first line.
    #[must_use]
    pub const fn embedded(version: i32, name: &'static str, sql: &'static str) -> Self {
        Self {
            version,
            name,
            sql,
            no_transaction: has_no_transaction_header(sql),
        }
    }

    /// The `checksum` recorded in `daromadar._migrations`: [`checksum`] of the file.
    #[must_use]
    pub fn checksum(&self) -> [u8; 32] {
        checksum(self.sql)
    }
}

/// True when the first line of `sql` is exactly [`NO_TRANSACTION_HEADER`] (ended by LF, CRLF or the end of the file).
#[must_use]
pub(crate) const fn has_no_transaction_header(sql: &str) -> bool {
    let text = sql.as_bytes();
    let header = NO_TRANSACTION_HEADER.as_bytes();
    if text.len() < header.len() {
        return false;
    }
    let mut i = 0;
    while i < header.len() {
        if text[i] != header[i] {
            return false;
        }
        i += 1;
    }
    let rest = text.len() - header.len();
    rest == 0
        || text[header.len()] == b'\n'
        || (rest >= 2 && text[header.len()] == b'\r' && text[header.len() + 1] == b'\n')
}

/// SHA-256 of the file bytes with every CRLF read as LF (spec 13 §3.2), so a checkout that converts line ends
/// records the same checksum. A lone CR is kept.
#[must_use]
pub(crate) fn checksum(sql: &str) -> [u8; 32] {
    if sql.contains("\r\n") {
        canon::sha256(sql.replace("\r\n", "\n").as_bytes())
    } else {
        canon::sha256(sql.as_bytes())
    }
}

/// Parses a migration file name `^(\d{4})_([a-z0-9_]+)\.sql$` into its version and name (spec 13 §3.1). The
/// embedded list states versions and names itself; this parser is the unit tests' check that the files of
/// `migrations/` follow the rule and match that list.
#[cfg(test)]
pub(crate) fn parse_file_name(file: &str) -> Option<(i32, &str)> {
    let stem = file.strip_suffix(".sql")?;
    let (digits, name) = stem.split_at_checked(4)?;
    let name = name.strip_prefix('_')?;
    let valid_name = !name.is_empty()
        && name
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_');
    if !digits.bytes().all(|b| b.is_ascii_digit()) || !valid_name {
        return None;
    }
    digits.parse().ok().map(|version| (version, name))
}

/// Every embedded migration, in order: spec 13 §6.1 to §6.9, verbatim.
pub static MIGRATIONS: &[Migration] = &[
    Migration::embedded(1, "tenancy", include_str!("../migrations/0001_tenancy.sql")),
    Migration::embedded(
        2,
        "policy_providers_skills",
        include_str!("../migrations/0002_policy_providers_skills.sql"),
    ),
    Migration::embedded(
        3,
        "runs_turns_messages",
        include_str!("../migrations/0003_runs_turns_messages.sql"),
    ),
    Migration::embedded(
        4,
        "call_ledger",
        include_str!("../migrations/0004_call_ledger.sql"),
    ),
    Migration::embedded(
        5,
        "schedules_notifications",
        include_str!("../migrations/0005_schedules_notifications.sql"),
    ),
    Migration::embedded(6, "audit", include_str!("../migrations/0006_audit.sql")),
    Migration::embedded(
        7,
        "telemetry_outbox",
        include_str!("../migrations/0007_telemetry_outbox.sql"),
    ),
    Migration::embedded(8, "memory", include_str!("../migrations/0008_memory.sql")),
    Migration::embedded(
        9,
        "sandbox_volumes",
        include_str!("../migrations/0009_sandbox_volumes.sql"),
    ),
];

/// The highest embedded migration.
pub const EXPECTED_VERSION: i32 = 9;

/// What a [`migrate`] pass did.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct MigrationReport {
    /// Versions applied by this pass, in order.
    pub applied: Vec<i32>,
    /// Versions that were already applied, ascending.
    pub already: Vec<i32>,
}

/// The schema version found by [`check_schema`]. Named `SchemaVersion` so that it never clashes with the
/// per-schema `SchemaStatus` of spec 10 §5.4.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SchemaVersion {
    /// `max(version)` of `daromadar._migrations`; 0 when the table is absent or empty.
    pub db_version: i32,
    /// [`EXPECTED_VERSION`].
    pub expected: i32,
}

impl SchemaVersion {
    /// The start-up rule of spec 13 §3.4 under `db.migrate_on_start = "check"`: `Ok` only when the database is at
    /// the expected version; ahead is [`MigrateError::DatabaseAhead`] (in every mode), behind is
    /// [`MigrateError::DatabaseBehind`] (under `"auto"` the caller runs the migration pass instead).
    ///
    /// # Errors
    ///
    /// [`MigrateError::DatabaseAhead`] or [`MigrateError::DatabaseBehind`].
    pub fn require_current(self) -> Result<(), MigrateError> {
        let (db, binary) = (self.db_version, self.expected);
        match db.cmp(&binary) {
            std::cmp::Ordering::Equal => Ok(()),
            std::cmp::Ordering::Greater => Err(MigrateError::DatabaseAhead { db, binary }),
            std::cmp::Ordering::Less => Err(MigrateError::DatabaseBehind { db, binary }),
        }
    }
}

/// Checks the applied rows `(version, checksum)` against `embedded` and returns the indices of `embedded` still to
/// apply, in order (spec 13 §3.3 step 3).
///
/// # Errors
///
/// [`MigrateError::Gap`] when `embedded` is not numbered `1..=n` in order or the applied versions are not
/// contiguous from 1; [`MigrateError::DatabaseAhead`] when a version above the last embedded one is applied;
/// [`MigrateError::ChecksumMismatch`] when an applied checksum differs from the embedded file's.
pub(crate) fn plan(
    applied: &[(i32, Vec<u8>)],
    embedded: &[Migration],
) -> Result<Vec<usize>, MigrateError> {
    for (i, m) in embedded.iter().enumerate() {
        let want = position(i);
        if m.version != want {
            return Err(MigrateError::Gap { missing: want });
        }
    }
    let binary = embedded.last().map_or(0, |m| m.version);
    let mut versions: Vec<i32> = applied.iter().map(|(v, _)| *v).collect();
    versions.sort_unstable();
    if let Some(&db) = versions.last()
        && db > binary
    {
        return Err(MigrateError::DatabaseAhead { db, binary });
    }
    for (version, recorded) in applied {
        if let Some(m) = embedded.iter().find(|m| m.version == *version)
            && m.checksum().as_slice() != recorded.as_slice()
        {
            return Err(MigrateError::ChecksumMismatch { version: *version });
        }
    }
    for (i, v) in versions.iter().enumerate() {
        let want = position(i);
        if *v != want {
            return Err(MigrateError::Gap { missing: want });
        }
    }
    Ok(embedded
        .iter()
        .enumerate()
        .filter(|(_, m)| !versions.contains(&m.version))
        .map(|(i, _)| i)
        .collect())
}

/// The 1-based version expected at index `i`.
fn position(i: usize) -> i32 {
    i32::try_from(i).map_or(i32::MAX, |i| i.saturating_add(1))
}

const LOCK_SQL: &str = "SELECT pg_advisory_lock(hashtextextended('daromadar._migrations', 0))";
const UNLOCK_SQL: &str = "SELECT pg_advisory_unlock(hashtextextended('daromadar._migrations', 0))";

/// Spec 13 §3.2, created before `0001` is applied (not itself a numbered migration).
const BOOTSTRAP_SCHEMA: &str = "CREATE SCHEMA IF NOT EXISTS daromadar";
const BOOTSTRAP_TABLE: &str = "CREATE TABLE IF NOT EXISTS daromadar._migrations (
    version        integer PRIMARY KEY CHECK (version >= 1),
    name           text    NOT NULL,
    checksum       bytea   NOT NULL CHECK (octet_length(checksum) = 32),  -- SHA-256 of file bytes, CRLF -> LF
    applied_at_ms  bigint  NOT NULL,
    execution_ms   bigint  NOT NULL CHECK (execution_ms >= 0),
    binary_version text    NOT NULL                                       -- CARGO_PKG_VERSION of daromadar-store-pg
)";

/// The store clock before `daromadar.db_now_ms()` exists (spec 13 §6.1's expression).
const NOW_INLINE_SQL: &str = "SELECT (extract(epoch FROM clock_timestamp()) * 1000)::bigint";

/// The `_migrations` row of version 1: `applied_at_ms` from the inline expression of spec 13 §6.1.
const RECORD_FIRST_SQL: &str = "WITH t AS (SELECT (extract(epoch FROM clock_timestamp()) * 1000)::bigint AS ms) \
     INSERT INTO daromadar._migrations (version, name, checksum, applied_at_ms, execution_ms, binary_version) \
     SELECT $1, $2, $3, t.ms, GREATEST(t.ms - $4, 0), $5 FROM t";
/// The `_migrations` row of every later version: `applied_at_ms = daromadar.db_now_ms()` (spec 13 §3.3 step 4).
const RECORD_SQL: &str = "WITH t AS (SELECT daromadar.db_now_ms() AS ms) \
     INSERT INTO daromadar._migrations (version, name, checksum, applied_at_ms, execution_ms, binary_version) \
     SELECT $1, $2, $3, t.ms, GREATEST(t.ms - $4, 0), $5 FROM t";

/// `binary_version`: this crate's version as stamped by the release build (spec 00 §4.1).
const BINARY_VERSION: &str = env!("CARGO_PKG_VERSION");

/// Creates or upgrades schema `daromadar` (spec 13 §3.3 steps 1–5), on one dedicated connection of the owner pool.
///
/// # Errors
///
/// See [`plan`]; [`MigrateError::Sql`] when a statement fails (the failing migration is rolled back and the pass
/// stops; earlier migrations stay committed); [`MigrateError::Unavailable`] when the server cannot be reached.
pub async fn migrate(owner: &PgPool) -> Result<MigrationReport, MigrateError> {
    migrate_list(owner, MIGRATIONS).await
}

/// [`migrate`] with an explicit migration list, numbered `1..=n`, so tests can simulate older, newer or altered
/// binaries. Test code only: it records foreign files in `daromadar._migrations`, so it exists only under feature
/// `test-util` (spec 00 §3.4, kept out of shipped builds by R8), which the integration tier builds with.
///
/// # Errors
///
/// As [`migrate`].
#[cfg(any(test, feature = "test-util"))]
#[doc(hidden)]
pub async fn migrate_with(
    owner: &PgPool,
    migrations: &[Migration],
) -> Result<MigrationReport, MigrateError> {
    migrate_list(owner, migrations).await
}

/// The pass of [`migrate`] over `migrations`.
async fn migrate_list(
    owner: &PgPool,
    migrations: &[Migration],
) -> Result<MigrationReport, MigrateError> {
    let mut conn = owner
        .acquire()
        .await
        .map_err(|_| MigrateError::Unavailable)?;
    // The session lock must never go back into the pool: if this future is dropped while it holds the lock (or waits
    // for it), the connection is closed and the server releases the lock with the session.
    conn.close_on_drop();
    sqlx::query(LOCK_SQL)
        .execute(&mut *conn)
        .await
        .map_err(|e| sql_err(0, &e))?;
    let result = locked_pass(&mut conn, migrations).await;
    if sqlx::query(UNLOCK_SQL).execute(&mut *conn).await.is_err() {
        let _ = conn.detach().close().await;
    }
    result
}

async fn locked_pass(
    conn: &mut PoolConnection<Postgres>,
    migrations: &[Migration],
) -> Result<MigrationReport, MigrateError> {
    for stmt in [BOOTSTRAP_SCHEMA, BOOTSTRAP_TABLE] {
        sqlx::query(stmt)
            .execute(&mut **conn)
            .await
            .map_err(|e| sql_err(0, &e))?;
    }
    let rows = sqlx::query("SELECT version, checksum FROM daromadar._migrations ORDER BY version")
        .fetch_all(&mut **conn)
        .await
        .map_err(|e| sql_err(0, &e))?;
    let mut applied = Vec::with_capacity(rows.len());
    for r in &rows {
        let v: i32 = r.try_get("version").map_err(|e| sql_err(0, &e))?;
        let c: Vec<u8> = r.try_get("checksum").map_err(|e| sql_err(0, &e))?;
        applied.push((v, c));
    }
    let todo = plan(&applied, migrations)?;
    let mut report = MigrationReport {
        applied: Vec::new(),
        already: applied.iter().map(|(v, _)| *v).collect(),
    };
    report.already.sort_unstable();
    for i in todo {
        let m = &migrations[i];
        if m.no_transaction {
            apply_outside_transaction(conn, m).await?;
        } else {
            apply_in_transaction(conn, m).await?;
        }
        report.applied.push(m.version);
    }
    Ok(report)
}

/// `BEGIN` → the file → its `_migrations` row → `COMMIT`; a failure rolls the file back.
async fn apply_in_transaction(
    conn: &mut PoolConnection<Postgres>,
    m: &Migration,
) -> Result<(), MigrateError> {
    let v = m.version;
    let mut tx = conn.begin().await.map_err(|e| sql_err(v, &e))?;
    let started: i64 = sqlx::query_scalar(NOW_INLINE_SQL)
        .fetch_one(&mut *tx)
        .await
        .map_err(|e| sql_err(v, &e))?;
    sqlx::raw_sql(sqlx::AssertSqlSafe(m.sql))
        .execute(&mut *tx)
        .await
        .map_err(|e| sql_err(v, &e))?;
    record(&mut *tx, m, started).await?;
    tx.commit().await.map_err(|e| sql_err(v, &e))
}

/// A `no-transaction` file runs as one simple-query script outside an explicit transaction; PostgreSQL still runs a
/// script of several statements as one implicit transaction, so such a file holds the one statement that needs it
/// (for example `CREATE INDEX CONCURRENTLY`). Its row is written after it.
async fn apply_outside_transaction(
    conn: &mut PoolConnection<Postgres>,
    m: &Migration,
) -> Result<(), MigrateError> {
    let v = m.version;
    let started: i64 = sqlx::query_scalar(NOW_INLINE_SQL)
        .fetch_one(&mut **conn)
        .await
        .map_err(|e| sql_err(v, &e))?;
    sqlx::raw_sql(sqlx::AssertSqlSafe(m.sql))
        .execute(&mut **conn)
        .await
        .map_err(|e| sql_err(v, &e))?;
    record(&mut **conn, m, started).await
}

async fn record<'c, E>(executor: E, m: &Migration, started: i64) -> Result<(), MigrateError>
where
    E: sqlx::PgExecutor<'c>,
{
    let sql = if m.version == 1 {
        RECORD_FIRST_SQL
    } else {
        RECORD_SQL
    };
    sqlx::query(sql)
        .bind(m.version)
        .bind(m.name)
        .bind(m.checksum().to_vec())
        .bind(started)
        .bind(BINARY_VERSION)
        .execute(executor)
        .await
        .map(|_| ())
        .map_err(|e| sql_err(m.version, &e))
}

/// The schema version as the app role sees it (`SELECT` on `daromadar._migrations`, granted by `grants.sql`); 0 when
/// the table is absent (spec 13 §3.4 start-up check).
///
/// # Errors
///
/// [`MigrateError::Sql`] when a statement fails (for example `42501` before the first grant pass gave the role
/// `USAGE` on the schema); [`MigrateError::Unavailable`] when the server cannot be reached.
pub async fn check_schema(app: &PgPool) -> Result<SchemaVersion, MigrateError> {
    let present: bool =
        sqlx::query_scalar("SELECT to_regclass('daromadar._migrations') IS NOT NULL")
            .fetch_one(app)
            .await
            .map_err(|e| sql_err(0, &e))?;
    let db_version = if present {
        sqlx::query_scalar::<_, Option<i32>>("SELECT max(version) FROM daromadar._migrations")
            .fetch_one(app)
            .await
            .map_err(|e| sql_err(0, &e))?
            .unwrap_or(0)
    } else {
        0
    };
    Ok(SchemaVersion {
        db_version,
        expected: EXPECTED_VERSION,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const A: Migration = Migration::embedded(1, "a", "SELECT 1");
    const B: Migration = Migration::embedded(2, "b", "SELECT 2");

    fn row(m: &Migration) -> (i32, Vec<u8>) {
        (m.version, m.checksum().to_vec())
    }

    fn crate_dir() -> std::path::PathBuf {
        std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
    }

    #[test]
    fn file_names_parse() {
        assert_eq!(parse_file_name("0001_tenancy.sql"), Some((1, "tenancy")));
        assert_eq!(
            parse_file_name("0042_call_ledger_2.sql"),
            Some((42, "call_ledger_2"))
        );
        assert_eq!(parse_file_name("0000_x.sql"), Some((0, "x")));
        for bad in [
            "001_x.sql",
            "00001_x.sql",
            "0001-x.sql",
            "0001_.sql",
            "0001_X.sql",
            "0001_x-y.sql",
            "0001_x.SQL",
            "0001_x.sql.bak",
            "abcd_x.sql",
            "0001x.sql",
            "",
        ] {
            assert_eq!(parse_file_name(bad), None, "{bad}");
        }
    }

    /// The `migrations/` directory holds exactly the embedded files, under their versions and names.
    #[test]
    fn embedded_list_matches_the_directory() {
        let mut files: Vec<String> = std::fs::read_dir(crate_dir().join("migrations"))
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .collect();
        files.sort();
        assert_eq!(files.len(), MIGRATIONS.len());
        for (file, m) in files.iter().zip(MIGRATIONS) {
            assert_eq!(parse_file_name(file), Some((m.version, m.name)), "{file}");
            let text = std::fs::read_to_string(crate_dir().join("migrations").join(file)).unwrap();
            assert_eq!(text, m.sql, "{file}");
            assert!(
                !m.no_transaction,
                "{file}: no migration of v1 runs outside a transaction"
            );
        }
        assert_eq!(MIGRATIONS.last().map(|m| m.version), Some(EXPECTED_VERSION));
        assert_eq!(plan(&[], MIGRATIONS), Ok((0..MIGRATIONS.len()).collect()));
    }

    /// Spec 13 §6 reproduces each file in full; the files are those blocks byte for byte.
    #[test]
    fn migrations_are_spec_13_verbatim() {
        let spec =
            std::fs::read_to_string(crate_dir().join("../../specs/13-CONTROL-PLANE-SCHEMA.md"))
                .unwrap();
        let mut found = 0;
        let mut lines = spec.lines();
        while let Some(line) = lines.next() {
            let Some(file) = line
                .strip_prefix("### 6.")
                .and_then(|l| l.split_once(" `"))
                .and_then(|(_, f)| f.strip_suffix('`'))
            else {
                continue;
            };
            assert_eq!(lines.next(), Some(""), "{file}");
            assert_eq!(lines.next(), Some("```sql"), "{file}");
            let mut block = String::new();
            for l in lines.by_ref() {
                if l == "```" {
                    break;
                }
                block.push_str(l);
                block.push('\n');
            }
            let m = MIGRATIONS
                .iter()
                .find(|m| parse_file_name(file).is_some_and(|(v, _)| v == m.version))
                .unwrap_or_else(|| panic!("{file} is not embedded"));
            assert_eq!(m.sql, block, "{file} differs from spec 13");
            found += 1;
        }
        assert_eq!(found, MIGRATIONS.len());
    }

    #[test]
    fn migrations_grant_nothing() {
        for m in MIGRATIONS {
            for line in m.sql.lines() {
                let upper = line.trim_start().to_ascii_uppercase();
                assert!(
                    !upper.starts_with("GRANT ") && !upper.starts_with("REVOKE "),
                    "{}: {line}",
                    m.name
                );
                assert!(!upper.contains("SECURITY DEFINER"), "{}: {line}", m.name);
            }
        }
    }

    #[test]
    fn checksum_reads_crlf_as_lf() {
        assert_eq!(checksum("a\r\nb\r\n"), checksum("a\nb\n"));
        assert_eq!(checksum("a\nb"), canon::sha256(b"a\nb"));
        assert_ne!(checksum("a\rb"), checksum("a\nb"));
        assert_ne!(checksum("a\r\nb"), checksum("a\r\r\nb"));
        assert_eq!(A.checksum(), canon::sha256(b"SELECT 1"));
        let crlf = Migration::embedded(1, "a", "SELECT 1\r\n");
        assert_eq!(
            crlf.checksum(),
            Migration::embedded(1, "a", "SELECT 1\n").checksum()
        );
    }

    #[test]
    fn no_transaction_header_is_the_exact_first_line() {
        for yes in [
            "-- daromadar:no-transaction",
            "-- daromadar:no-transaction\nCREATE INDEX CONCURRENTLY x ON t (c)",
            "-- daromadar:no-transaction\r\nSELECT 1",
        ] {
            assert!(has_no_transaction_header(yes), "{yes:?}");
            assert!(Migration::embedded(1, "x", yes).no_transaction);
        }
        for no in [
            "",
            "-- daromadar:no-transactio",
            "-- daromadar:no-transaction-later\n",
            "-- daromadar:no-transaction \n",
            "-- daromadar:no-transaction\rSELECT 1",
            " -- daromadar:no-transaction\n",
            "SELECT 1;\n-- daromadar:no-transaction\n",
            "-- DAROMADAR:NO-TRANSACTION\n",
        ] {
            assert!(!has_no_transaction_header(no), "{no:?}");
        }
    }

    #[test]
    fn plan_fresh_and_partial() {
        assert_eq!(plan(&[], &[A, B]), Ok(vec![0, 1]));
        assert_eq!(plan(&[row(&A)], &[A, B]), Ok(vec![1]));
        assert_eq!(plan(&[row(&B), row(&A)], &[A, B]), Ok(vec![]));
        assert_eq!(plan(&[], &[]), Ok(vec![]));
    }

    #[test]
    fn plan_refusals() {
        assert_eq!(
            plan(&[row(&A), row(&B)], &[A]),
            Err(MigrateError::DatabaseAhead { db: 2, binary: 1 })
        );
        assert_eq!(
            plan(&[(1, vec![0; 32])], &[A, B]),
            Err(MigrateError::ChecksumMismatch { version: 1 })
        );
        assert_eq!(
            plan(&[row(&B)], &[A, B]),
            Err(MigrateError::Gap { missing: 1 })
        );
    }

    /// Embedded versions start at 1 and are contiguous (spec 13 §3.1).
    #[test]
    fn embedded_numbering_must_be_contiguous() {
        let c = Migration::embedded(3, "c", "SELECT 3");
        assert_eq!(plan(&[], &[A, c]), Err(MigrateError::Gap { missing: 2 }));
        assert_eq!(plan(&[], &[B]), Err(MigrateError::Gap { missing: 1 }));
        assert_eq!(plan(&[], &[B, A]), Err(MigrateError::Gap { missing: 1 }));
        let zero = Migration::embedded(0, "z", "SELECT 0");
        assert_eq!(plan(&[], &[zero, A]), Err(MigrateError::Gap { missing: 1 }));
    }

    #[test]
    fn require_current_compares_with_the_binary() {
        let v = |db_version| SchemaVersion {
            db_version,
            expected: EXPECTED_VERSION,
        };
        assert_eq!(v(9).require_current(), Ok(()));
        assert_eq!(
            v(8).require_current(),
            Err(MigrateError::DatabaseBehind { db: 8, binary: 9 })
        );
        assert_eq!(
            v(0).require_current(),
            Err(MigrateError::DatabaseBehind { db: 0, binary: 9 })
        );
        assert_eq!(
            v(10).require_current(),
            Err(MigrateError::DatabaseAhead { db: 10, binary: 9 })
        );
    }

    #[test]
    fn bootstrap_table_is_spec_13_verbatim() {
        let spec =
            std::fs::read_to_string(crate_dir().join("../../specs/13-CONTROL-PLANE-SCHEMA.md"))
                .unwrap();
        let start = spec
            .find("CREATE TABLE IF NOT EXISTS daromadar._migrations (")
            .unwrap();
        let end = start + spec[start..].find(");").unwrap();
        assert_eq!(BOOTSTRAP_TABLE, &spec[start..=end]);
        assert!(spec.contains(&format!("{BOOTSTRAP_SCHEMA};")));
    }
}
