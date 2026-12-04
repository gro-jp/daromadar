//! The `AuditLog` trait and the records it returns (spec 08 §10).
//!
//! `MemAuditLog` and `assert_audit_log_contract!` implement and test it in this crate; `PgAuditLog` in
//! `daromadar-store-pg` (spec 13). The trait is whole from M2: `purge_payload` and the checkpoint methods included
//! (spec 11 §3.4).

use daromadar_types::{ActorId, RunId, WorkspaceId};
use uuid::Uuid;

use crate::{
    AuditError, AuditTarget, ChainHead, Checkpoint, CheckpointSig, NewAuditEvent, PurgeReason,
};

/// Where an appended event landed (spec 08 §10).
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct AuditReceipt {
    pub chain_id: Uuid,
    pub seq: u64,
    pub entry_hash: [u8; 32],
    pub recorded_at_ms: i64,
}

/// The hashed header of a stored entry (spec 08 §3.1), as read back. `event_type` is the stored string: the
/// verifier reports one outside [`crate::EVENT_TYPES`] as `UNKNOWN_EVENT_TYPE`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SealedEntryHeader {
    pub chain_id: Uuid,
    pub seq: u64,
    pub recorded_at_ms: i64,
    pub event_type: String,
    pub run_id: Option<RunId>,
    pub actor_id: Option<ActorId>,
    pub payload_hash: [u8; 32],
    pub prev_hash: [u8; 32],
    pub entry_hash: [u8; 32],
}

/// One entry as `read_range` returns it: the header, the stored payload and its purge columns (spec 13
/// `audit_payloads`; spec 08 §9.1). A purged payload is the redacted JSON, never null.
#[derive(Clone, Debug, PartialEq)]
pub struct StoredEntry {
    pub header: SealedEntryHeader,
    pub payload_version: u16,
    pub payload: serde_json::Value,
    pub purged_at_ms: Option<i64>,
    /// The seq of the newest `audit.payload_purged` record of this entry.
    pub purge_seq: Option<u64>,
    pub purge_reason: Option<PurgeReason>,
    pub purged_by_actor_id: Option<ActorId>,
}

/// One chain's identity, head and checkpoint position (spec 13 `audit_chains`).
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct ChainInfo {
    pub chain_id: Uuid,
    pub workspace_id: WorkspaceId,
    /// Recomputed by the verifier (spec 08 §5.3).
    pub genesis_hash: [u8; 32],
    pub created_at_ms: i64,
    pub head: ChainHead,
    /// 0 when the chain has no checkpoint.
    pub last_checkpoint_no: u64,
    pub last_checkpoint_seq: u64,
    /// `None` exactly when `last_checkpoint_no = 0`.
    pub last_checkpoint_at_ms: Option<i64>,
}

/// The audit log (spec 08 §10). Object-safe: held as `Arc<dyn AuditLog>`.
#[async_trait::async_trait]
pub trait AuditLog: Send + Sync + 'static {
    /// Standalone append (`before` / `after` classes and tests). `tx` events go through `ControlStore`.
    async fn append(
        &self,
        target: AuditTarget,
        events: Vec<NewAuditEvent>,
    ) -> Result<Vec<AuditReceipt>, AuditError>;
    /// Creates the workspace's chain with `audit.chain_created` as seq 1, or returns its head; idempotent.
    async fn ensure_chain(&self, ws: WorkspaceId) -> Result<ChainHead, AuditError>;
    async fn head(&self, ws: WorkspaceId) -> Result<ChainHead, AuditError>;
    /// Genesis, creation time and the last checkpoint.
    async fn chain(&self, ws: WorkspaceId) -> Result<ChainInfo, AuditError>;
    async fn read_range(
        &self,
        ws: WorkspaceId,
        from_seq: u64,
        limit: u32,
    ) -> Result<Vec<StoredEntry>, AuditError>;
    /// Idempotent on `(chain, no)`; a different checkpoint under the same number is `CheckpointConflict`.
    async fn put_checkpoint(&self, cp: &Checkpoint) -> Result<AuditReceipt, AuditError>;
    /// Sets the four signature fields once and appends `audit.checkpoint_signed`.
    async fn set_checkpoint_signature(
        &self,
        chain_id: Uuid,
        no: u64,
        sig: &CheckpointSig,
    ) -> Result<AuditReceipt, AuditError>;
    async fn checkpoints(
        &self,
        ws: WorkspaceId,
        from_no: u64,
    ) -> Result<Vec<Checkpoint>, AuditError>;
    /// Spec 08 §9.1: replaces the payload of `target_seq` with `redacted` and appends `audit.payload_purged`, in one
    /// transaction; a repeat with the same `(target_seq, scan_id)` returns the existing receipt.
    async fn purge_payload(
        &self,
        ws: WorkspaceId,
        target_seq: u64,
        redacted: serde_json::Value,
        reason: PurgeReason,
        scan_id: Option<Uuid>,
        by: ActorId,
    ) -> Result<AuditReceipt, AuditError>;
    async fn workspaces(&self) -> Result<Vec<WorkspaceId>, AuditError>;
}
