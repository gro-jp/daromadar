//! `init`, `unseal`, `refresh` and the checkpoint comparison (spec 04 §4, §5, §9.5).

use std::collections::BTreeMap;
use std::sync::Arc;

use zeroize::Zeroizing;

use super::load::{LOAD_ATTEMPTS, LoadFail, Rows};
use super::{Keys, Live, State, Vault};
use crate::crypto::{self, Key32};
use crate::error::{
    IntegrityWhat, KeychainErrorKind, LimitWhat, QuarantineReason, StoreError, TijoriError,
};
use crate::events::{CommitOp, UnsealFailReason, VaultEvent};
use crate::ids::{SlotId, VaultId};
use crate::kdf::Argon2Params;
use crate::records::{VaultRecord, decode_checkpoint, host_root_aad, slot_aad};
use crate::slots::{
    KEYCHAIN_SERVICE, KeySlotRecord, NewSlot, SlotKind, UnsealInput, UnsealOptions,
};
use crate::store::CommitBatch;

/// Result of `init`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InitReport {
    /// The new vault.
    pub vault_id: VaultId,
    /// Its first slot.
    pub slot_id: SlotId,
    /// Its counter (1).
    pub counter: u64,
}

/// Result of `unseal`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UnsealReport {
    /// The slot that opened.
    pub slot_id: SlotId,
    /// The vault counter after unseal.
    pub counter: u64,
    /// Whether a re-baseline commit was made.
    pub rebaselined: bool,
    /// Whether a catch-up checkpoint was written.
    pub catch_up_checkpoint: bool,
    /// Handles whose current version failed its integrity check.
    pub corrupt: usize,
}

/// Result of `refresh`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RefreshReport {
    /// The counter before.
    pub previous_counter: u64,
    /// The counter after.
    pub counter: u64,
}

/// Maximum key slots per vault.
pub(crate) const MAX_SLOTS: usize = 16;
/// Maximum slot label length.
const MAX_SLOT_LABEL: usize = 64;

/// What the checkpoint comparison decided.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum CkptOk {
    /// Same counter and digests.
    Current,
    /// The checkpoint lags the database; write a catch-up checkpoint.
    CatchUp,
}

/// The unseal comparison of spec 04 §9.5 (DB vault row `d`, checkpoint file `file`). Returns the checkpoint's
/// counter with the verdict.
pub(crate) fn compare_checkpoint(
    d: &VaultRecord,
    file: Option<&[u8]>,
) -> Result<(CkptOk, u64), (QuarantineReason, u64)> {
    let Some(file) = file else {
        return Err((QuarantineReason::CheckpointMissing, 0));
    };
    let Ok(c) = decode_checkpoint(file) else {
        return Err((QuarantineReason::CheckpointInvalid, 0));
    };
    if c.vault_id != d.vault_id {
        return Err((QuarantineReason::CheckpointInvalid, c.counter));
    }
    if !crypto::ed25519_verify(&d.checkpoint_pubkey, &c.body, &c.signature) {
        let lagged = d.checkpoint_prev_pubkey != [0u8; 32]
            && c.counter < d.checkpoint_key_since
            && crypto::ed25519_verify(&d.checkpoint_prev_pubkey, &c.body, &c.signature);
        return if lagged {
            Ok((CkptOk::CatchUp, c.counter))
        } else {
            Err((QuarantineReason::CheckpointInvalid, c.counter))
        };
    }
    if c.counter > d.counter
        || (c.counter == d.counter
            && (c.heads_digest != d.heads_digest || c.slots_digest != d.slots_digest))
    {
        return Err((QuarantineReason::RollbackDetected, c.counter));
    }
    if c.counter == d.counter {
        Ok((CkptOk::Current, c.counter))
    } else {
        Ok((CkptOk::CatchUp, c.counter))
    }
}

fn keychain_account(vault: &VaultId, slot: &SlotId) -> String {
    format!("{vault}/{slot}")
}

/// Why one slot did not open.
pub(super) struct SlotFail {
    pub(super) reason: UnsealFailReason,
    pub(super) err: TijoriError,
}

