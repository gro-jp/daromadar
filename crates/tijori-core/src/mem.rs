//! In-memory reference stores (spec 04 §14): [`MemVaultStore`] and [`MemCheckpointStore`]. Not durable. The
//! tamper hooks (feature `testkit`) play the T3 database writer and the T2/T3 backup restorer of spec 04 §2.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Mutex;

use crate::error::StoreError;
use crate::ids::{Handle, ScopeId, SlotId, VaultId};
use crate::records::{
    CheckpointRecord, HeadRecord, VaultRecord, VersionRecord, checkpoint_counter,
};
use crate::slots::KeySlotRecord;
use crate::store::{CheckpointStore, CommitBatch, VaultStore};

type VersionKey = (ScopeId, Handle, u32);

#[derive(Clone, Debug)]
struct VaultData {
    vault: VaultRecord,
    slots: BTreeMap<SlotId, KeySlotRecord>,
    heads: BTreeMap<(ScopeId, Handle), HeadRecord>,
    versions: BTreeMap<VersionKey, VersionRecord>,
    checkpoints: BTreeMap<u64, CheckpointRecord>,
}

/// A copy of every row of a [`MemVaultStore`] (an old backup).
#[derive(Clone, Debug, Default)]
pub struct MemSnapshot {
    vaults: BTreeMap<VaultId, VaultData>,
}

/// `VaultStore` over a mutex-guarded map. Commits check every precondition before applying anything.
#[derive(Debug, Default)]
pub struct MemVaultStore {
    data: tokio::sync::Mutex<MemSnapshot>,
}

impl MemVaultStore {
    /// An empty store.
    pub fn new() -> Self {
        Self::default()
    }
}

#[cfg(any(test, feature = "testkit"))]
impl MemVaultStore {
    /// A copy of every row.
    pub async fn snapshot(&self) -> MemSnapshot {
        self.data.lock().await.clone()
    }

    /// Replaces every row with `snap` (a restored backup).
    pub async fn restore_snapshot(&self, snap: MemSnapshot) {
        *self.data.lock().await = snap;
    }

    /// Edits (or, through `f` on `None`, inserts) one version row directly. Returns whether a row exists after.
    pub async fn tamper_version(
        &self,
        vault: VaultId,
        scope: ScopeId,
        handle: &Handle,
        version: u32,
        f: impl FnOnce(&mut Option<VersionRecord>),
    ) -> bool {
        let mut d = self.data.lock().await;
        let Some(v) = d.vaults.get_mut(&vault) else {
            return false;
        };
        let key = (scope, handle.clone(), version);
        let mut row = v.versions.remove(&key);
        f(&mut row);
        match row {
            Some(r) => {
                v.versions.insert(key, r);
                true
            }
            None => false,
        }
    }

    /// Edits (or removes, by setting `None`) one head row directly.
    pub async fn tamper_head(
        &self,
        vault: VaultId,
        scope: ScopeId,
        handle: &Handle,
        f: impl FnOnce(&mut Option<HeadRecord>),
    ) {
        let mut d = self.data.lock().await;
        if let Some(v) = d.vaults.get_mut(&vault) {
            let key = (scope, handle.clone());
            let mut row = v.heads.remove(&key);
            f(&mut row);
            if let Some(r) = row {
                v.heads.insert(key, r);
            }
        }
    }

    /// Edits the slot rows directly.
    pub async fn tamper_slots(
        &self,
        vault: VaultId,
        f: impl FnOnce(&mut BTreeMap<SlotId, KeySlotRecord>),
    ) {
        let mut d = self.data.lock().await;
        if let Some(v) = d.vaults.get_mut(&vault) {
            f(&mut v.slots);
        }
    }

    /// Edits the vault row directly.
    pub async fn tamper_vault(&self, vault: VaultId, f: impl FnOnce(&mut VaultRecord)) {
        let mut d = self.data.lock().await;
        if let Some(v) = d.vaults.get_mut(&vault) {
            f(&mut v.vault);
        }
    }

    /// The informational checkpoint copies of `vault`, ascending by counter.
    pub async fn checkpoints(&self, vault: VaultId) -> Vec<CheckpointRecord> {
        let d = self.data.lock().await;
        d.vaults
            .get(&vault)
            .map(|v| v.checkpoints.values().cloned().collect())
            .unwrap_or_default()
    }
}

