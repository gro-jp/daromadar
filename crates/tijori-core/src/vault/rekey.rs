//! Rekey (spec 04 §4.6): a new MK, every current DEK re-wrapped in place (or, with `full`, re-encrypted as a new
//! version), slots re-wrapped, a new checkpoint key, optionally a new host root; one commit.

use std::sync::Arc;

use zeroize::Zeroizing;

use super::write::{CommitErr, Plan, RekeyPart};
use super::{Keys, Vault, derive_host};
use crate::crypto;
use crate::error::{IntegrityWhat, LimitWhat, StoreError, TijoriError};
use crate::events::CommitOp;
use crate::ids::{HostKeyLabel, SlotId};
use crate::kdf::Argon2Params;
use crate::records::{AadFields, AadPurpose, host_root_aad, secret_aad, slot_aad};
use crate::secret::SecretString;
use crate::slots::SlotKind;
use crate::store::RewrapVersion;

/// Rekey options.
#[derive(Default)]
pub struct RekeyOptions {
    /// Re-encrypt every current version as a new version with a fresh DEK (and destroy the old).
    pub full: bool,
    /// Draw a new host root, which changes every `derive_subkey` output.
    pub rotate_host_root: bool,
    /// Passphrase slots to keep, with their passphrase; other passphrase slots are dropped.
    pub passphrases: Vec<(SlotId, SecretString)>,
    /// With `rotate_host_root`: labels whose OLD sub-keys are returned.
    pub export_previous: Vec<HostKeyLabel>,
}

impl std::fmt::Debug for RekeyOptions {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "RekeyOptions {{ full: {}, rotate_host_root: {}, passphrases: {}, export_previous: {:?} }}",
            self.full,
            self.rotate_host_root,
            self.passphrases.len(),
            self.export_previous
        )
    }
}

/// Rekey result.
pub struct RekeyReport {
    /// The rekey commit's counter (also the new `checkpoint_key_since`).
    pub counter: u64,
    /// Versions re-wrapped in place.
    pub rewrapped: usize,
    /// Versions re-encrypted as new versions (`full`).
    pub reencrypted: usize,
    /// Slots kept (re-wrapped).
    pub slots_kept: Vec<SlotId>,
    /// Passphrase slots dropped.
    pub slots_dropped: Vec<SlotId>,
    /// With `rotate_host_root`: the old sub-key of every `export_previous` label, in list order.
    pub previous_subkeys: Vec<(HostKeyLabel, Zeroizing<[u8; 32]>)>,
}

impl std::fmt::Debug for RekeyReport {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let labels: Vec<&str> = self
            .previous_subkeys
            .iter()
            .map(|(l, _)| l.as_str())
            .collect();
        write!(
            f,
            "RekeyReport {{ counter: {}, rewrapped: {}, reencrypted: {}, slots_kept: {:?}, slots_dropped: {:?}, previous_subkeys: {labels:?} }}",
            self.counter, self.rewrapped, self.reencrypted, self.slots_kept, self.slots_dropped
        )
    }
}