impl Vault {
    /// Builds a new key slot wrapping `mk`.
    pub(crate) async fn make_slot(
        &self,
        vault: &VaultId,
        mk: &Key32,
        new: NewSlot,
    ) -> Result<KeySlotRecord, TijoriError> {
        let slot_id = SlotId(self.deps.ids.new_id());
        let entropy = &*self.deps.entropy;
        let (kind, label, params, kek) = match new {
            NewSlot::Passphrase {
                label,
                passphrase,
                params,
            } => {
                let salt = crypto::random::<32>(entropy)?.to_vec();
                let p = match params {
                    Some(p) => Argon2Params { salt, ..p },
                    None => Argon2Params::defaults_with_salt(salt),
                };
                self.cfg.kdf_policy.check(&p)?;
                let kek = self
                    .deps
                    .kdf
                    .argon2id(&p, passphrase.expose().as_bytes())
                    .await?;
                (SlotKind::Passphrase, label, p.encode(), kek)
            }
            NewSlot::Keychain { label } => {
                let kc = self
                    .deps
                    .keychain
                    .as_ref()
                    .ok_or(TijoriError::Keychain(KeychainErrorKind::Unavailable))?;
                if label.len() > MAX_SLOT_LABEL {
                    return Err(TijoriError::Limits(LimitWhat::Label));
                }
                let key = crypto::random_key(entropy)?;
                kc.set(
                    KEYCHAIN_SERVICE,
                    &keychain_account(vault, &slot_id),
                    key.as_ref(),
                )
                .await
                .map_err(TijoriError::Keychain)?;
                (SlotKind::Keychain, label, Vec::new(), key)
            }
            #[cfg(feature = "age")]
            NewSlot::Age { label, recipient } => {
                if label.len() > MAX_SLOT_LABEL {
                    return Err(TijoriError::Limits(LimitWhat::Label));
                }
                let recipient = crate::age_crypt::AgeRecipient::parse(&recipient)?;
                return Ok(KeySlotRecord {
                    slot_id,
                    kind: SlotKind::Age,
                    label,
                    params: crate::slots::age_slot_params(&recipient),
                    wrap_nonce: None,
                    wrapped_mk: self.wrap_age(vault, &slot_id, mk, &recipient)?,
                    created_at_ms: self.now(),
                });
            }
            #[cfg(not(feature = "age"))]
            NewSlot::Age { .. } => return Err(TijoriError::FeatureDisabled("age")),
        };
        if label.len() > MAX_SLOT_LABEL {
            return Err(TijoriError::Limits(LimitWhat::Label));
        }
        let nonce = crypto::random::<24>(entropy)?;
        let wrapped_mk = crypto::seal(
            &kek,
            &nonce,
            &slot_aad(vault, &slot_id, kind as u8, &params),
            mk.as_ref(),
        )?;
        Ok(KeySlotRecord {
            slot_id,
            kind,
            label,
            params,
            wrap_nonce: Some(nonce),
            wrapped_mk,
            created_at_ms: self.now(),
        })
    }

    /// The age file of an age slot: the slot plaintext encrypted to `recipient` (spec 04 §4.4).
    #[cfg(feature = "age")]
    pub(crate) fn wrap_age(
        &self,
        vault: &VaultId,
        slot: &SlotId,
        mk: &Key32,
        recipient: &crate::age_crypt::AgeRecipient,
    ) -> Result<Vec<u8>, TijoriError> {
        let pt = crate::slots::age_slot_plaintext(vault, slot, mk);
        crate::age_crypt::seal_to(recipient, &pt)
    }

    /// Opens an age slot with an identity: a decrypt failure is a bad credential; a plaintext that names another
    /// vault or slot is `Integrity(SlotBinding)` (spec 04 §4.4).
    #[cfg(feature = "age")]
    fn open_age_slot(
        vault: &VaultId,
        slot: &KeySlotRecord,
        identity: &crate::secret::SecretString,
    ) -> Result<Key32, SlotFail> {
        let bad = || SlotFail {
            reason: UnsealFailReason::AgeDecrypt,
            err: TijoriError::BadCredential,
        };
        let id = crate::age_crypt::AgeIdentity::parse(identity).map_err(|_| bad())?;
        let pt =
            crate::age_crypt::open_with(id.inner(), &slot.wrapped_mk, 256).map_err(|_| bad())?;
        crate::slots::age_slot_mk(&pt, vault, &slot.slot_id).ok_or(SlotFail {
            reason: UnsealFailReason::SlotCorrupt,
            err: TijoriError::Integrity(IntegrityWhat::SlotBinding),
        })
    }

