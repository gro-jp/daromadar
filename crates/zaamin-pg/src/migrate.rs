//! Migrations of schema `zaamin` with its own `zaamin._migrations` table (spec 01 §10.1).
//!
//! The runner is zaamin's own (spec 00 §11.5): embedded files in order, SHA-256 checksums, a per-schema advisory
//! lock `hashtextextended('zaamin._migrations', 0)` (spec 13 §3.4) held on one dedicated connection for the pass;
//! that connection is closed when the pass ends or its future is dropped, never returned to the pool.
//! The migrations contain no `GRANT`/`REVOKE`; the host applies spec 13 §4.3's generic rule afterwards.

use sqlx::pool::PoolConnection;
use sqlx::{Connection, PgPool, Postgres, Row};
use zaamin_core::canon;

use crate::error::sqlstate;

/// One embedded migration file `migrations/NNNN_<name>.sql`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Migration {
    /// `NNNN`.
    pub version: i32,
    /// `<name>`.
    pub name: &'static str,
    /// File contents.
    pub sql: &'static str,
}

impl Migration {
    /// SHA-256 of the file contents, stored as `checksum`.
    #[must_use]
    pub fn checksum(&self) -> [u8; 32] {
        canon::sha256(self.sql.as_bytes())
    }
}

/// Every embedded migration, in order.
pub static MIGRATIONS: &[Migration] = &[Migration {
    version: 1,
    name: "init",
    sql: include_str!("../migrations/0001_init.sql"),
}];

/// Highest embedded migration.
pub const EXPECTED_VERSION: i32 = 1;

/// What a [`migrate`] pass did.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct MigrationReport {
    /// Versions applied by this pass.
    pub applied: Vec<i32>,
    /// Versions that were already applied.
    pub already: Vec<i32>,
}

/// The schema version found by [`check_schema`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SchemaStatus {
    /// `max(version)` of `zaamin._migrations`, 0 when the schema or table is absent.
    pub db_version: i32,
    /// [`EXPECTED_VERSION`].
    pub expected: i32,
}

/// Why a migration pass or schema check failed. Nothing is applied after any of these.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum MigrateError {
    /// An applied migration's recorded checksum differs from the embedded file.
    #[error("migration {version} checksum differs from the applied one")]
    ChecksumMismatch {
        /// The migration.
        version: i32,
    },
    /// The database has a migration this binary does not know.
    #[error("database schema {db} is newer than this binary ({binary})")]
    DatabaseAhead {
        /// Highest applied version.
        db: i32,
        /// [`EXPECTED_VERSION`].
        binary: i32,
    },
    /// The applied versions are not `1..=n`.
    #[error("applied migrations are not contiguous: missing {missing}")]
    Gap {
        /// The first missing version.
        missing: i32,
    },
    /// A statement failed (version 0: the bootstrap, the lock or the read of applied rows).
    #[error("migration {version} failed: SQLSTATE {sqlstate}")]
    Sql {
        /// The migration being applied.
        version: i32,
        /// The server's SQLSTATE.
        sqlstate: String,
    },
    /// The database could not be reached.
    #[error("database unavailable")]
    Unavailable,
}

fn sql_err(version: i32, e: &sqlx::Error) -> MigrateError {
    match sqlstate(e) {
        Some(sqlstate) => MigrateError::Sql { version, sqlstate },
        None => MigrateError::Unavailable,
    }
}

const LOCK_SQL: &str = "SELECT pg_advisory_lock(hashtextextended('zaamin._migrations', 0))";
const UNLOCK_SQL: &str = "SELECT pg_advisory_unlock(hashtextextended('zaamin._migrations', 0))";
const BOOTSTRAP_SCHEMA: &str = "CREATE SCHEMA IF NOT EXISTS zaamin";
const BOOTSTRAP_TABLE: &str = "CREATE TABLE IF NOT EXISTS zaamin._migrations (\n  version INTEGER PRIMARY KEY, \
     name TEXT NOT NULL, checksum BYTEA NOT NULL, applied_at_ms BIGINT NOT NULL)";

