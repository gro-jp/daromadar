//! Rekey and host sub-key tests (spec 04 §4.6, §6).

use std::sync::Arc;

use super::*;
use crate::crypto;
use crate::error::{LimitWhat, QuarantineReason, StoreError};
use crate::events::SealMode;
use crate::ids::{HostKeyLabel, SlotId};
use crate::records::{CheckpointRecord, HeadRecord, VaultRecord, VersionRecord, decode_checkpoint};
use crate::slots::KeySlotRecord;
use crate::store::{CheckpointStore, CommitBatch, VaultStore};
use crate::vault::RekeyOptions;

fn label(s: &str) -> HostKeyLabel {
    HostKeyLabel::parse(s).unwrap()
}

fn keep(v: &Vault) -> Vec<(SlotId, SecretString)> {
    let slots = v.with_live(|l| l.slots.clone()).unwrap();
    slots
        .iter()
        .filter(|s| s.kind == crate::slots::SlotKind::Passphrase)
        .map(|s| (s.slot_id, secret(PASS)))
        .collect()
}

#[tokio::test]
async fn host_key_label_validation_and_sealed_subkey() {
    let fx = Fx::new();
    let v = fx.init().await;
    for ok in [
        "example.audit-checkpoint/v1",
        "daromadar.audit-checkpoint-sign/v1",
        "daromadar.control-mac/v1",
    ] {
        assert!(v.derive_subkey(&label(ok)).is_ok());
    }
    assert!(HostKeyLabel::parse("daromadar.audit.checkpoint-sign.v1").is_err());
    v.seal(SealMode::KeepScrubber);
    assert_eq!(
        v.derive_subkey(&label("a/v1")).unwrap_err(),
        TijoriError::Sealed
    );
}

#[tokio::test]
async fn host_subkey_stable_across_rekey() {
    let fx = Fx::new();
    let v = fx.init().await;
    let l = label("example.audit-checkpoint/v1");
    let before = v.derive_subkey(&l).unwrap();
    let r = v
        .rekey(RekeyOptions {
            passphrases: keep(&v),
            ..RekeyOptions::default()
        })
        .await
        .unwrap();
    assert!(r.previous_subkeys.is_empty());
    assert_eq!(*v.derive_subkey(&l).unwrap(), *before);
    let other = v.derive_subkey(&label("other/v1")).unwrap();
    assert_ne!(*other, *before);
}

#[tokio::test]
async fn host_subkey_changes_on_rotate_host_root() {
    let fx = Fx::new();
    let v = fx.init().await;
    let l = label("example.audit-checkpoint/v1");
    let before = v.derive_subkey(&l).unwrap();
    v.rekey(RekeyOptions {
        rotate_host_root: true,
        passphrases: keep(&v),
        ..RekeyOptions::default()
    })
    .await
    .unwrap();
    assert_ne!(*v.derive_subkey(&l).unwrap(), *before);
    // The new host root survives a re-open.
    let after = v.derive_subkey(&l).unwrap();
    v.seal(SealMode::Full);
    unseal(&v, PASS).await.unwrap();
    assert_eq!(*v.derive_subkey(&l).unwrap(), *after);
}

#[tokio::test]
async fn rekey_exports_previous_subkeys() {
    let fx = Fx::new();
    let v = fx.init().await;
    let audit = label("daromadar.audit-checkpoint-sign/v1");
    let control = label("daromadar.control-mac/v1");
    let old_audit = v.derive_subkey(&audit).unwrap();
    let old_control = v.derive_subkey(&control).unwrap();
    let mac = crypto::hmac256(&old_control, b"control row");
    // Without rotate_host_root the list is ignored.
    let r = v
        .rekey(RekeyOptions {
            passphrases: keep(&v),
            export_previous: vec![audit.clone()],
            ..RekeyOptions::default()
        })
        .await
        .unwrap();
    assert!(r.previous_subkeys.is_empty());
    let r = v
        .rekey(RekeyOptions {
            rotate_host_root: true,
            passphrases: keep(&v),
            export_previous: vec![audit.clone(), control.clone()],
            ..RekeyOptions::default()
        })
        .await
        .unwrap();
    assert_eq!(r.previous_subkeys.len(), 2);
    assert_eq!(r.previous_subkeys[0].0, audit);
    assert_eq!(r.previous_subkeys[1].0, control);
    assert_eq!(*r.previous_subkeys[0].1, *old_audit);
    assert_eq!(*r.previous_subkeys[1].1, *old_control);
    assert_ne!(*v.derive_subkey(&audit).unwrap(), *old_audit);
    let new_control = v.derive_subkey(&control).unwrap();
    assert_ne!(*new_control, *old_control);
    assert!(crypto::hmac256_verify(
        &r.previous_subkeys[1].1,
        b"control row",
        &mac
    ));
    assert!(!crypto::hmac256_verify(&new_control, b"control row", &mac));
    // The report's Debug shows labels, never key bytes.
    let dbg = format!("{r:?}");
    assert!(dbg.contains("daromadar.control-mac/v1"));
    assert!(!dbg.contains(&format!("{:?}", &old_control[..4])));
}

