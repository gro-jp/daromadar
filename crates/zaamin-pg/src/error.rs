//! Mapping of sqlx errors to [`ZaaminError`] and the retry rule of spec 01 §10.2.
//!
//! Messages carry the operation name and the SQLSTATE only, never bound values or the server's message text (which
//! can quote row data, for example in a unique-violation detail).

use zaamin_core::{StoreError, ZaaminError};

/// SQLSTATE `40P01` (deadlock detected).
pub(crate) const DEADLOCK: &str = "40P01";
/// SQLSTATE `40001` (serialization failure).
pub(crate) const SERIALIZATION: &str = "40001";

/// Attempts after the first one for deadlocks, serialization failures and lock-order restarts (spec 01 §10.2).
pub(crate) const MAX_RETRIES: u32 = 5;

/// Backoff before retry `attempt` (0-based): 10, 20, 40, 80, 160 ms.
pub(crate) fn backoff_ms(attempt: u32) -> u64 {
    10u64 << attempt.min(4)
}

/// An error inside one transaction attempt.
#[derive(Debug)]
pub(crate) enum TxError {
    /// A statement failed.
    Db(sqlx::Error),
    /// A domain outcome that aborts the transaction (fence failure, conflict, …).
    Zaamin(ZaaminError),
    /// Rows read without locks changed before they were locked (spec 01 §10.2): run the transaction again.
    Restart,
}

impl From<sqlx::Error> for TxError {
    fn from(e: sqlx::Error) -> Self {
        Self::Db(e)
    }
}

impl From<ZaaminError> for TxError {
    fn from(e: ZaaminError) -> Self {
        Self::Zaamin(e)
    }
}

impl TxError {
    /// True when the transaction may simply be run again (deadlock, serialization failure, restart).
    pub(crate) fn is_retryable(&self) -> bool {
        match self {
            Self::Db(e) => sqlstate(e).is_some_and(|c| c == DEADLOCK || c == SERIALIZATION),
            Self::Restart => true,
            Self::Zaamin(_) => false,
        }
    }

    /// The error reported to the caller after the last attempt.
    pub(crate) fn into_zaamin(self, op: &'static str) -> ZaaminError {
        match self {
            Self::Db(e) => db_error(op, &e),
            Self::Zaamin(e) => e,
            Self::Restart => ZaaminError::Store(StoreError {
                transient: true,
                message: format!("{op}: rows kept changing while being locked"),
            }),
        }
    }
}

/// The SQLSTATE of a database error, if the error came from the server.
pub(crate) fn sqlstate(e: &sqlx::Error) -> Option<String> {
    e.as_database_error()
        .and_then(|d| d.code())
        .map(|c| c.into_owned())
}

/// True for SQLSTATEs after which a retry may succeed: connection exceptions (`08`), transaction rollbacks (`40`),
/// insufficient resources (`53`), operator intervention (`57`, admin/crash shutdown, query cancel) and lock not
/// available (`55P03`).
pub(crate) fn transient_sqlstate(code: &str) -> bool {
    code.starts_with("08")
        || code.starts_with("40")
        || code.starts_with("53")
        || code.starts_with("57")
        || code == "55P03"
}

/// SQLSTATE `22P05` (untranslatable character: `\u0000` in `JSONB`).
pub(crate) const UNTRANSLATABLE_CHARACTER: &str = "22P05";
/// SQLSTATE `22021` (character not in repertoire: a NUL byte in `TEXT`).
pub(crate) const CHARACTER_NOT_IN_REPERTOIRE: &str = "22021";

/// Maps a sqlx error of operation `op` to `ZaaminError::Store` without any bound value in the message. A NUL
/// character the server refused is [`ZaaminError::NulCharacter`] (a deterministic refusal, as on every store):
/// zaamin-core rejects such values before they reach a statement, so this only backs up a value it missed.
pub(crate) fn db_error(op: &'static str, e: &sqlx::Error) -> ZaaminError {
    if sqlstate(e)
        .is_some_and(|c| c == UNTRANSLATABLE_CHARACTER || c == CHARACTER_NOT_IN_REPERTOIRE)
    {
        return ZaaminError::NulCharacter { what: op };
    }
    let (transient, detail) = classify(e);
    ZaaminError::Store(StoreError {
        transient,
        message: format!("{op}: {detail}"),
    })
}

/// The error of a failed `COMMIT`: the outcome is unknown, so the caller must not assume either result (spec 01 §8).
pub(crate) fn commit_error(op: &'static str, e: &sqlx::Error) -> ZaaminError {
    let (_, detail) = classify(e);
    ZaaminError::Store(StoreError {
        transient: true,
        message: format!("{op}: commit outcome unknown: {detail}"),
    })
}