    /// Re-wraps `mk` into an existing keychain slot (rekey).
    pub(crate) async fn rewrap_keychain_slot(
        &self,
        vault: &VaultId,
        slot: &KeySlotRecord,
        mk: &Key32,
    ) -> Result<KeySlotRecord, TijoriError> {
        let kc = self
            .deps
            .keychain
            .as_ref()
            .ok_or(TijoriError::Keychain(KeychainErrorKind::Unavailable))?;
        let key = kc
            .get(KEYCHAIN_SERVICE, &keychain_account(vault, &slot.slot_id))
            .await
            .map_err(TijoriError::Keychain)?
            .ok_or(TijoriError::Keychain(KeychainErrorKind::Unavailable))?;
        let key: [u8; 32] = key
            .as_slice()
            .try_into()
            .map_err(|_| TijoriError::Keychain(KeychainErrorKind::Platform))?;
        let key = Zeroizing::new(key);
        let nonce = crypto::random::<24>(&*self.deps.entropy)?;
        let wrapped_mk = crypto::seal(
            &key,
            &nonce,
            &slot_aad(vault, &slot.slot_id, slot.kind as u8, &slot.params),
            mk.as_ref(),
        )?;
        Ok(KeySlotRecord {
            wrap_nonce: Some(nonce),
            wrapped_mk,
            ..slot.clone()
        })
    }

    /// Deletes a keychain slot's item (best effort).
    pub(crate) async fn forget_keychain_item(&self, vault: &VaultId, slot: &SlotId) {
        if let Some(kc) = &self.deps.keychain {
            let _ = kc
                .delete(KEYCHAIN_SERVICE, &keychain_account(vault, slot))
                .await;
        }
    }

    /// Creates the vault with its first slot (spec 04 §5, `Uninitialized → Unsealed`).
    ///
    /// # Errors
    ///
    /// `AlreadyInitialized`; slot errors (`KdfParamsOutOfBounds`, `Keychain(_)`, `FeatureDisabled("age")`,
    /// `Limits(Label)`); `Store(_)`; `Entropy`.
    pub async fn init(&self, first: NewSlot) -> Result<InitReport, TijoriError> {
        let _w = self.writer.lock().await;
        let vid = {
            let inner = self.inner();
            if !matches!(inner.state, State::Uninitialized) {
                return Err(TijoriError::AlreadyInitialized);
            }
            inner.vault_id
        };
        let vid = vid.unwrap_or_else(|| VaultId(self.deps.ids.new_id()));
        let entropy = &*self.deps.entropy;
        let mk = crypto::random_key(entropy)?;
        let host_root = crypto::random_key(entropy)?;
        let slot = self.make_slot(&vid, &mk, first).await?;
        let keys = Keys::derive(mk, &vid, host_root);
        let nonce = crypto::random::<24>(entropy)?;
        let host_root_ct = crypto::seal(
            &keys.kwk,
            &nonce,
            &host_root_aad(&vid),
            keys.host_root.as_ref(),
        )?;
        let now = self.now();
        let rec = VaultRecord {
            vault_id: vid,
            format_version: 1,
            counter: 1,
            heads_digest: [0; 32],
            slots_digest: [0; 32],
            checkpoint_pubkey: keys.checkpoint_pubkey(),
            checkpoint_prev_pubkey: [0; 32],
            checkpoint_key_since: 1,
            host_root_nonce: nonce,
            host_root_ct,
            created_at_ms: now,
            updated_at_ms: now,
            mac: [0; 32],
        };
        let rec = Self::seal_record(&keys, rec, std::iter::empty(), std::iter::once(&slot));
        let (ckpt, file) = self.make_checkpoint(&keys, &rec);
        if let Err(e) = self
            .deps
            .store
            .create_vault(&rec, std::slice::from_ref(&slot), &ckpt)
            .await
        {
            if slot.kind == SlotKind::Keychain {
                self.forget_keychain_item(&vid, &slot.slot_id).await;
            }
            return Err(match e {
                crate::error::StoreError::AlreadyExists => TijoriError::AlreadyInitialized,
                e => TijoriError::Store(e),
            });
        }
        {
            let mut inner = self.inner();
            inner.vault_id = Some(vid);
            inner.state = State::Unsealed(Box::new(Live {
                keys: Arc::new(keys),
                vault: rec,
                slots: vec![slot.clone()],
                heads: BTreeMap::new(),
                meta: BTreeMap::new(),
                corrupt: Default::default(),
                checkpoint_written: 0,
                stale: false,
            }));
        }
        self.scrubber.set_vault_values(BTreeMap::new());
        self.emit(VaultEvent::Committed {
            counter: 1,
            op: CommitOp::Init,
            scope: None,
            handle: None,
            version: None,
            previous_version: None,
        });
        self.write_checkpoint_file(vid, 1, &file);
        Ok(InitReport {
            vault_id: vid,
            slot_id: slot.slot_id,
            counter: 1,
        })
    }