#[tokio::test]
async fn rekey_plain_rewraps_in_place() {
    let fx = Fx::new();
    let v = fx.init().await;
    let vid = Fx::vid(&v);
    put_bearer(&v, "a", "secret-token-a1", "https://a.example").await;
    put_bearer(&v, "b", "secret-token-b1", "https://a.example").await;
    v.delete(sc(1), &h("b"), None).await.unwrap();
    let old_keys = v.with_live(|l| l.keys.clone()).unwrap();
    let before = fx
        .store
        .get_version(vid, sc(1), &h("a"), 1)
        .await
        .unwrap()
        .unwrap();
    let sub = v.derive_subkey(&label("x/v1")).unwrap();
    let r = v
        .rekey(RekeyOptions {
            passphrases: keep(&v),
            ..RekeyOptions::default()
        })
        .await
        .unwrap();
    assert_eq!((r.rewrapped, r.reencrypted), (1, 0));
    let after = fx
        .store
        .get_version(vid, sc(1), &h("a"), 1)
        .await
        .unwrap()
        .unwrap();
    let (b, a) = (before.sealed.unwrap(), after.sealed.clone().unwrap());
    assert_eq!(
        (a.payload_nonce, &a.payload_ct),
        (b.payload_nonce, &b.payload_ct)
    );
    assert_ne!(a.wrapped_dek, b.wrapped_dek);
    assert_ne!(a.dek_nonce, b.dek_nonce);
    assert_eq!(after.version, 1);
    // The old MK can no longer unwrap.
    assert!(
        v.unwrap_dek(&old_keys, &vid, &sc(1), &h("a"), 1, &after)
            .is_err()
    );
    assert_eq!(*v.derive_subkey(&label("x/v1")).unwrap(), *sub);
    assert_eq!(
        header(&v, "a", "https://a.example/").await.unwrap(),
        "Bearer secret-token-a1"
    );
    // The vault row carries the previous checkpoint key and the counter it changed at.
    let row = fx.store.load_vault(vid).await.unwrap().unwrap();
    assert_eq!(row.checkpoint_key_since, r.counter);
    assert_ne!(row.checkpoint_prev_pubkey, [0; 32]);
    assert_eq!(row.checkpoint_prev_pubkey, old_keys.checkpoint_pubkey());
    v.seal(SealMode::Full);
    let v2 = fx.reopen().await;
    assert_eq!(
        header(&v2, "a", "https://a.example/").await.unwrap(),
        "Bearer secret-token-a1"
    );
}

/// A store that tampers a version's `wrapped_dek` right before a commit that rewraps it.
struct TamperOnRewrap(Arc<MemVaultStore>);

#[async_trait::async_trait]
impl VaultStore for TamperOnRewrap {
    async fn load_vault(&self, v: VaultId) -> Result<Option<VaultRecord>, StoreError> {
        self.0.load_vault(v).await
    }
    async fn counter(&self, v: VaultId) -> Result<Option<u64>, StoreError> {
        self.0.counter(v).await
    }
    async fn create_vault(
        &self,
        r: &VaultRecord,
        s: &[KeySlotRecord],
        c: &CheckpointRecord,
    ) -> Result<(), StoreError> {
        self.0.create_vault(r, s, c).await
    }
    async fn list_vaults(&self) -> Result<Vec<VaultId>, StoreError> {
        self.0.list_vaults().await
    }
    async fn list_slots(&self, v: VaultId) -> Result<Vec<KeySlotRecord>, StoreError> {
        self.0.list_slots(v).await
    }
    async fn list_heads(&self, v: VaultId) -> Result<Vec<HeadRecord>, StoreError> {
        self.0.list_heads(v).await
    }
    async fn get_version(
        &self,
        v: VaultId,
        s: ScopeId,
        h: &Handle,
        n: u32,
    ) -> Result<Option<VersionRecord>, StoreError> {
        self.0.get_version(v, s, h, n).await
    }
    async fn list_versions(
        &self,
        v: VaultId,
        s: ScopeId,
        h: &Handle,
    ) -> Result<Vec<VersionRecord>, StoreError> {
        self.0.list_versions(v, s, h).await
    }
    async fn commit(&self, v: VaultId, expected: u64, b: &CommitBatch) -> Result<(), StoreError> {
        if let Some(rw) = b.rewrap_versions.first() {
            self.0
                .tamper_version(v, rw.scope, &rw.handle, rw.version, |r| {
                    r.as_mut().unwrap().sealed.as_mut().unwrap().wrapped_dek[0] ^= 1;
                })
                .await;
        }
        self.0.commit(v, expected, b).await
    }
}

