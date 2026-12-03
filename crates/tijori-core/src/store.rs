//! The storage seams (spec 04 §9.5, §14). Stores are dumb: they never interpret MACs or ciphertext and never
//! generate ids or timestamps; `StoreError` strings never contain row bytes.

use crate::error::StoreError;
use crate::ids::{Handle, ScopeId, SlotId, VaultId};
use crate::records::{CheckpointRecord, HeadRecord, VaultRecord, VersionRecord};
use crate::slots::KeySlotRecord;

/// Conditional in-place rewrap of an existing, not-destroyed version (plain rekey only).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RewrapVersion {
    /// Scope.
    pub scope: ScopeId,
    /// Handle.
    pub handle: Handle,
    /// Version.
    pub version: u32,
    /// The stored `wrapped_dek` this rewrap expects.
    pub expected_wrapped_dek: Vec<u8>,
    /// New DEK-wrap nonce.
    pub dek_nonce: [u8; 24],
    /// New wrapped DEK.
    pub wrapped_dek: Vec<u8>,
}

/// One atomic commit.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CommitBatch {
    /// The new vault row: counter greater than the expected one, new digests and MAC. A counter that is not greater
    /// than the expected one is `Corrupt`.
    pub vault: VaultRecord,
    /// Heads to insert or replace.
    pub upsert_heads: Vec<HeadRecord>,
    /// New versions; `DuplicateVersion` if (scope, handle, version) exists.
    pub insert_versions: Vec<VersionRecord>,
    /// Versions whose sealed fields are set to NULL, with `destroyed_at_ms` set to the vault row's `updated_at_ms`.
    pub destroy_versions: Vec<(ScopeId, Handle, u32)>,
    /// Conditional rewraps; any missing or destroyed row or `wrapped_dek` mismatch fails the whole batch with
    /// `Corrupt`. A rewrap of a (scope, handle, version) the same batch inserts is `Corrupt`.
    pub rewrap_versions: Vec<RewrapVersion>,
    /// Slots to insert or replace.
    pub upsert_slots: Vec<KeySlotRecord>,
    /// Slots to delete.
    pub delete_slots: Vec<SlotId>,
    /// Informational copy of the checkpoint body and signature.
    pub checkpoint: CheckpointRecord,
}

/// Persistent vault storage.
#[async_trait::async_trait]
pub trait VaultStore: Send + Sync {
    /// The vault row.
    async fn load_vault(&self, vault: VaultId) -> Result<Option<VaultRecord>, StoreError>;
    /// The vault counter (cheap; called per use).
    async fn counter(&self, vault: VaultId) -> Result<Option<u64>, StoreError>;
    /// Creates a vault; `AlreadyExists` if its row exists.
    async fn create_vault(
        &self,
        rec: &VaultRecord,
        slots: &[KeySlotRecord],
        ckpt: &CheckpointRecord,
    ) -> Result<(), StoreError>;
    /// Every vault id, ascending.
    async fn list_vaults(&self) -> Result<Vec<VaultId>, StoreError>;
    /// Slots in slot id order.
    async fn list_slots(&self, vault: VaultId) -> Result<Vec<KeySlotRecord>, StoreError>;
    /// Heads in (scope, handle) order.
    async fn list_heads(&self, vault: VaultId) -> Result<Vec<HeadRecord>, StoreError>;
    /// One version row.
    async fn get_version(
        &self,
        vault: VaultId,
        scope: ScopeId,
        handle: &Handle,
        version: u32,
    ) -> Result<Option<VersionRecord>, StoreError>;
    /// Every version of one secret, ascending.
    async fn list_versions(
        &self,
        vault: VaultId,
        scope: ScopeId,
        handle: &Handle,
    ) -> Result<Vec<VersionRecord>, StoreError>;
    /// Atomic: all or nothing. Fails with `CounterMismatch{actual}` unless the stored counter equals `expected`.
    async fn commit(
        &self,
        vault: VaultId,
        expected_counter: u64,
        batch: &CommitBatch,
    ) -> Result<(), StoreError>;
}

/// The checkpoint authority (spec 04 §9.5): a small synchronous file store outside the database's write and
/// restore authority.
pub trait CheckpointStore: Send + Sync {
    /// The checkpoint file of `vault`, if any.
    ///
    /// # Errors
    ///
    /// A backend error (kind only).
    fn read(&self, vault: VaultId) -> Result<Option<Vec<u8>>, StoreError>;
    /// Writes the checkpoint file; never replaces a file whose decoded counter is higher.
    ///
    /// # Errors
    ///
    /// A backend error (kind only).
    fn write(&self, vault: VaultId, bytes: &[u8]) -> Result<(), StoreError>;
}