    /// Opens one slot with the input; the MK on success.
    pub(super) async fn open_slot(
        &self,
        vault: &VaultId,
        slot: &KeySlotRecord,
        input: &UnsealInput,
    ) -> Result<Key32, SlotFail> {
        let fail = |reason, err| SlotFail { reason, err };
        let bad = || fail(UnsealFailReason::BadCredential, TijoriError::BadCredential);
        if let UnsealInput::Age { identity, .. } = input {
            #[cfg(feature = "age")]
            return Self::open_age_slot(vault, slot, identity);
            #[cfg(not(feature = "age"))]
            {
                let _ = identity;
                return Err(fail(
                    UnsealFailReason::AgeDecrypt,
                    TijoriError::FeatureDisabled("age"),
                ));
            }
        }
        let Some(nonce) = slot.wrap_nonce else {
            return Err(fail(
                UnsealFailReason::SlotCorrupt,
                TijoriError::Integrity(IntegrityWhat::SlotBinding),
            ));
        };
        let kek: Key32 = match input {
            UnsealInput::Passphrase { passphrase, .. } => {
                let Ok(p) = Argon2Params::decode(&slot.params) else {
                    return Err(fail(
                        UnsealFailReason::SlotCorrupt,
                        TijoriError::Integrity(IntegrityWhat::SlotBinding),
                    ));
                };
                if self.cfg.kdf_policy.check(&p).is_err() {
                    return Err(fail(
                        UnsealFailReason::KdfParamsOutOfBounds,
                        TijoriError::KdfParamsOutOfBounds,
                    ));
                }
                self.deps
                    .kdf
                    .argon2id(&p, passphrase.expose().as_bytes())
                    .await
                    .map_err(|e| fail(UnsealFailReason::KdfParamsOutOfBounds, e))?
            }
            UnsealInput::Keychain { .. } => {
                let unavailable = |k| {
                    fail(
                        UnsealFailReason::KeychainUnavailable,
                        TijoriError::Keychain(k),
                    )
                };
                let kc = self
                    .deps
                    .keychain
                    .as_ref()
                    .ok_or_else(|| unavailable(KeychainErrorKind::Unavailable))?;
                let item = kc
                    .get(KEYCHAIN_SERVICE, &keychain_account(vault, &slot.slot_id))
                    .await
                    .map_err(unavailable)?
                    .ok_or_else(bad)?;
                let key: [u8; 32] = item.as_slice().try_into().map_err(|_| bad())?;
                Zeroizing::new(key)
            }
            UnsealInput::Age { .. } => return Err(bad()),
        };
        crypto::open_key(
            &kek,
            &nonce,
            &slot_aad(vault, &slot.slot_id, slot.kind as u8, &slot.params),
            &slot.wrapped_mk,
        )
        .ok_or_else(bad)
    }

    pub(super) fn throttle(&self) -> Result<(), TijoriError> {
        let inner = self.inner();
        let after = self.cfg.unseal_backoff_after;
        if inner.failures < after {
            return Ok(());
        }
        let exp = (inner.failures - after).min(6);
        let wait: i64 = (1000i64 << exp).min(60_000);
        let elapsed = self.now().saturating_sub(inner.last_failure_ms);
        if elapsed < wait {
            return Err(TijoriError::UnsealThrottled {
                retry_after_ms: u64::try_from(wait - elapsed).unwrap_or(0),
            });
        }
        Ok(())
    }

    pub(super) fn record_failure(&self) {
        let now = self.now();
        let mut inner = self.inner();
        inner.failures = inner.failures.saturating_add(1);
        inner.last_failure_ms = now;
    }

