//! Errors of the store traits (spec 07 §2) and of the string enums of this crate.
//!
//! Spec 13's `ControlStore` maps its own `StoreError` onto [`StoreError`]. Messages never carry row data:
//! a grant is named by its id only (spec 00 §11.3).

use daromadar_types::{ErrorKind, GrantId, HasErrorKind};

/// Error of [`GrantStore`](crate::grants::GrantStore), [`BudgetStore`](crate::budget::BudgetStore) and
/// [`PolicyVersionStore`](crate::versions::PolicyVersionStore) (spec 07 §2).
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum StoreError {
    /// The control MAC key is unavailable because the vault is sealed (spec 07 §9.5).
    #[error("control MAC key unavailable (vault sealed)")]
    KeyUnavailable,
    /// A grant row failed decoding or MAC verification; it is skipped and never used (spec 07 §9.5,
    /// §11.6). Reported on the store's warning channel, never returned by `candidates()`.
    #[error("grant {grant_id} failed decoding or MAC verification")]
    Corrupt {
        /// The skipped grant.
        grant_id: GrantId,
    },
    /// The named entity (`grant`, `run`, `budget_reservation`, …) does not exist.
    #[error("{entity} not found")]
    NotFound {
        /// What was looked up.
        entity: &'static str,
    },
    /// The database cannot be reached.
    #[error("database unavailable")]
    Unavailable,
    /// Any other backend failure, named by its SQLSTATE only (never bound values or row data).
    #[error("backend error SQLSTATE {sqlstate}")]
    Backend {
        /// The failing statement's SQLSTATE (`23514` for a `CHECK` or guard trigger).
        sqlstate: String,
    },
}

impl HasErrorKind for StoreError {
    fn kind(&self) -> ErrorKind {
        match self {
            StoreError::KeyUnavailable => ErrorKind::Sealed,
            StoreError::NotFound { .. } => ErrorKind::NotFound,
            StoreError::Unavailable => ErrorKind::Unavailable,
            StoreError::Corrupt { .. } | StoreError::Backend { .. } => ErrorKind::Internal,
        }
    }
}

/// Error of [`GrantStore::consume_once`](crate::grants::GrantStore::consume_once) (spec 07 §2).
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum ConsumeError {
    /// The grant cannot be consumed by this call: it was already consumed, it was made for another call,
    /// or it is not a once grant. Nothing was changed.
    #[error("grant {0} already consumed")]
    AlreadyConsumed(GrantId),
    /// The store failed; nothing was changed.
    #[error(transparent)]
    Store(#[from] StoreError),
}

impl HasErrorKind for ConsumeError {
    fn kind(&self) -> ErrorKind {
        match self {
            ConsumeError::AlreadyConsumed(_) => ErrorKind::Conflict,
            ConsumeError::Store(e) => e.kind(),
        }
    }
}

/// A string that names no variant of one of this crate's string enums.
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
    fn error_kinds() {
        let id = GrantId::from_uuid(uuid::Uuid::nil());
        assert_eq!(StoreError::KeyUnavailable.kind(), ErrorKind::Sealed);
        assert_eq!(
            StoreError::NotFound { entity: "grant" }.kind(),
            ErrorKind::NotFound
        );
        assert_eq!(StoreError::Unavailable.kind(), ErrorKind::Unavailable);
        assert_eq!(
            StoreError::Corrupt { grant_id: id }.kind(),
            ErrorKind::Internal
        );
        assert_eq!(
            StoreError::Backend {
                sqlstate: "23514".into()
            }
            .kind(),
            ErrorKind::Internal
        );
        assert_eq!(
            ConsumeError::AlreadyConsumed(id).kind(),
            ErrorKind::Conflict
        );
        assert_eq!(
            ConsumeError::from(StoreError::KeyUnavailable).kind(),
            ErrorKind::Sealed
        );
    }

    #[test]
    fn messages_carry_no_row_data() {
        let id = GrantId::from_uuid(uuid::Uuid::nil());
        assert_eq!(
            StoreError::Corrupt { grant_id: id }.to_string(),
            "grant 00000000-0000-0000-0000-000000000000 failed decoding or MAC verification"
        );
        assert_eq!(
            StoreError::Backend {
                sqlstate: "23505".into()
            }
            .to_string(),
            "backend error SQLSTATE 23505"
        );
        let e = ParseEnumError::new("BudgetKind", &["run_tokens"]);
        assert_eq!(e.to_string(), "unknown BudgetKind value");
        assert_eq!(e.type_name(), "BudgetKind");
        assert_eq!(e.expected(), ["run_tokens"]);
    }
}
