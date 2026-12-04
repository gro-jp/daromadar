//! The one error type of the audit crate (spec 08 §10).
//!
//! Messages carry ids, sequence numbers, sizes and fixed rule names only. They never contain payload content,
//! secrets or free text (spec 14 INV-02; spec 00 §11.3).

use daromadar_types::WorkspaceId;
use uuid::Uuid;

/// Everything an audit append, read, checkpoint or purge can fail with (spec 08 §10).
///
/// `daromadar-store-pg` and `MemControlStore` map it to spec 13's `StoreError` (spec 08 §6.3): `ChainNotFound` →
/// `NotFound { entity: "audit_chain" }`; `PayloadNotCanonical` and `PayloadTooLarge` → `Constraint { name:
/// "audit_payload" }`; `Storage` → `Unavailable` or `Backend`; `IntegrityHold` → `StaleState { entity:
/// "audit_chain" }`.
#[derive(thiserror::Error, Debug)]
#[non_exhaustive]
pub enum AuditError {
    /// The workspace has no audit chain yet.
    #[error("chain not found for workspace {0}")]
    ChainNotFound(WorkspaceId),
    /// The payload breaks a rule of spec 08 §3.3 or a conditional rule of its §4 row. The text names the rule
    /// (`"float"` for a floating-point number, §5.2), never the offending value.
    #[error("payload not canonical: {0}")]
    PayloadNotCanonical(&'static str),
    /// The canonical payload is larger than `audit.max_payload_size` (spec 08 §3.3 rule 5).
    #[error("payload too large: {0} bytes")]
    PayloadTooLarge(usize),
    /// `purge_payload` found a payload whose hash no longer matches its record (spec 08 §9.1 step 1).
    #[error("payload already tampered at seq {0}")]
    PayloadAlreadyTampered(u64),
    /// A different checkpoint or signature already exists under this number (spec 08 §10, cases 7 and 8).
    #[error("checkpoint conflict at {chain_id}/{no}")]
    CheckpointConflict {
        /// The chain of the checkpoint.
        chain_id: Uuid,
        /// The checkpoint number.
        no: u64,
    },
    /// A checkpoint signature could not be made or verified (from `m4-telemetry`).
    #[error("signature error")]
    Signature,
    /// An `Effect` call's `tool_call.executing` marker was refused because its transaction detected a foreign
    /// append (spec 08 §6.4 rule 3).
    #[error("effect marker refused: audit integrity hold")]
    IntegrityHold,
    /// The storage backend failed. The adapter message never contains payload content.
    #[error("storage: {0}")]
    Storage(String),
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn messages_carry_no_payload_content() {
        let ws = WorkspaceId::from(Uuid::from_u128(7));
        assert_eq!(
            AuditError::ChainNotFound(ws).to_string(),
            "chain not found for workspace 00000000-0000-0000-0000-000000000007"
        );
        assert_eq!(
            AuditError::PayloadNotCanonical("float").to_string(),
            "payload not canonical: float"
        );
        assert_eq!(
            AuditError::PayloadTooLarge(20_000).to_string(),
            "payload too large: 20000 bytes"
        );
        assert_eq!(
            AuditError::PayloadAlreadyTampered(9).to_string(),
            "payload already tampered at seq 9"
        );
        let conflict = AuditError::CheckpointConflict {
            chain_id: Uuid::from_u128(1),
            no: 3,
        };
        assert_eq!(
            conflict.to_string(),
            "checkpoint conflict at 00000000-0000-0000-0000-000000000001/3"
        );
        assert_eq!(AuditError::Signature.to_string(), "signature error");
        assert_eq!(
            AuditError::IntegrityHold.to_string(),
            "effect marker refused: audit integrity hold"
        );
        assert_eq!(
            AuditError::Storage("connection lost".into()).to_string(),
            "storage: connection lost"
        );
    }
}