/// Checks the applied rows `(version, checksum)` against `embedded` and returns the indices of `embedded` still to
/// apply, in order (step 3 of spec 01 §10.1).
pub fn plan(
    applied: &[(i32, Vec<u8>)],
    embedded: &[Migration],
) -> Result<Vec<usize>, MigrateError> {
    let binary = embedded.last().map_or(0, |m| m.version);
    let mut versions: Vec<i32> = applied.iter().map(|(v, _)| *v).collect();
    versions.sort_unstable();
    if let Some(&db) = versions.last()
        && db > binary
    {
        return Err(MigrateError::DatabaseAhead { db, binary });
    }
    for (version, checksum) in applied {
        if let Some(m) = embedded.iter().find(|m| m.version == *version)
            && m.checksum().as_slice() != checksum.as_slice()
        {
            return Err(MigrateError::ChecksumMismatch { version: *version });
        }
    }
    for (i, v) in versions.iter().enumerate() {
        let want = i32::try_from(i).map_or(i32::MAX, |i| i.saturating_add(1));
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

/// Creates or upgrades schema `zaamin` (spec 01 §10.1 steps 1–5), on one connection of the owner pool.
pub async fn migrate(owner: &PgPool) -> Result<MigrationReport, MigrateError> {
    migrate_with(owner, MIGRATIONS).await
}

/// [`migrate`] with an explicit migration list (tests use it to simulate newer or altered files).
pub async fn migrate_with(
    owner: &PgPool,
    migrations: &[Migration],
) -> Result<MigrationReport, MigrateError> {
    let mut conn = owner
        .acquire()
        .await
        .map_err(|_| MigrateError::Unavailable)?;
    // The session lock below must never go back into the pool: if this future is dropped while it holds the lock
    // (or waits for it), the connection is closed and the server releases the lock with the session (codex M1
    // review Part 1 #12). A pass is rare, so closing the connection after a normal pass costs nothing.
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
    let rows = sqlx::query("SELECT version, checksum FROM zaamin._migrations ORDER BY version")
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
        let mut tx = conn.begin().await.map_err(|e| sql_err(m.version, &e))?;
        sqlx::raw_sql(sqlx::AssertSqlSafe(m.sql))
            .execute(&mut *tx)
            .await
            .map_err(|e| sql_err(m.version, &e))?;
        sqlx::query(
            "INSERT INTO zaamin._migrations (version, name, checksum, applied_at_ms) \
             VALUES ($1, $2, $3, zaamin.now_ms())",
        )
        .bind(m.version)
        .bind(m.name)
        .bind(m.checksum().to_vec())
        .execute(&mut *tx)
        .await
        .map_err(|e| sql_err(m.version, &e))?;
        tx.commit().await.map_err(|e| sql_err(m.version, &e))?;
        report.applied.push(m.version);
    }
    Ok(report)
}

/// The schema version as seen by the app role (`SELECT` on `zaamin._migrations`); 0 if the table is absent.
pub async fn check_schema(app: &PgPool) -> Result<SchemaStatus, MigrateError> {
    let present: bool = sqlx::query_scalar("SELECT to_regclass('zaamin._migrations') IS NOT NULL")
        .fetch_one(app)
        .await
        .map_err(|e| sql_err(0, &e))?;
    let db_version = if present {
        sqlx::query_scalar::<_, Option<i32>>("SELECT max(version) FROM zaamin._migrations")
            .fetch_one(app)
            .await
            .map_err(|e| sql_err(0, &e))?
            .unwrap_or(0)
    } else {
        0
    };
    Ok(SchemaStatus {
        db_version,
        expected: EXPECTED_VERSION,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const A: Migration = Migration {
        version: 1,
        name: "a",
        sql: "SELECT 1",
    };
    const B: Migration = Migration {
        version: 2,
        name: "b",
        sql: "SELECT 2",
    };

    fn row(m: &Migration) -> (i32, Vec<u8>) {
        (m.version, m.checksum().to_vec())
    }

    #[test]
    fn embedded_list_is_consistent() {
        assert_eq!(MIGRATIONS.last().map(|m| m.version), Some(EXPECTED_VERSION));
        for (i, m) in MIGRATIONS.iter().enumerate() {
            assert_eq!(usize::try_from(m.version).unwrap(), i + 1);
            for banned in ["GRANT", "REVOKE", "SECURITY DEFINER"] {
                assert!(!m.sql.to_uppercase().contains(banned), "{banned}");
            }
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

    #[test]
    fn error_messages() {
        assert_eq!(
            MigrateError::Sql {
                version: 1,
                sqlstate: "42P07".into()
            }
            .to_string(),
            "migration 1 failed: SQLSTATE 42P07"
        );
        assert_eq!(
            sql_err(3, &sqlx::Error::PoolTimedOut),
            MigrateError::Unavailable
        );
        assert_eq!(
            MigrateError::DatabaseAhead { db: 2, binary: 1 }.to_string(),
            "database schema 2 is newer than this binary (1)"
        );
    }
}
