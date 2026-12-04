//! The chain head (spec 08 §5.3).
//!
//! [`ChainHead`] is part of the [`crate::AuditLog`] interface. The sealing functions of §5.2–§5.3 (`payload_hash`,
//! `genesis_hash`, `entry_hash`, `seal`, `advance`) and `SealedEntry` join this module with the hash-chain code,
//! the single implementation that `MemAuditLog` and `daromadar-store-pg` use.

use daromadar_types::WorkspaceId;
use uuid::Uuid;

/// The head of one workspace chain: the last committed entry, or the genesis state (`seq = 0`, `hash =
/// genesis_hash`) before the first append (spec 13 `audit_chains`).
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct ChainHead {
    pub chain_id: Uuid,
    pub workspace_id: WorkspaceId,
    pub seq: u64,
    pub hash: [u8; 32],
    pub recorded_at_ms: i64,
}
