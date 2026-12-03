//! Loading and verifying the stored state under the keys (spec 04 §5, §7.2, §9), and building new rows.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use zeroize::Zeroizing;

use super::{Key, Keys, Live, Meta, Vault};
use crate::crypto::{self, Key32};
use crate::error::{IntegrityWhat, QuarantineReason, StoreError, TijoriError};
use crate::events::VaultEvent;
use crate::ids::{Handle, ScopeId, VaultId};
use crate::material::SecretMaterial;
use crate::records::{
    AadFields, AadPurpose, CheckpointRecord, HeadRecord, SealedPayload, VaultRecord, VersionRecord,
    checkpoint_body, checkpoint_file, head_mac_input, heads_digest, host_root_aad, secret_aad,
    slots_digest, sort_pins, vault_mac_input,
};
use crate::slots::KeySlotRecord;

/// Why loading the state failed.
pub(crate) enum LoadFail {
    /// The stored state does not verify.
    Quarantine(QuarantineReason),
    /// The store failed.
    Error(TijoriError),
}

impl From<crate::error::StoreError> for LoadFail {
    fn from(e: crate::error::StoreError) -> Self {
        LoadFail::Error(TijoriError::Store(e))
    }
}

/// Torn reads (another process committed while the rows were read) tolerated before a load gives up.
pub(crate) const LOAD_ATTEMPTS: usize = 3;

/// One consistent read of the stored rows; `versions[i]` is the current version row of `heads[i]` (`None` for a
/// tombstoned head or a missing row).
pub(crate) struct Rows {
    pub vault: Option<VaultRecord>,
    pub slots: Vec<KeySlotRecord>,
    pub heads: Vec<HeadRecord>,
    pub versions: Vec<Option<VersionRecord>>,
}

/// The current values of every live secret, for the scrubber.
pub(crate) type ScrubValues = BTreeMap<Key, Vec<Zeroizing<Vec<u8>>>>;

/// AAD fields of `row` under the identity the caller asked for.
fn aad_fields<'a>(
    vault: &'a VaultId,
    scope: &'a ScopeId,
    handle: &'a Handle,
    version: u32,
    row: &'a VersionRecord,
) -> AadFields<'a> {
    AadFields {
        vault,
        scope,
        handle,
        version,
        kind: row.kind,
        kind_param: &row.kind_param,
        pins: &row.pins,
        label: &row.label,
    }
}

impl Vault {
    /// §11.2 step 4 checks on a version row against its verified head.
    pub(crate) fn check_row(
        head: &HeadRecord,
        row: Option<&VersionRecord>,
    ) -> Result<(), IntegrityWhat> {
        match row {
            Some(r)
                if r.sealed.is_some()
                    && r.version == head.current_version
                    && r.version >= head.min_version
                    && r.scope == head.scope
                    && r.handle == head.handle =>
            {
                Ok(())
            }
            _ => Err(IntegrityWhat::VersionRow),
        }
    }

    /// After the DEK unwrapped, the row's kind is authenticated by the AAD; it must equal the MAC'd head's kind.
    /// The check runs after step 7 so that a tampered row kind fails at the unwrap (`DekWrap`) like every other
    /// AAD field.
    pub(crate) fn check_kind(head: &HeadRecord, row: &VersionRecord) -> Result<(), IntegrityWhat> {
        if row.kind == head.kind_code {
            Ok(())
        } else {
            Err(IntegrityWhat::VersionRow)
        }
    }

    /// §11.2 step 7: unwraps the DEK with the AAD built from the requested identity and the row's metadata.
    pub(crate) fn unwrap_dek(
        &self,
        keys: &Keys,
        vault: &VaultId,
        scope: &ScopeId,
        handle: &Handle,
        version: u32,
        row: &VersionRecord,
    ) -> Result<Key32, IntegrityWhat> {
        let sealed = row.sealed.as_ref().ok_or(IntegrityWhat::VersionRow)?;
        self.count_unwrap();
        let aad = secret_aad(
            AadPurpose::DekWrap,
            &aad_fields(vault, scope, handle, version, row),
        );
        crypto::open_key(&keys.kwk, &sealed.dek_nonce, &aad, &sealed.wrapped_dek)
            .ok_or(IntegrityWhat::DekWrap)
    }