#[tokio::test]
async fn rekey_plain_rewrap_precondition_fails_whole_batch() {
    let fx = Fx::new();
    let v = fx.init().await;
    put_bearer(&v, "a", "secret-token-a1", "https://a.example").await;
    let vid = Fx::vid(&v);
    let mut deps = fx.deps();
    deps.store = Arc::new(TamperOnRewrap(fx.store.clone()));
    let v2 = Vault::open(Fx::cfg(), deps).await.unwrap();
    unseal(&v2, PASS).await.unwrap();
    let row_before = fx.store.load_vault(vid).await.unwrap().unwrap();
    let r = v2
        .rekey(RekeyOptions {
            passphrases: keep(&v2),
            ..RekeyOptions::default()
        })
        .await;
    assert!(
        matches!(r, Err(TijoriError::Store(StoreError::Corrupt(_)))),
        "{r:?}"
    );
    assert_eq!(fx.store.load_vault(vid).await.unwrap().unwrap(), row_before);
}

#[tokio::test]
async fn rekey_full_reencrypts_as_new_versions() {
    let fx = Fx::new();
    let v = fx.init().await;
    let vid = Fx::vid(&v);
    put_bearer(&v, "a", "secret-token-a1", "https://a.example").await;
    let r = v
        .rekey(RekeyOptions {
            full: true,
            passphrases: keep(&v),
            ..RekeyOptions::default()
        })
        .await
        .unwrap();
    assert_eq!((r.rewrapped, r.reencrypted), (0, 1));
    assert!(
        fx.store
            .get_version(vid, sc(1), &h("a"), 1)
            .await
            .unwrap()
            .unwrap()
            .sealed
            .is_none()
    );
    assert_eq!(v.describe(sc(1), &h("a")).await.unwrap().current_version, 2);
    assert_eq!(
        header(&v, "a", "https://a.example/").await.unwrap(),
        "Bearer secret-token-a1"
    );
}

#[tokio::test]
async fn rekey_slot_handling() {
    let fx = Fx::new();
    let v = fx.init().await;
    let kc = v
        .add_slot(NewSlot::Keychain {
            label: "kc".to_owned(),
        })
        .await
        .unwrap();
    let extra = v
        .add_slot(NewSlot::Passphrase {
            label: "extra".to_owned(),
            passphrase: "extra passphrase".into(),
            params: Some(test_params()),
        })
        .await
        .unwrap();
    let main = v
        .list_slots()
        .await
        .unwrap()
        .iter()
        .find(|s| s.label == "main")
        .unwrap()
        .slot_id;
    assert_eq!(
        v.rekey(RekeyOptions {
            passphrases: vec![(kc, secret("x"))],
            ..RekeyOptions::default()
        })
        .await
        .unwrap_err(),
        TijoriError::NotFound
    );
    // Only `main` is kept among the passphrase slots; the keychain slot is re-wrapped.
    let r = v
        .rekey(RekeyOptions {
            passphrases: vec![(main, secret("rotated passphrase"))],
            ..RekeyOptions::default()
        })
        .await
        .unwrap();
    assert_eq!(r.slots_dropped, vec![extra]);
    assert!(r.slots_kept.contains(&main) && r.slots_kept.contains(&kc));
    v.seal(SealMode::Full);
    assert!(unseal(&v, "extra passphrase").await.is_err());
    assert!(unseal(&v, PASS).await.is_err());
    v.unseal(
        UnsealInput::Keychain { slot: None },
        UnsealOptions::default(),
    )
    .await
    .unwrap();
    v.seal(SealMode::Full);
    unseal(&v, "rotated passphrase").await.unwrap();
    // No slot would remain: refused.
    let fx = Fx::new();
    let v = fx.init().await;
    assert_eq!(
        v.rekey(RekeyOptions::default()).await.unwrap_err(),
        TijoriError::Limits(LimitWhat::Slots)
    );
}