fn corrupt(what: &str) -> StoreError {
    StoreError::Corrupt(what.to_owned())
}

fn check_batch(
    v: &VaultData,
    vault: VaultId,
    expected: u64,
    b: &CommitBatch,
) -> Result<(), StoreError> {
    if v.vault.counter != expected {
        return Err(StoreError::CounterMismatch {
            actual: v.vault.counter,
        });
    }
    if b.vault.counter <= expected {
        return Err(corrupt("counter not increasing"));
    }
    if b.vault.vault_id != vault {
        return Err(corrupt("vault id"));
    }
    let mut inserted = BTreeSet::new();
    for r in &b.insert_versions {
        let k = (r.scope, r.handle.clone(), r.version);
        if v.versions.contains_key(&k) || !inserted.insert(k) {
            return Err(StoreError::DuplicateVersion);
        }
    }
    for rw in &b.rewrap_versions {
        let k = (rw.scope, rw.handle.clone(), rw.version);
        if inserted.contains(&k) {
            return Err(corrupt("rewrap of an inserted version"));
        }
        let ok = v
            .versions
            .get(&k)
            .and_then(|r| r.sealed.as_ref())
            .is_some_and(|s| s.wrapped_dek == rw.expected_wrapped_dek);
        if !ok {
            return Err(corrupt("rewrap precondition"));
        }
    }
    for (s, h, n) in &b.destroy_versions {
        if !v.versions.contains_key(&(*s, h.clone(), *n)) {
            return Err(corrupt("destroy of a missing version"));
        }
    }
    Ok(())
}

fn apply_batch(v: &mut VaultData, b: &CommitBatch) {
    for h in &b.upsert_heads {
        v.heads.insert((h.scope, h.handle.clone()), h.clone());
    }
    for r in &b.insert_versions {
        v.versions
            .insert((r.scope, r.handle.clone(), r.version), r.clone());
    }
    for (s, h, n) in &b.destroy_versions {
        if let Some(r) = v.versions.get_mut(&(*s, h.clone(), *n)) {
            if r.sealed.is_some() {
                r.sealed = None;
                r.destroyed_at_ms = Some(b.vault.updated_at_ms);
            }
        }
    }
    for rw in &b.rewrap_versions {
        if let Some(sealed) = v
            .versions
            .get_mut(&(rw.scope, rw.handle.clone(), rw.version))
            .and_then(|r| r.sealed.as_mut())
        {
            sealed.dek_nonce = rw.dek_nonce;
            sealed.wrapped_dek.clone_from(&rw.wrapped_dek);
        }
    }
    for s in &b.upsert_slots {
        v.slots.insert(s.slot_id, s.clone());
    }
    for id in &b.delete_slots {
        v.slots.remove(id);
    }
    v.checkpoints
        .insert(b.checkpoint.counter, b.checkpoint.clone());
    v.vault = b.vault.clone();
}

#[async_trait::async_trait]
impl VaultStore for MemVaultStore {
    async fn load_vault(&self, vault: VaultId) -> Result<Option<VaultRecord>, StoreError> {
        Ok(self
            .data
            .lock()
            .await
            .vaults
            .get(&vault)
            .map(|v| v.vault.clone()))
    }

    async fn counter(&self, vault: VaultId) -> Result<Option<u64>, StoreError> {
        Ok(self
            .data
            .lock()
            .await
            .vaults
            .get(&vault)
            .map(|v| v.vault.counter))
    }

    async fn create_vault(
        &self,
        rec: &VaultRecord,
        slots: &[KeySlotRecord],
        ckpt: &CheckpointRecord,
    ) -> Result<(), StoreError> {
        let mut d = self.data.lock().await;
        if d.vaults.contains_key(&rec.vault_id) {
            return Err(StoreError::AlreadyExists);
        }
        let mut checkpoints = BTreeMap::new();
        checkpoints.insert(ckpt.counter, ckpt.clone());
        d.vaults.insert(
            rec.vault_id,
            VaultData {
                vault: rec.clone(),
                slots: slots.iter().map(|s| (s.slot_id, s.clone())).collect(),
                heads: BTreeMap::new(),
                versions: BTreeMap::new(),
                checkpoints,
            },
        );
        Ok(())
    }