    /// §11.2 step 8: decrypts and decodes the payload, and checks it fits the row's kind and kind param.
    pub(crate) fn decrypt_payload(
        &self,
        dek: &Key32,
        vault: &VaultId,
        scope: &ScopeId,
        handle: &Handle,
        version: u32,
        row: &VersionRecord,
    ) -> Result<SecretMaterial, IntegrityWhat> {
        let sealed = row.sealed.as_ref().ok_or(IntegrityWhat::VersionRow)?;
        self.count_decrypt();
        let aad = secret_aad(
            AadPurpose::Payload,
            &aad_fields(vault, scope, handle, version, row),
        );
        let pt = crypto::open(dek, &sealed.payload_nonce, &aad, &sealed.payload_ct)
            .ok_or(IntegrityWhat::Payload)?;
        let m = SecretMaterial::decode(&pt).map_err(|_| IntegrityWhat::Payload)?;
        let totp_ok = match &m {
            SecretMaterial::WebLogin { totp, .. } => totp.is_some() == (row.kind_param == "totp"),
            _ => true,
        };
        if m.kind_code() != row.kind || !totp_ok {
            return Err(IntegrityWhat::Payload);
        }
        Ok(m)
    }

    /// Steps 4, 7 and 8 together.
    pub(crate) fn open_version(
        &self,
        keys: &Keys,
        vault: &VaultId,
        head: &HeadRecord,
        row: Option<&VersionRecord>,
    ) -> Result<SecretMaterial, IntegrityWhat> {
        Self::check_row(head, row)?;
        let row = row.ok_or(IntegrityWhat::VersionRow)?;
        let dek = self.unwrap_dek(
            keys,
            vault,
            &head.scope,
            &head.handle,
            head.current_version,
            row,
        )?;
        Self::check_kind(head, row)?;
        self.decrypt_payload(
            &dek,
            vault,
            &head.scope,
            &head.handle,
            head.current_version,
            row,
        )
    }