#[tokio::test]
async fn rekey_crash_before_checkpoint_replace() {
    for full in [false, true] {
        let fx = Fx::new();
        let v = fx.init().await;
        let vid = Fx::vid(&v);
        put_bearer(&v, "a", "secret-token-a1", "https://a.example").await;
        fx.ckpt.fail_next_writes(1);
        let r = v
            .rekey(RekeyOptions {
                full,
                passphrases: keep(&v),
                ..RekeyOptions::default()
            })
            .await
            .unwrap();
        // The file still holds the pre-rekey checkpoint, signed by the previous key.
        assert_eq!(
            decode_checkpoint(&fx.ckpt.read(vid).unwrap().unwrap())
                .unwrap()
                .counter,
            r.counter - 1
        );
        v.seal(SealMode::Full);
        let v2 = fx.open().await;
        let u = unseal(&v2, PASS).await.unwrap();
        assert!(u.catch_up_checkpoint, "full = {full}");
        let c = decode_checkpoint(&fx.ckpt.read(vid).unwrap().unwrap()).unwrap();
        assert_eq!(c.counter, r.counter);
        let row = fx.store.load_vault(vid).await.unwrap().unwrap();
        assert!(crypto::ed25519_verify(
            &row.checkpoint_pubkey,
            &c.body,
            &c.signature
        ));
        assert_eq!(
            header(&v2, "a", "https://a.example/").await.unwrap(),
            "Bearer secret-token-a1"
        );
    }
}

#[tokio::test]
async fn rekey_checkpoint_signed_by_previous_key_at_or_after_key_since() {
    let fx = Fx::new();
    let v = fx.init().await;
    let vid = Fx::vid(&v);
    let old = v.with_live(|l| l.keys.clone()).unwrap();
    let r = v
        .rekey(RekeyOptions {
            passphrases: keep(&v),
            ..RekeyOptions::default()
        })
        .await
        .unwrap();
    // A checkpoint at the rekey's counter, signed by the previous key.
    let row = fx.store.load_vault(vid).await.unwrap().unwrap();
    let (_, forged) = v.make_checkpoint(&old, &row);
    fx.ckpt.put_raw(vid, Some(forged));
    v.seal(SealMode::Full);
    assert_eq!(
        unseal(&v, PASS).await.unwrap_err(),
        TijoriError::Quarantined(QuarantineReason::CheckpointInvalid)
    );
    assert_eq!(row.counter, r.counter);
}

#[tokio::test]
async fn rekey_checkpoint_signed_two_rekeys_ago() {
    let fx = Fx::new();
    let v = fx.init().await;
    let vid = Fx::vid(&v);
    let oldest = v.with_live(|l| (l.keys.clone(), l.vault.clone())).unwrap();
    v.rekey(RekeyOptions {
        passphrases: keep(&v),
        ..RekeyOptions::default()
    })
    .await
    .unwrap();
    v.rekey(RekeyOptions {
        passphrases: keep(&v),
        ..RekeyOptions::default()
    })
    .await
    .unwrap();
    let (_, file) = v.make_checkpoint(&oldest.0, &oldest.1);
    fx.ckpt.put_raw(vid, Some(file));
    v.seal(SealMode::Full);
    assert_eq!(
        unseal(&v, PASS).await.unwrap_err(),
        TijoriError::Quarantined(QuarantineReason::CheckpointInvalid)
    );
}

#[tokio::test]
async fn rekey_refused_while_checkpoint_lagging() {
    let fx = Fx::new();
    let v = fx
        .open_with(VaultConfig {
            require_checkpoint: false,
            ..Fx::cfg()
        })
        .await;
    v.init(pass_slot(PASS)).await.unwrap();
    let vid = Fx::vid(&v);
    fx.ckpt.fail_next_writes(u32::MAX);
    put_bearer(&v, "a", "secret-token-a1", "https://a.example").await;
    let before = fx.store.load_vault(vid).await.unwrap().unwrap();
    assert_eq!(
        v.rekey(RekeyOptions {
            passphrases: keep(&v),
            ..RekeyOptions::default()
        })
        .await
        .unwrap_err(),
        TijoriError::CheckpointLagging
    );
    assert_eq!(fx.store.load_vault(vid).await.unwrap().unwrap(), before);
    assert!(format!("{:?}", RekeyOptions::default()).contains("full: false"));
}