    /// Unseals (spec 04 §5): opens a slot, verifies the vault MAC, slot digest, every head MAC and the
    /// checkpoint, opens every current version and arms the scrubber. With `accept_rollback` or
    /// `accept_missing_checkpoint` (passphrase or age slots only) a detected rollback, an invalid or a missing
    /// checkpoint is accepted by a re-baseline commit.
    ///
    /// # Errors
    ///
    /// `Uninitialized`; `UnsealThrottled`; `BadCredential`; `KdfParamsOutOfBounds`; `Keychain(_)`;
    /// `Integrity(SlotBinding)`; `Quarantined(_)`; `Unsupported` when already unsealed or more than four
    /// passphrase slots exist and none is named; `Store(_)`.
    pub async fn unseal(
        &self,
        input: UnsealInput,
        opts: UnsealOptions,
    ) -> Result<UnsealReport, TijoriError> {
        let _w = self.writer.lock().await;
        let vid = {
            let inner = self.inner();
            match &inner.state {
                State::Uninitialized => return Err(TijoriError::Uninitialized),
                State::Unsealed(_) => {
                    return Err(TijoriError::Unsupported("vault is already unsealed"));
                }
                // §5: only an accepting unseal through a passphrase or age slot leaves quarantine; anything
                // else, the keychain slot included, keeps it.
                State::Quarantined(r)
                    if !(opts.accept_rollback || opts.accept_missing_checkpoint)
                        || input.kind() == SlotKind::Keychain =>
                {
                    return Err(TijoriError::Quarantined(*r));
                }
                _ => {}
            }
            inner.vault_id.ok_or(TijoriError::Uninitialized)?
        };
        self.throttle()?;
        // An identity text that does not parse never reaches a slot: no failure is counted.
        #[cfg(feature = "age")]
        if let UnsealInput::Age { identity, .. } = &input {
            crate::age_crypt::AgeIdentity::parse(identity)?;
        }
        let slots = self.deps.store.list_slots(vid).await?;
        let (mut mk, mut slot) = self.open_any_slot(vid, &slots, &input).await?;
        // Verify every MAC and digest, then compare the checkpoint, and only then decrypt payloads: a rolled-back
        // or tampered database is quarantined without opening any of its secrets (spec 04 §5, spec 14 INV-04).
        // Everything compared comes from one settled view (decision 41): the slot that opened must be in the
        // consistent row read unchanged, and a failed checkpoint comparison counts only while the store counter
        // still equals the read's. A commit of another process in between is read again, never quarantined.
        for _ in 0..LOAD_ATTEMPTS {
            let rows = self.read_rows(vid).await?;
            if !rows.slots.contains(&slot) {
                // A rekey, passphrase change or slot removal committed after the slot list: open the slot again
                // from this read, so the key and the rows belong to the same state.
                (mk, slot) = self.open_any_slot(vid, &rows.slots, &input).await?;
            }
            let keys = match Self::verify_rows(Zeroizing::new(*mk), vid, &rows) {
                Ok(k) => k,
                Err(r) => return Err(self.quarantine(r, 0, 0)),
            };
            let Some(db) = rows.vault.as_ref() else {
                return Err(self.quarantine(QuarantineReason::VaultMacInvalid, 0, 0));
            };
            let file = self
                .deps
                .checkpoints
                .read(vid)
                .map_err(TijoriError::Store)?;
            let verdict = compare_checkpoint(db, file.as_deref());
            // A checkpoint file is written only after its commit (§9.5), so a file newer than the read comes with
            // a higher store counter.
            if verdict.is_err() && self.deps.store.counter(vid).await? != Some(db.counter) {
                continue;
            }
            return self
                .settled_unseal(vid, &slot, opts, keys, rows, verdict)
                .await;
        }
        Err(TijoriError::Store(StoreError::Backend(
            "the vault changed during every read".to_owned(),
        )))
    }