    async fn list_vaults(&self) -> Result<Vec<VaultId>, StoreError> {
        Ok(self.data.lock().await.vaults.keys().copied().collect())
    }

    async fn list_slots(&self, vault: VaultId) -> Result<Vec<KeySlotRecord>, StoreError> {
        Ok(self
            .data
            .lock()
            .await
            .vaults
            .get(&vault)
            .map(|v| v.slots.values().cloned().collect())
            .unwrap_or_default())
    }

    async fn list_heads(&self, vault: VaultId) -> Result<Vec<HeadRecord>, StoreError> {
        Ok(self
            .data
            .lock()
            .await
            .vaults
            .get(&vault)
            .map(|v| v.heads.values().cloned().collect())
            .unwrap_or_default())
    }

    async fn get_version(
        &self,
        vault: VaultId,
        scope: ScopeId,
        handle: &Handle,
        version: u32,
    ) -> Result<Option<VersionRecord>, StoreError> {
        Ok(self
            .data
            .lock()
            .await
            .vaults
            .get(&vault)
            .and_then(|v| v.versions.get(&(scope, handle.clone(), version)).cloned()))
    }

    async fn list_versions(
        &self,
        vault: VaultId,
        scope: ScopeId,
        handle: &Handle,
    ) -> Result<Vec<VersionRecord>, StoreError> {
        let d = self.data.lock().await;
        let Some(v) = d.vaults.get(&vault) else {
            return Ok(Vec::new());
        };
        Ok(v.versions
            .range((scope, handle.clone(), 0)..=(scope, handle.clone(), u32::MAX))
            .map(|(_, r)| r.clone())
            .collect())
    }

    async fn commit(
        &self,
        vault: VaultId,
        expected_counter: u64,
        batch: &CommitBatch,
    ) -> Result<(), StoreError> {
        let mut d = self.data.lock().await;
        let v = d.vaults.get_mut(&vault).ok_or(StoreError::NotFound)?;
        check_batch(v, vault, expected_counter, batch)?;
        apply_batch(v, batch);
        Ok(())
    }
}

/// In-memory checkpoint store. Like `FileCheckpointStore` it never replaces a checkpoint whose counter is higher.
#[derive(Debug, Default)]
pub struct MemCheckpointStore {
    files: Mutex<BTreeMap<VaultId, Vec<u8>>>,
    fail_writes: Mutex<u32>,
}

impl MemCheckpointStore {
    /// An empty store.
    pub fn new() -> Self {
        Self::default()
    }

    fn files(&self) -> std::sync::MutexGuard<'_, BTreeMap<VaultId, Vec<u8>>> {
        self.files
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Makes the next `n` writes fail (`u32::MAX`: every write).
    pub fn fail_next_writes(&self, n: u32) {
        *self
            .fail_writes
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = n;
    }

    /// Replaces or removes the file of `vault` without any check (a T5 attacker or the owner deleting it).
    pub fn put_raw(&self, vault: VaultId, bytes: Option<Vec<u8>>) {
        match bytes {
            Some(b) => self.files().insert(vault, b),
            None => self.files().remove(&vault),
        };
    }
}

impl CheckpointStore for MemCheckpointStore {
    fn read(&self, vault: VaultId) -> Result<Option<Vec<u8>>, StoreError> {
        Ok(self.files().get(&vault).cloned())
    }

    fn write(&self, vault: VaultId, bytes: &[u8]) -> Result<(), StoreError> {
        {
            let mut f = self
                .fail_writes
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if *f > 0 {
                if *f != u32::MAX {
                    *f -= 1;
                }
                return Err(StoreError::Backend("injected write failure".to_owned()));
            }
        }
        let mut files = self.files();
        let new = checkpoint_counter(bytes);
        let old = files.get(&vault).and_then(|b| checkpoint_counter(b));
        if let (Some(o), Some(n)) = (old, new) {
            if o > n {
                return Ok(());
            }
        }
        files.insert(vault, bytes.to_vec());
        Ok(())
    }
}