/// (transient, short description) of a sqlx error.
fn classify(e: &sqlx::Error) -> (bool, String) {
    if let Some(code) = sqlstate(e) {
        return (transient_sqlstate(&code), format!("sqlstate {code}"));
    }
    match e {
        sqlx::Error::Io(_) => (true, "i/o error".to_owned()),
        sqlx::Error::Tls(_) => (true, "tls error".to_owned()),
        sqlx::Error::PoolTimedOut => (true, "pool timed out".to_owned()),
        sqlx::Error::PoolClosed => (true, "pool closed".to_owned()),
        sqlx::Error::WorkerCrashed => (true, "connection worker crashed".to_owned()),
        sqlx::Error::Protocol(_) => (true, "protocol error".to_owned()),
        sqlx::Error::RowNotFound => (false, "row not found".to_owned()),
        sqlx::Error::ColumnNotFound(_) | sqlx::Error::ColumnIndexOutOfBounds { .. } => {
            (false, "column missing".to_owned())
        }
        sqlx::Error::ColumnDecode { .. } | sqlx::Error::Decode(_) => {
            (false, "decode error".to_owned())
        }
        sqlx::Error::Encode(_) => (false, "encode error".to_owned()),
        sqlx::Error::Configuration(_) => (false, "configuration error".to_owned()),
        _ => (false, "database error".to_owned()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn backoff_schedule() {
        let v: Vec<u64> = (0..MAX_RETRIES).map(backoff_ms).collect();
        assert_eq!(v, [10, 20, 40, 80, 160]);
        assert_eq!(backoff_ms(9), 160);
    }

    #[test]
    fn transient_codes() {
        for c in [
            "08006", "40P01", "40001", "53300", "57P01", "57014", "55P03",
        ] {
            assert!(transient_sqlstate(c), "{c}");
        }
        for c in ["23505", "42501", "22001", "P0001"] {
            assert!(!transient_sqlstate(c), "{c}");
        }
    }

    #[test]
    fn mapping_without_values() {
        let e = db_error("claim", &sqlx::Error::PoolTimedOut);
        assert_eq!(
            e,
            ZaaminError::Store(StoreError {
                transient: true,
                message: "claim: pool timed out".into()
            })
        );
        assert!(!db_error("x", &sqlx::Error::RowNotFound).is_transient());
        assert!(db_error("x", &sqlx::Error::Protocol("p".into())).is_transient());
        assert!(!db_error("x", &sqlx::Error::Configuration("c".into())).is_transient());
        assert!(commit_error("x", &sqlx::Error::RowNotFound).is_transient());
        let io = sqlx::Error::Io(std::io::Error::other("secret-ish"));
        let ZaaminError::Store(s) = db_error("op", &io) else {
            panic!("store error expected")
        };
        assert!(!s.message.contains("secret"));
    }

    /// A server error with a SQLSTATE, as the driver reports it.
    #[derive(Debug)]
    struct FakeDbError(&'static str);

    impl std::fmt::Display for FakeDbError {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            write!(f, "server text that may quote row data")
        }
    }

    impl std::error::Error for FakeDbError {}

    impl sqlx::error::DatabaseError for FakeDbError {
        fn message(&self) -> &str {
            "server text that may quote row data"
        }
        fn code(&self) -> Option<std::borrow::Cow<'_, str>> {
            Some(self.0.into())
        }
        fn as_error(&self) -> &(dyn std::error::Error + Send + Sync + 'static) {
            self
        }
        fn as_error_mut(&mut self) -> &mut (dyn std::error::Error + Send + Sync + 'static) {
            self
        }
        fn into_error(self: Box<Self>) -> Box<dyn std::error::Error + Send + Sync + 'static> {
            self
        }
        fn kind(&self) -> sqlx::error::ErrorKind {
            sqlx::error::ErrorKind::Other
        }
    }

    fn server(code: &'static str) -> sqlx::Error {
        sqlx::Error::Database(Box::new(FakeDbError(code)))
    }

    #[test]
    fn nul_refusals_are_domain_errors() {
        use sqlx::error::DatabaseError as _;
        let mut fake = FakeDbError(UNTRANSLATABLE_CHARACTER);
        assert_eq!(fake.message(), fake.to_string());
        assert_eq!(fake.kind(), sqlx::error::ErrorKind::Other);
        assert!(!fake.as_error().to_string().is_empty());
        assert!(!fake.as_error_mut().to_string().is_empty());
        assert!(!Box::new(fake).into_error().to_string().is_empty());
        for code in [UNTRANSLATABLE_CHARACTER, CHARACTER_NOT_IN_REPERTOIRE] {
            assert_eq!(
                db_error("complete", &server(code)),
                ZaaminError::NulCharacter { what: "complete" }
            );
        }
        assert_eq!(
            db_error("claim", &server(DEADLOCK)),
            ZaaminError::Store(StoreError {
                transient: true,
                message: "claim: sqlstate 40P01".into()
            })
        );
    }

    #[test]
    fn retry_classification() {
        assert!(TxError::Restart.is_retryable());
        assert!(!TxError::Zaamin(ZaaminError::LockNotHeld).is_retryable());
        assert!(!TxError::Db(sqlx::Error::RowNotFound).is_retryable());
        assert_eq!(
            TxError::Zaamin(ZaaminError::LockNotHeld).into_zaamin("x"),
            ZaaminError::LockNotHeld
        );
        assert!(TxError::Restart.into_zaamin("x").is_transient());
        assert!(
            !TxError::from(sqlx::Error::RowNotFound)
                .into_zaamin("x")
                .is_transient()
        );
        assert!(matches!(
            TxError::from(ZaaminError::LockReentry),
            TxError::Zaamin(ZaaminError::LockReentry)
        ));
    }
}