    /// Opens the first slot of `slots` that the input opens (spec 04 §5: slots of the input's kind in
    /// `created_at_ms` order, at most four passphrase slots unless one is named); the MK and the slot row.
    async fn open_any_slot(
        &self,
        vid: VaultId,
        slots: &[KeySlotRecord],
        input: &UnsealInput,
    ) -> Result<(Key32, KeySlotRecord), TijoriError> {
        let kind = input.kind();
        let mut candidates: Vec<&KeySlotRecord> = slots
            .iter()
            .filter(|s| s.kind == kind && input.slot().is_none_or(|id| id == s.slot_id))
            .collect();
        candidates.sort_by_key(|s| (s.created_at_ms, s.slot_id));
        if candidates.is_empty() {
            return Err(TijoriError::BadCredential);
        }
        if kind == SlotKind::Passphrase && candidates.len() > 4 {
            return Err(TijoriError::Unsupported(
                "more than four passphrase slots: name the slot",
            ));
        }
        let mut last_err = TijoriError::BadCredential;
        let mut any_bad = false;
        for s in candidates {
            match self.open_slot(&vid, s, input).await {
                Ok(mk) => {
                    self.inner().failures = 0;
                    return Ok((mk, s.clone()));
                }
                Err(f) => {
                    if f.reason == UnsealFailReason::BadCredential {
                        any_bad = true;
                    }
                    if !matches!(f.err, TijoriError::FeatureDisabled(_)) {
                        self.emit(VaultEvent::UnsealFailed {
                            slot_id: s.slot_id,
                            slot_kind: s.kind,
                            reason: f.reason,
                        });
                    }
                    last_err = f.err;
                }
            }
        }
        if matches!(last_err, TijoriError::FeatureDisabled(_)) {
            return Err(last_err);
        }
        self.record_failure();
        Err(if any_bad {
            TijoriError::BadCredential
        } else {
            last_err
        })
    }

    /// The rest of `unseal` on a settled view: quarantine or re-baseline per the checkpoint verdict, then open
    /// every current version and arm the scrubber.
    async fn settled_unseal(
        &self,
        vid: VaultId,
        slot: &KeySlotRecord,
        opts: UnsealOptions,
        keys: Keys,
        rows: Rows,
        verdict: Result<(CkptOk, u64), (QuarantineReason, u64)>,
    ) -> Result<UnsealReport, TijoriError> {
        let (slot_id, slot_kind) = (slot.slot_id, slot.kind);
        // `verify_rows` refused a read without a vault row.
        let db_counter = rows.vault.as_ref().map_or(0, |v| v.counter);
        let rebaseline = match verdict {
            Ok((CkptOk::Current, c)) => Err((c, false)),
            Ok((CkptOk::CatchUp, c)) => Err((c, true)),
            Err((reason, c)) => {
                let acceptable = slot_kind != SlotKind::Keychain
                    && match reason {
                        QuarantineReason::RollbackDetected
                        | QuarantineReason::CheckpointInvalid => opts.accept_rollback,
                        QuarantineReason::CheckpointMissing => opts.accept_missing_checkpoint,
                        _ => false,
                    };
                // The checkpoint's counter is not authenticated when its signature failed; a value at the top of
                // the range cannot be re-baselined above, so it stays quarantined.
                let new_counter = db_counter.max(c).checked_add(1);
                match new_counter.filter(|_| acceptable) {
                    Some(n) => Ok(n),
                    None => return Err(self.quarantine(reason, db_counter, c)),
                }
            }
        };
        let (mut live, values) = match self.open_rows(keys, rows, 0) {
            Ok(x) => x,
            Err(LoadFail::Error(e)) => return Err(e),
            Err(LoadFail::Quarantine(r)) => return Err(self.quarantine(r, 0, 0)),
        };
        let keys = live.keys.clone();
        let mut report = UnsealReport {
            slot_id,
            counter: db_counter,
            rebaselined: false,
            catch_up_checkpoint: false,
            corrupt: live.corrupt.len(),
        };
        let catch_up = match rebaseline {
            Err((c, catch_up)) => {
                live.checkpoint_written = c;
                catch_up
            }
            Ok(new_counter) => {
                let mut v = live.vault.clone();
                v.counter = new_counter;
                v.updated_at_ms = self.now();
                let v = Self::seal_record(&keys, v, live.heads.values(), live.slots.iter());
                let (ckpt, file) = self.make_checkpoint(&keys, &v);
                let batch = CommitBatch {
                    vault: v.clone(),
                    upsert_heads: Vec::new(),
                    insert_versions: Vec::new(),
                    destroy_versions: Vec::new(),
                    rewrap_versions: Vec::new(),
                    upsert_slots: Vec::new(),
                    delete_slots: Vec::new(),
                    checkpoint: ckpt,
                };
                self.deps.store.commit(vid, db_counter, &batch).await?;
                live.vault = v;
                live.checkpoint_written = 0;
                self.inner().state = State::Unsealed(Box::new(live));
                self.scrubber.set_vault_values(values);
                self.emit(VaultEvent::Committed {
                    counter: new_counter,
                    op: CommitOp::Rebaseline,
                    scope: None,
                    handle: None,
                    version: None,
                    previous_version: None,
                });
                self.emit(VaultEvent::RollbackAccepted {
                    counter: new_counter,
                });
                self.write_checkpoint_file(vid, new_counter, &file);
                self.emit(VaultEvent::Unsealed { slot_id, slot_kind });
                report.counter = new_counter;
                report.rebaselined = true;
                return Ok(report);
            }
        };
        self.inner().state = State::Unsealed(Box::new(live));
        self.scrubber.set_vault_values(values);
        if catch_up {
            let v = self.with_live(|l| l.vault.clone())?;
            let (_, file) = self.make_checkpoint(&keys, &v);
            report.catch_up_checkpoint = self.write_checkpoint_file(vid, v.counter, &file);
        }
        self.emit(VaultEvent::Unsealed { slot_id, slot_kind });
        Ok(report)
    }

