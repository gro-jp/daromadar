//! [`MigrateError`] (spec 13 §3.3) and the mapping of sqlx errors onto it.
//!
//! Messages carry a version number and a SQLSTATE only, never SQL text, bound values, a URL or a password: the
//! server's own message can quote row data or, for the bootstrap, a password literal (spec 14 INV-02, INV-19).

/// Why a migration pass, a grant pass, the bootstrap or a schema check failed. Nothing is applied after any of
/// these (a migration that failed is rolled back; earlier ones stay committed, spec 13 §3.3 step 4).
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
        /// The highest embedded version ([`crate::EXPECTED_VERSION`]).
        binary: i32,
    },
    /// The database lacks migrations this binary has ([`crate::SchemaVersion::require_current`]).
    #[error(
        "database schema {db} is older than this binary ({binary}); run `daromadar db migrate`"
    )]
    DatabaseBehind {
        /// Highest applied version.
        db: i32,
        /// The highest embedded version ([`crate::EXPECTED_VERSION`]).
        binary: i32,
    },
    /// The applied versions (or an embedded list) are not `1..=n`.
    #[error("applied migrations are not contiguous: missing {missing}")]
    Gap {
        /// The first missing version.
        missing: i32,
    },
    /// A statement failed with this SQLSTATE. Version 0 is everything outside a numbered migration: the lock, the
    /// `_migrations` bootstrap, the read of applied rows, the grant passes and the bootstrap. A name that fails
    /// validation before it is substituted is reported here too, without touching the database: `42602`
    /// (invalid_name) for a role or database name, `3F000` (invalid_schema_name) for an engine schema.
    #[error("migration {version} failed: SQLSTATE {sqlstate}")]
    Sql {
        /// The migration being applied, or 0.
        version: i32,
        /// The SQLSTATE.
        sqlstate: String,
    },
    /// [`crate::OuterMigrationLock::acquire`] did not get the lock within 60 s.
    #[error("migration lock not acquired within 60 s")]
    LockTimeout,
    /// The database could not be reached, or the connection settings could not be used (an unparsable URL or
    /// `sslmode`, an unreadable password file).
    #[error("database unavailable")]
    Unavailable,
}

/// SQLSTATE `42602` (invalid_name): a role or database name that fails `^[a-z_][a-z0-9_]{0,62}$`.
pub(crate) const INVALID_NAME: &str = "42602";
/// SQLSTATE `3F000` (invalid_schema_name): a schema outside the four engine schemas.
pub(crate) const INVALID_SCHEMA_NAME: &str = "3F000";
/// SQLSTATE `42P04` (duplicate_database).
pub(crate) const DUPLICATE_DATABASE: &str = "42P04";
/// SQLSTATE `42710` (duplicate_object), raised by `CREATE ROLE` for an existing role.
pub(crate) const DUPLICATE_OBJECT: &str = "42710";

/// The SQLSTATE of a database error, if the error came from the server.
pub(crate) fn sqlstate(e: &sqlx::Error) -> Option<String> {
    e.as_database_error()
        .and_then(|d| d.code())
        .map(|c| c.into_owned())
}

/// A server error becomes [`MigrateError::Sql`] for `version`; any other error (connection, pool, I/O) is
/// [`MigrateError::Unavailable`].
pub(crate) fn sql_err(version: i32, e: &sqlx::Error) -> MigrateError {
    match sqlstate(e) {
        Some(sqlstate) => MigrateError::Sql { version, sqlstate },
        None => MigrateError::Unavailable,
    }
}

/// A name that failed validation before substitution.
pub(crate) fn invalid(sqlstate: &str) -> MigrateError {
    MigrateError::Sql {
        version: 0,
        sqlstate: sqlstate.to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn messages_carry_numbers_and_sqlstates_only() {
        assert_eq!(
            MigrateError::Sql {
                version: 3,
                sqlstate: "42P07".into()
            }
            .to_string(),
            "migration 3 failed: SQLSTATE 42P07"
        );
        assert_eq!(
            MigrateError::DatabaseBehind { db: 8, binary: 9 }.to_string(),
            "database schema 8 is older than this binary (9); run `daromadar db migrate`"
        );
        assert_eq!(
            MigrateError::DatabaseAhead { db: 10, binary: 9 }.to_string(),
            "database schema 10 is newer than this binary (9)"
        );
        assert_eq!(
            MigrateError::ChecksumMismatch { version: 2 }.to_string(),
            "migration 2 checksum differs from the applied one"
        );
        assert_eq!(
            MigrateError::Gap { missing: 4 }.to_string(),
            "applied migrations are not contiguous: missing 4"
        );
        assert_eq!(
            MigrateError::LockTimeout.to_string(),
            "migration lock not acquired within 60 s"
        );
        assert_eq!(
            MigrateError::Unavailable.to_string(),
            "database unavailable"
        );
    }

    #[test]
    fn non_server_errors_are_unavailable() {
        assert_eq!(
            sql_err(1, &sqlx::Error::PoolTimedOut),
            MigrateError::Unavailable
        );
        assert_eq!(
            sql_err(0, &sqlx::Error::PoolClosed),
            MigrateError::Unavailable
        );
        assert_eq!(sqlstate(&sqlx::Error::RowNotFound), None);
        assert_eq!(
            invalid(INVALID_NAME),
            MigrateError::Sql {
                version: 0,
                sqlstate: "42602".into()
            }
        );
    }
}
