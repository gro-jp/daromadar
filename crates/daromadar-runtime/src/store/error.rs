//! [`StoreError`] (spec 13 §12) and the mapping of an audit append's error onto it.
//!
//! Messages carry entity names, state names, constraint names and SQLSTATEs only: never bound values, row data,
//! prompt text or secrets (spec 14 INV-02).

use daromadar_audit::AuditError;

/// The result of a store call.
pub type StoreResult<T> = Result<T, StoreError>;

/// A SHA-256 digest as stored in a `bytea` column with `octet_length = 32` (spec 13 §2).
pub type Sha256 = [u8; 32];

/// The `daromadar` schema of the database is not the one this binary expects (spec 13 §3.3; the migrator's
/// `SchemaVersion` reports the same pair).
#[derive(Copy, Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[error("schema version {db_version} found, {expected} expected")]
pub struct SchemaMismatch {
    /// The highest applied migration.
    pub db_version: i32,
    /// The highest migration this binary embeds.
    pub expected: i32,
}

/// The error of every `ControlStore` method (spec 13 §12).
#[derive(Debug, thiserror::Error)]
pub enum StoreError {
    /// No such row.
    #[error("{entity} not found")]
    NotFound {
        /// The table or entity name.
        entity: &'static str,
    },
    /// A unique key is taken.
    #[error("{entity} already exists")]
    AlreadyExists {
        /// The table or entity name.
        entity: &'static str,
    },
    /// A compare-and-swap found another state; also the fences of spec 13 §7.1 (`run_cancelled`, `attempt_ended`),
    /// the stale `recheck_basis`, a refused `audit_chain` marker and an unlisted `orphan_call`.
    #[error("{entity} is {actual}, expected one of {expected:?}")]
    StaleState {
        /// The entity name, e.g. `"run_cancelled"`, `"attempt_ended"`, `"recheck_basis"`, `"audit_chain"`.
        entity: &'static str,
        /// The states the method accepts.
        expected: Vec<&'static str>,
        /// The state found.
        actual: String,
    },
    /// The pair is not in the entity's transition table at all.
    #[error("illegal {entity} transition {from} -> {to}")]
    IllegalTransition {
        /// The table or entity name.
        entity: &'static str,
        /// The state the row is in.
        from: String,
        /// The requested state.
        to: String,
    },
    /// The owner decided on another call digest than the stored one.
    #[error("approval digest mismatch")]
    DigestMismatch,
    /// The actor may not do this (e.g. a decision by a non-owner actor).
    #[error("forbidden: {reason}")]
    Forbidden {
        /// A fixed reason.
        reason: &'static str,
    },
    /// A `CHECK`, a guard trigger or an input rule refused the write; the name only.
    #[error("constraint {name} violated")]
    Constraint {
        /// The constraint or trigger name.
        name: String,
    },
    /// The control MAC key is unavailable (vault sealed, spec 13 §6.10); maps to spec 07's `KeyUnavailable`.
    #[error("control MAC key unavailable (vault sealed)")]
    KeyUnavailable,
    /// The run is cancelled or terminal: `begin_turn`, Allow* in `decide_approval` (spec 13 §7.1).
    #[error("run is cancelled or terminal")]
    Closed,
    /// The schema of the database does not match this binary.
    #[error("schema version mismatch")]
    Schema(#[from] SchemaMismatch),
    /// The database cannot be reached.
    #[error("database unavailable")]
    Unavailable,
    /// Any other database error, by SQLSTATE only.
    #[error("backend error SQLSTATE {sqlstate}")]
    Backend {
        /// The failing statement's SQLSTATE.
        sqlstate: String,
    },
}

impl StoreError {
    /// A [`StoreError::StaleState`] for one of the fences and comparisons of spec 13 §7.1 and §12.
    pub fn stale(
        entity: &'static str,
        expected: &[&'static str],
        actual: impl Into<String>,
    ) -> Self {
        StoreError::StaleState {
            entity,
            expected: expected.to_vec(),
            actual: actual.into(),
        }
    }

    /// `true` for a [`StoreError::StaleState`] of `entity`.
    pub fn is_stale(&self, entity: &str) -> bool {
        matches!(self, StoreError::StaleState { entity: e, .. } if *e == entity)
    }

    /// `true` for the errors that the runtime retries in place (`Unavailable`, `Backend`; spec 12 §4.2 step 10, §4.3).
    pub const fn is_transient(&self) -> bool {
        matches!(self, StoreError::Unavailable | StoreError::Backend { .. })
    }

    /// The mapping of a failed `Emit.audit` append (spec 08 §6.1 rule 4, §6.3, spec 13 §12). The method rolls back
    /// its whole transaction and returns this error; there is no `Audit` variant. `storage` maps
    /// [`AuditError::Storage`], which only the implementation can classify (`Unavailable` when the connection was
    /// lost, else `Backend` with the SQLSTATE). The purge and checkpoint errors never come from an append and are
    /// handed to `storage` as well.
    pub fn from_audit_append(
        err: AuditError,
        storage: impl FnOnce(String) -> StoreError,
    ) -> StoreError {
        match err {
            AuditError::ChainNotFound(_) => StoreError::NotFound {
                entity: "audit_chain",
            },
            AuditError::PayloadNotCanonical(_) | AuditError::PayloadTooLarge(_) => {
                StoreError::Constraint {
                    name: "audit_payload".to_owned(),
                }
            }
            AuditError::IntegrityHold => {
                StoreError::stale("audit_chain", &["no_audit_hold"], "audit_hold")
            }
            AuditError::Storage(detail) => storage(detail),
            other => storage(other.to_string()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use daromadar_types::WorkspaceId;

    fn backend(_: String) -> StoreError {
        StoreError::Backend {
            sqlstate: "XX000".to_owned(),
        }
    }

    #[test]
    fn audit_append_errors_map_per_spec_13() {
        let ws = WorkspaceId::from_uuid(uuid::Uuid::from_u128(3));
        assert!(matches!(
            StoreError::from_audit_append(AuditError::ChainNotFound(ws), backend),
            StoreError::NotFound {
                entity: "audit_chain"
            }
        ));
        for err in [
            AuditError::PayloadNotCanonical("float"),
            AuditError::PayloadTooLarge(70_000),
        ] {
            match StoreError::from_audit_append(err, backend) {
                StoreError::Constraint { name } => assert_eq!(name, "audit_payload"),
                other => panic!("{other:?}"),
            }
        }
        let hold = StoreError::from_audit_append(AuditError::IntegrityHold, backend);
        assert!(hold.is_stale("audit_chain"));
        assert_eq!(
            hold.to_string(),
            "audit_chain is audit_hold, expected one of [\"no_audit_hold\"]"
        );
        let lost =
            StoreError::from_audit_append(AuditError::Storage("connection lost".into()), |_| {
                StoreError::Unavailable
            });
        assert!(matches!(lost, StoreError::Unavailable));
        assert!(matches!(
            StoreError::from_audit_append(AuditError::Signature, backend),
            StoreError::Backend { .. }
        ));
        assert!(matches!(
            StoreError::from_audit_append(AuditError::PayloadAlreadyTampered(4), backend),
            StoreError::Backend { .. }
        ));
    }

    #[test]
    fn helpers_and_messages() {
        let stale = StoreError::stale("run_cancelled", &["live"], "cancelled");
        assert!(stale.is_stale("run_cancelled"));
        assert!(!stale.is_stale("attempt_ended"));
        assert!(!StoreError::Unavailable.is_stale("run_cancelled"));
        assert!(StoreError::Unavailable.is_transient());
        assert!(
            StoreError::Backend {
                sqlstate: "40001".into()
            }
            .is_transient()
        );
        assert!(!StoreError::Closed.is_transient());
        let schema: StoreError = SchemaMismatch {
            db_version: 8,
            expected: 9,
        }
        .into();
        assert_eq!(schema.to_string(), "schema version mismatch");
        assert_eq!(
            SchemaMismatch {
                db_version: 8,
                expected: 9
            }
            .to_string(),
            "schema version 8 found, 9 expected"
        );
        assert_eq!(
            StoreError::IllegalTransition {
                entity: "tool_call",
                from: "allowed".into(),
                to: "denied".into()
            }
            .to_string(),
            "illegal tool_call transition allowed -> denied"
        );
        assert_eq!(
            StoreError::Constraint {
                name: "runs_guard".into()
            }
            .to_string(),
            "constraint runs_guard violated"
        );
        assert_eq!(
            StoreError::Forbidden {
                reason: "not the owner"
            }
            .to_string(),
            "forbidden: not the owner"
        );
        assert_eq!(
            StoreError::KeyUnavailable.to_string(),
            "control MAC key unavailable (vault sealed)"
        );
        assert_eq!(
            StoreError::NotFound { entity: "run" }.to_string(),
            "run not found"
        );
        assert_eq!(
            StoreError::AlreadyExists {
                entity: "workspace"
            }
            .to_string(),
            "workspace already exists"
        );
        assert_eq!(
            StoreError::DigestMismatch.to_string(),
            "approval digest mismatch"
        );
        assert_eq!(
            StoreError::Closed.to_string(),
            "run is cancelled or terminal"
        );
        assert_eq!(
            StoreError::Backend {
                sqlstate: "23514".into()
            }
            .to_string(),
            "backend error SQLSTATE 23514"
        );
    }
}