impl Vault {
    /// Rekeys the vault (spec 04 §4.6). Refused with `CheckpointLagging` unless the checkpoint for the current
    /// counter is written, whatever `require_checkpoint` says.
    ///
    /// # Errors
    ///
    /// `CheckpointLagging`; `NotFound` (a passphrase for an unknown slot); `Limits(Slots)` (no slot would
    /// remain); `Keychain(_)`; `FeatureDisabled("age")`; `Integrity(_)`; state errors; `Store(_)` (nothing is
    /// applied when a re-wrap precondition fails).
    pub async fn rekey(&self, opts: RekeyOptions) -> Result<RekeyReport, TijoriError> {
        let _w = self.writer.lock().await;
        self.refresh_locked().await?;
        self.ensure_checkpoint()?;
        let (old, vault, heads, slots, corrupt) = self.with_live(|l| {
            (
                l.keys.clone(),
                l.vault.clone(),
                l.heads.clone(),
                l.slots.clone(),
                l.corrupt.clone(),
            )
        })?;
        let vid = vault.vault_id;
        for (id, _) in &opts.passphrases {
            if !slots
                .iter()
                .any(|s| s.slot_id == *id && s.kind == SlotKind::Passphrase)
            {
                return Err(TijoriError::NotFound);
            }
        }
        let entropy = &*self.deps.entropy;
        let mk2 = crypto::random_key(entropy)?;
        let host_root2 = if opts.rotate_host_root {
            crypto::random_key(entropy)?
        } else {
            Zeroizing::new(*old.host_root)
        };
        let previous_subkeys = if opts.rotate_host_root {
            opts.export_previous
                .iter()
                .map(|l| (l.clone(), derive_host(&old.host_root, &vid, l)))
                .collect()
        } else {
            Vec::new()
        };
        let keys2 = Keys::derive(mk2, &vid, host_root2);

        // Slots.
        let mut upsert_slots = Vec::new();
        let mut slots_kept = Vec::new();
        let mut slots_dropped = Vec::new();
        for s in &slots {
            match s.kind {
                SlotKind::Passphrase => {
                    match opts.passphrases.iter().find(|(id, _)| *id == s.slot_id) {
                        Some((_, pass)) => {
                            let costs = Argon2Params::decode(&s.params)
                                .map_err(|_| TijoriError::Integrity(IntegrityWhat::SlotBinding))?;
                            let p = Argon2Params {
                                salt: crypto::random::<32>(entropy)?.to_vec(),
                                ..costs
                            };
                            self.cfg.kdf_policy.check(&p)?;
                            let kek = self.deps.kdf.argon2id(&p, pass.expose().as_bytes()).await?;
                            let params = p.encode();
                            let nonce = crypto::random::<24>(entropy)?;
                            let wrapped_mk = crypto::seal(
                                &kek,
                                &nonce,
                                &slot_aad(&vid, &s.slot_id, s.kind as u8, &params),
                                keys2.mk.as_ref(),
                            )?;
                            let mut n = s.clone();
                            n.params = params;
                            n.wrap_nonce = Some(nonce);
                            n.wrapped_mk = wrapped_mk;
                            upsert_slots.push(n);
                            slots_kept.push(s.slot_id);
                        }
                        None => slots_dropped.push(s.slot_id),
                    }
                }
                SlotKind::Keychain => {
                    upsert_slots.push(self.rewrap_keychain_slot(&vid, s, &keys2.mk).await?);
                    slots_kept.push(s.slot_id);
                }
                #[cfg(feature = "age")]
                SlotKind::Age => {
                    let recipient = crate::slots::age_slot_recipient(&s.params)?;
                    let mut n = s.clone();
                    n.wrapped_mk = self.wrap_age(&vid, &s.slot_id, &keys2.mk, &recipient)?;
                    upsert_slots.push(n);
                    slots_kept.push(s.slot_id);
                }
                #[cfg(not(feature = "age"))]
                SlotKind::Age => return Err(TijoriError::FeatureDisabled("age")),
            }
        }
        if slots_kept.is_empty() {
            return Err(TijoriError::Limits(LimitWhat::Slots));
        }

        // Versions and heads.
        let mut plan = Plan {
            op: Some(CommitOp::Rekey),
            upsert_slots,
            delete_slots: slots_dropped.clone(),
            ..Plan::default()
        };
        let mut rewrapped = 0;
        let mut reencrypted = 0;
        for (key, h) in &heads {
            let mut head = h.clone();
            if !h.tombstoned && !corrupt.contains(key) {
                let row = self
                    .deps
                    .store
                    .get_version(vid, h.scope, &h.handle, h.current_version)
                    .await?;
                if opts.full {
                    let m = self
                        .open_version(&old, &vid, h, row.as_ref())
                        .map_err(TijoriError::Integrity)?;
                    let row = row.ok_or(TijoriError::Integrity(IntegrityWhat::VersionRow))?;
                    let v = h.current_version + 1;
                    let new = self.seal_version(
                        &keys2,
                        &vid,
                        h.scope,
                        &h.handle,
                        v,
                        (
                            row.kind,
                            row.kind_param.clone(),
                            row.pins.clone(),
                            row.label.clone(),
                        ),
                        &m,
                        vault.counter + 1,
                    )?;
                    plan.insert.push(new);
                    plan.destroy
                        .push((h.scope, h.handle.clone(), h.current_version));
                    head.current_version = v;
                    head.min_version = v;
                    reencrypted += 1;
                } else {
                    Self::check_row(h, row.as_ref()).map_err(TijoriError::Integrity)?;
                    let row = row.ok_or(TijoriError::Integrity(IntegrityWhat::VersionRow))?;
                    let dek = self
                        .unwrap_dek(&old, &vid, &h.scope, &h.handle, h.current_version, &row)
                        .map_err(TijoriError::Integrity)?;
                    let sealed = row
                        .sealed
                        .as_ref()
                        .ok_or(TijoriError::Integrity(IntegrityWhat::VersionRow))?;
                    let nonce = crypto::random::<24>(entropy)?;
                    let aad = secret_aad(
                        AadPurpose::DekWrap,
                        &AadFields {
                            vault: &vid,
                            scope: &h.scope,
                            handle: &h.handle,
                            version: h.current_version,
                            kind: row.kind,
                            kind_param: &row.kind_param,
                            pins: &row.pins,
                            label: &row.label,
                        },
                    );
                    plan.rewrap.push(RewrapVersion {
                        scope: h.scope,
                        handle: h.handle.clone(),
                        version: h.current_version,
                        expected_wrapped_dek: sealed.wrapped_dek.clone(),
                        dek_nonce: nonce,
                        wrapped_dek: crypto::seal(&keys2.kwk, &nonce, &aad, dek.as_ref())?,
                    });
                    rewrapped += 1;
                }
            }
            plan.heads.push(head);
        }
        let nonce = crypto::random::<24>(entropy)?;
        let host_root_ct = crypto::seal(
            &keys2.kwk,
            &nonce,
            &host_root_aad(&vid),
            keys2.host_root.as_ref(),
        )?;
        plan.rekey = Some(RekeyPart {
            keys: Arc::new(keys2),
            host_root_nonce: nonce,
            host_root_ct,
        });
        let counter = match self.commit_plan(plan).await {
            Ok(c) => c,
            Err(CommitErr::Retry) => {
                return Err(TijoriError::Store(StoreError::CounterMismatch {
                    actual: vault.counter,
                }));
            }
            Err(CommitErr::Fail(e)) => return Err(e),
        };
        Ok(RekeyReport {
            counter,
            rewrapped,
            reencrypted,
            slots_kept,
            slots_dropped,
            previous_subkeys,
        })
    }
}