    /// Encrypts `material` as a new version with a fresh DEK.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn seal_version(
        &self,
        keys: &Keys,
        vault: &VaultId,
        scope: ScopeId,
        handle: &Handle,
        version: u32,
        meta: (u8, String, Vec<String>, String),
        material: &SecretMaterial,
        counter: u64,
    ) -> Result<VersionRecord, TijoriError> {
        let (kind, kind_param, pins, label) = meta;
        let mut row = VersionRecord {
            scope,
            handle: handle.clone(),
            version,
            kind,
            kind_param,
            pins: sort_pins(&pins),
            label,
            created_at_ms: self.now(),
            created_counter: counter,
            sealed: None,
            destroyed_at_ms: None,
        };
        let entropy = &*self.deps.entropy;
        let dek = crypto::random_key(entropy)?;
        let dek_nonce = crypto::random::<24>(entropy)?;
        let payload_nonce = crypto::random::<24>(entropy)?;
        let enc = material.encode()?;
        let f = aad_fields(vault, &scope, handle, version, &row);
        let wrapped_dek = crypto::seal(
            &keys.kwk,
            &dek_nonce,
            &secret_aad(AadPurpose::DekWrap, &f),
            dek.as_ref(),
        )?;
        let payload_ct = crypto::seal(
            &dek,
            &payload_nonce,
            &secret_aad(AadPurpose::Payload, &f),
            &enc,
        )?;
        row.sealed = Some(SealedPayload {
            dek_nonce,
            wrapped_dek,
            payload_nonce,
            payload_ct,
        });
        Ok(row)
    }

    /// Fills in a head's MAC.
    pub(crate) fn mac_head(keys: &Keys, vault: &VaultId, mut h: HeadRecord) -> HeadRecord {
        h.mac = crypto::hmac256(&keys.hmk, &head_mac_input(vault, &h));
        h
    }

    /// Recomputes the digests and MAC of a vault row.
    pub(crate) fn seal_record<'a>(
        keys: &Keys,
        mut v: VaultRecord,
        heads: impl Iterator<Item = &'a HeadRecord>,
        slots: impl Iterator<Item = &'a KeySlotRecord>,
    ) -> VaultRecord {
        v.heads_digest = heads_digest(&v.vault_id, heads);
        v.slots_digest = slots_digest(slots);
        v.mac = crypto::hmac256(&keys.hmk, &vault_mac_input(&v));
        v
    }

    /// The signed checkpoint of `v`: the store record and the file bytes.
    pub(crate) fn make_checkpoint(
        &self,
        keys: &Keys,
        v: &VaultRecord,
    ) -> (CheckpointRecord, Vec<u8>) {
        let now = self.now();
        let body = checkpoint_body(v, now);
        let sig = crypto::ed25519_sign(&keys.csk, &body);
        let file = checkpoint_file(&body, &sig);
        (
            CheckpointRecord {
                counter: v.counter,
                body,
                signature: sig.to_vec(),
                written_at_ms: now,
            },
            file,
        )
    }

    /// Writes a checkpoint file; on success records it as written.
    pub(crate) fn write_checkpoint_file(&self, vault: VaultId, counter: u64, file: &[u8]) -> bool {
        match self.deps.checkpoints.write(vault, file) {
            Ok(()) => {
                let _ = self
                    .with_live_mut(|l| l.checkpoint_written = l.checkpoint_written.max(counter));
                self.emit(VaultEvent::CheckpointWritten { counter });
                true
            }
            Err(_) => {
                self.emit(VaultEvent::CheckpointWriteFailed { counter });
                false
            }
        }
    }

    /// Reads every row the unsealed state is built from: the vault row, the slots, the heads and the current
    /// version row of every live head. The store has no multi-row snapshot read (spec 04 §14), so the rows come
    /// from separate calls; the read counts only when the store counter after it equals the vault row's counter
    /// (every commit raises the counter, so no commit fell between the calls). A read that another process's
    /// commit tore is repeated; after `LOAD_ATTEMPTS` torn reads the load fails with a store error, never with a
    /// quarantine, because nothing was found to be tampered with.
    pub(crate) async fn read_rows(&self, vault_id: VaultId) -> Result<Rows, TijoriError> {
        let store = &self.deps.store;
        for _ in 0..LOAD_ATTEMPTS {
            let vault = store.load_vault(vault_id).await?;
            let slots = store.list_slots(vault_id).await?;
            let heads = store.list_heads(vault_id).await?;
            let mut versions = Vec::with_capacity(heads.len());
            for h in &heads {
                versions.push(if h.tombstoned {
                    None
                } else {
                    store
                        .get_version(vault_id, h.scope, &h.handle, h.current_version)
                        .await?
                });
            }
            if store.counter(vault_id).await? == vault.as_ref().map(|v| v.counter) {
                return Ok(Rows {
                    vault,
                    slots,
                    heads,
                    versions,
                });
            }
        }
        Err(TijoriError::Store(StoreError::Backend(
            "the vault changed during every read".to_owned(),
        )))
    }

    /// Verifies a consistent read under `mk` (spec 04 §5 unseal row): vault MAC, host root, checkpoint key, slot
    /// digest, every head MAC and the heads digest. No payload is decrypted.
    pub(crate) fn verify_rows(
        mk: Key32,
        vault_id: VaultId,
        rows: &Rows,
    ) -> Result<Keys, QuarantineReason> {
        let Some(v) = rows.vault.as_ref() else {
            return Err(QuarantineReason::VaultMacInvalid);
        };
        let hmk = crypto::derive(&mk, &vault_id.0, "head-mac");
        if v.vault_id != vault_id || !crypto::hmac256_verify(&hmk, &vault_mac_input(v), &v.mac) {
            return Err(QuarantineReason::VaultMacInvalid);
        }
        let kwk = crypto::derive(&mk, &vault_id.0, "dek-wrap");
        let host_root = crypto::open_key(
            &kwk,
            &v.host_root_nonce,
            &host_root_aad(&vault_id),
            &v.host_root_ct,
        )
        .ok_or(QuarantineReason::VaultMacInvalid)?;
        let keys = Keys::derive(mk, &vault_id, host_root);
        if keys.checkpoint_pubkey() != v.checkpoint_pubkey {
            return Err(QuarantineReason::VaultMacInvalid);
        }
        if slots_digest(rows.slots.iter()) != v.slots_digest {
            return Err(QuarantineReason::SlotSetChanged);
        }
        for h in &rows.heads {
            if !crypto::hmac256_verify(&keys.hmk, &head_mac_input(&vault_id, h), &h.mac) {
                return Err(QuarantineReason::HeadMacInvalid);
            }
        }
        if heads_digest(&vault_id, rows.heads.iter()) != v.heads_digest {
            return Err(QuarantineReason::VaultMacInvalid);
        }
        Ok(keys)
    }

    /// Opens every current version of a verified read (a version that fails is marked corrupt and alarmed, the
    /// rest stay usable) and builds the unsealed state.
    pub(crate) fn open_rows(
        &self,
        keys: Keys,
        rows: Rows,
        checkpoint_written: u64,
    ) -> Result<(Live, ScrubValues), LoadFail> {
        let Rows {
            vault,
            slots,
            heads,
            versions,
        } = rows;
        let v = vault.ok_or(LoadFail::Quarantine(QuarantineReason::VaultMacInvalid))?;
        let vault_id = v.vault_id;
        let mut meta = BTreeMap::new();
        let mut corrupt = BTreeSet::new();
        let mut values: ScrubValues = BTreeMap::new();
        let mut head_map = BTreeMap::new();
        for (h, row) in heads.into_iter().zip(versions) {
            let key = (h.scope, h.handle.clone());
            if !h.tombstoned {
                match self.open_version(&keys, &vault_id, &h, row.as_ref()) {
                    Ok(m) => {
                        if let Some(row) = row.as_ref() {
                            values.insert(key.clone(), m.scrub_values());
                            meta.insert(key.clone(), meta_of(row));
                        }
                    }
                    Err(what) => {
                        corrupt.insert(key.clone());
                        self.emit(VaultEvent::IntegrityAlarm {
                            scope: Some(h.scope),
                            handle: Some(h.handle.clone()),
                            what,
                        });
                    }
                }
            }
            head_map.insert(key, h);
        }
        Ok((
            Live {
                keys: Arc::new(keys),
                vault: v,
                slots,
                heads: head_map,
                meta,
                corrupt,
                checkpoint_written,
                stale: false,
            },
            values,
        ))
    }

    /// Reads, verifies and opens the whole stored state under `mk`.
    pub(crate) async fn load_live(
        &self,
        mk: Key32,
        vault_id: VaultId,
        checkpoint_written: u64,
    ) -> Result<(Live, ScrubValues), LoadFail> {
        let rows = self.read_rows(vault_id).await.map_err(LoadFail::Error)?;
        let keys = Self::verify_rows(mk, vault_id, &rows).map_err(LoadFail::Quarantine)?;
        self.open_rows(keys, rows, checkpoint_written)
    }
}

/// Verified metadata of a version row.
pub(crate) fn meta_of(row: &VersionRecord) -> Meta {
    Meta {
        version: row.version,
        kind: row.kind,
        kind_param: row.kind_param.clone(),
        pins: row.pins.clone(),
        label: row.label.clone(),
        created_at_ms: row.created_at_ms,
    }
}
