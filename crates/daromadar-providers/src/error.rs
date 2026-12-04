//! Errors of [`ProviderStateStore`](crate::state::ProviderStateStore) and of the string enums of this
//! crate.
//!
//! Messages never carry row data or vendor output (spec 00 §11.3): a store failure is named by its
//! SQLSTATE only.

use daromadar_types::{ErrorKind, HasErrorKind};

/// SQLSTATE of a `CHECK` constraint violation. The PostgreSQL store reports it as [`StoreError::Backend`];
/// [`MemProviderStateStore`](crate::state::MemProviderStateStore) reports the same code for the same rule.
pub const CHECK_VIOLATION: &str = "23514";
/// SQLSTATE of a foreign key violation (a status row for a provider without a profile row).
pub const FOREIGN_KEY_VIOLATION: &str = "23503";

/// Error of [`ProviderStateStore`](crate::state::ProviderStateStore) (spec 05 §3.3).
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum StoreError {
    /// The database cannot be reached.
    #[error("database unavailable")]
    Unavailable,
    /// A stored row does not decode (for example an `init_baseline` that is not a known baseline).
    #[error("{entity} row of provider {provider} does not decode")]
    Corrupt {
        /// `provider_profiles` or `provider_status`.
        entity: &'static str,
        /// The provider the row belongs to.
        provider: String,
    },
    /// Any other backend failure, named by its SQLSTATE only (never bound values or row data).
    #[error("backend error SQLSTATE {sqlstate}")]
    Backend {
        /// The failing statement's SQLSTATE ([`CHECK_VIOLATION`], [`FOREIGN_KEY_VIOLATION`], …).
        sqlstate: String,
    },
}

impl StoreError {
    /// A [`StoreError::Backend`] with the given SQLSTATE.
    pub fn backend(sqlstate: &str) -> Self {
        StoreError::Backend {
            sqlstate: sqlstate.to_owned(),
        }
    }
}

impl HasErrorKind for StoreError {
    fn kind(&self) -> ErrorKind {
        match self {
            StoreError::Unavailable => ErrorKind::Unavailable,
            StoreError::Corrupt { .. } | StoreError::Backend { .. } => ErrorKind::Internal,
        }
    }
}

/// A string that names no variant of one of this crate's string enums. The message never echoes the
/// rejected input.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("unknown {type_name} value")]
pub struct ParseEnumError {
    type_name: &'static str,
    expected: &'static [&'static str],
}

impl ParseEnumError {
    pub(crate) const fn new(type_name: &'static str, expected: &'static [&'static str]) -> Self {
        Self {
            type_name,
            expected,
        }
    }

    /// The Rust type name of the enum that failed to parse.
    pub const fn type_name(&self) -> &'static str {
        self.type_name
    }

    /// The strings the enum accepts.
    pub const fn expected(&self) -> &'static [&'static str] {
        self.expected
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn kinds_and_messages_carry_no_row_data() {
        assert_eq!(StoreError::Unavailable.kind(), ErrorKind::Unavailable);
        let fk = StoreError::backend(FOREIGN_KEY_VIOLATION);
        assert_eq!(fk.kind(), ErrorKind::Internal);
        assert_eq!(fk.to_string(), "backend error SQLSTATE 23503");
        let corrupt = StoreError::Corrupt {
            entity: "provider_profiles",
            provider: "claude".into(),
        };
        assert_eq!(corrupt.kind(), ErrorKind::Internal);
        assert_eq!(
            corrupt.to_string(),
            "provider_profiles row of provider claude does not decode"
        );
        let e = ParseEnumError::new("AuthMode", &["subscription"]);
        assert_eq!(e.to_string(), "unknown AuthMode value");
        assert_eq!(
            (e.type_name(), e.expected()),
            ("AuthMode", &["subscription"][..])
        );
    }
}