    /// Re-reads the store when its counter moved, or when the reload after one of this process's commits failed
    /// (spec 04 §5): re-verifies the vault MAC, heads and slot digest and rebuilds the scrubber; a lower counter or
    /// a failed check on a consistent read quarantines.
    ///
    /// # Errors
    ///
    /// `Sealed`, `Quarantined(_)`, `Uninitialized`, `Store(_)`.
    pub async fn refresh(&self) -> Result<RefreshReport, TijoriError> {
        let _w = self.writer.lock().await;
        self.refresh_locked().await
    }

    /// `refresh` with the writer lock already held.
    pub(crate) async fn refresh_locked(&self) -> Result<RefreshReport, TijoriError> {
        let (vid, cached, keys, written, stale) = self.with_live(|l| {
            (
                l.vault.vault_id,
                l.vault.counter,
                l.keys.clone(),
                l.checkpoint_written,
                l.stale,
            )
        })?;
        let stored = self.deps.store.counter(vid).await?;
        let Some(stored) = stored else {
            return Err(self.quarantine(QuarantineReason::VaultMacInvalid, 0, cached));
        };
        if stored == cached && !stale {
            return Ok(RefreshReport {
                previous_counter: cached,
                counter: cached,
            });
        }
        if stored < cached {
            return Err(self.quarantine(QuarantineReason::RollbackDetected, stored, cached));
        }
        let mk = Zeroizing::new(*keys.mk);
        drop(keys);
        let (live, values) = match self.load_live(mk, vid, written).await {
            Ok(x) => x,
            Err(LoadFail::Error(e)) => return Err(e),
            Err(LoadFail::Quarantine(r)) => return Err(self.quarantine(r, stored, cached)),
        };
        if live.vault.counter < cached {
            return Err(self.quarantine(
                QuarantineReason::RollbackDetected,
                live.vault.counter,
                cached,
            ));
        }
        let counter = live.vault.counter;
        {
            let mut inner = self.inner();
            if !matches!(inner.state, State::Unsealed(_)) {
                return Err(Self::state_error(&inner.state));
            }
            inner.state = State::Unsealed(Box::new(live));
        }
        self.scrubber.set_vault_values(values);
        Ok(RefreshReport {
            previous_counter: cached,
            counter,
        })
    }

    /// §11.2 step 2: compares the store counter with the cached one and refreshes (or quarantines) when they
    /// differ.
    pub(crate) async fn sync(&self) -> Result<(), TijoriError> {
        let (vid, cached, stale) =
            self.with_live(|l| (l.vault.vault_id, l.vault.counter, l.stale))?;
        if !stale && self.deps.store.counter(vid).await? == Some(cached) {
            return Ok(());
        }
        let _w = self.writer.lock().await;
        self.refresh_locked().await.map(|_| ())
    }

    /// Writes the checkpoint for the current counter if it is not written yet.
    ///
    /// # Errors
    ///
    /// `CheckpointLagging` when the write fails; state errors.
    pub async fn write_checkpoint(&self) -> Result<u64, TijoriError> {
        let _w = self.writer.lock().await;
        self.ensure_checkpoint()
    }

    /// Checkpoint for the current counter, written now if needed.
    pub(crate) fn ensure_checkpoint(&self) -> Result<u64, TijoriError> {
        let (keys, v, written) =
            self.with_live(|l| (l.keys.clone(), l.vault.clone(), l.checkpoint_written))?;
        if written >= v.counter {
            return Ok(v.counter);
        }
        let (_, file) = self.make_checkpoint(&keys, &v);
        if self.write_checkpoint_file(v.vault_id, v.counter, &file) {
            Ok(v.counter)
        } else {
            Err(TijoriError::CheckpointLagging)
        }
    }
}
