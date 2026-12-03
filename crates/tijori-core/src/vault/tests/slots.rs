//! `slot_*` (spec 04 §4, Tests).

use super::*;
use crate::error::{IntegrityWhat, KeychainErrorKind, LimitWhat, QuarantineReason};
use crate::events::{CommitOp, SealMode, UnsealFailReason};
use crate::slots::{SlotKind, UnsealOptions};
use crate::store::VaultStore;

#[tokio::test]
async fn slot_passphrase_wrong_and_right() {
    let fx = Fx::new();
    let v = fx.init().await;
    let slot = v.list_slots().await.unwrap()[0].slot_id;
    v.seal(SealMode::KeepScrubber);
    let named = |pass: &str, slot| UnsealInput::Passphrase {
        slot: Some(slot),
        passphrase: pass.into(),
    };
    assert_eq!(
        v.unseal(named("nope", slot), UnsealOptions::default())
            .await
            .unwrap_err(),
        TijoriError::BadCredential
    );
    // An unknown slot id or a slot of another kind reaches no slot.
    let unknown = crate::ids::SlotId(uuid::Uuid::from_bytes([9; 16]));
    assert_eq!(
        v.unseal(named(PASS, unknown), UnsealOptions::default())
            .await
            .unwrap_err(),
        TijoriError::BadCredential
    );
    assert_eq!(
        v.unseal(
            UnsealInput::Keychain { slot: None },
            UnsealOptions::default()
        )
        .await
        .unwrap_err(),
        TijoriError::BadCredential
    );
    let r = v
        .unseal(named(PASS, slot), UnsealOptions::default())
        .await
        .unwrap();
    assert_eq!(r.slot_id, slot);
}

#[tokio::test]
async fn slot_params_tampered_is_bad_credential() {
    let fx = Fx::new();
    let v = fx.init().await;
    let vid = Fx::vid(&v);
    v.seal(SealMode::KeepScrubber);
    // A changed salt (or cost) fails the slot tag: the params are bound into the slot AAD.
    fx.store
        .tamper_slots(vid, |m| {
            for s in m.values_mut() {
                let mut p = crate::kdf::Argon2Params::decode(&s.params).unwrap();
                p.salt[0] ^= 1;
                s.params = p.encode();
            }
        })
        .await;
    assert_eq!(
        unseal(&v, PASS).await.unwrap_err(),
        TijoriError::BadCredential
    );
    // Undecodable params: SlotCorrupt.
    fx.store
        .tamper_slots(vid, |m| {
            m.values_mut().for_each(|s| s.params = b"junk".to_vec())
        })
        .await;
    fx.obs.clear();
    assert_eq!(
        unseal(&v, PASS).await.unwrap_err(),
        TijoriError::Integrity(IntegrityWhat::SlotBinding)
    );
    assert!(fx.events().iter().any(|e| matches!(
        e,
        VaultEvent::UnsealFailed {
            reason: UnsealFailReason::SlotCorrupt,
            ..
        }
    )));
    // No wrap nonce: SlotCorrupt as well.
    fx.store
        .tamper_slots(vid, |m| m.values_mut().for_each(|s| s.wrap_nonce = None))
        .await;
    assert_eq!(
        unseal(&v, PASS).await.unwrap_err(),
        TijoriError::Integrity(IntegrityWhat::SlotBinding)
    );
}

#[tokio::test]
async fn slot_params_out_of_bounds_rejected_before_kdf() {
    let fx = Fx::new();
    let v = fx.init().await;
    let vid = Fx::vid(&v);
    v.seal(SealMode::KeepScrubber);
    fx.store
        .tamper_slots(vid, |m| {
            for s in m.values_mut() {
                let mut p = crate::kdf::Argon2Params::decode(&s.params).unwrap();
                p.m_kib = 4_000_000; // a T3 writer asking for gigabytes
                s.params = p.encode();
            }
        })
        .await;
    let before = fx.kdf.0.load(std::sync::atomic::Ordering::SeqCst);
    fx.obs.clear();
    assert_eq!(
        unseal(&v, PASS).await.unwrap_err(),
        TijoriError::KdfParamsOutOfBounds
    );
    assert_eq!(fx.kdf.0.load(std::sync::atomic::Ordering::SeqCst), before);
    assert!(fx.events().iter().any(|e| matches!(
        e,
        VaultEvent::UnsealFailed {
            reason: UnsealFailReason::KdfParamsOutOfBounds,
            ..
        }
    )));
    // Creating a slot with weak params under the Standard policy is refused too, before any KDF run.
    let fx = Fx::new();
    let v = fx.open_with(VaultConfig::default()).await;
    assert_eq!(
        v.init(pass_slot(PASS)).await.unwrap_err(),
        TijoriError::KdfParamsOutOfBounds
    );
    assert_eq!(fx.kdf.0.load(std::sync::atomic::Ordering::SeqCst), 0);
}

#[tokio::test]
async fn slot_keychain_via_mem_keychain() {
    let fx = Fx::new();
    let v = fx.init().await;
    let kc = v
        .add_slot(NewSlot::Keychain {
            label: "kc".to_owned(),
        })
        .await
        .unwrap();
    assert_eq!(fx.keychain.len(), 1);
    v.seal(SealMode::KeepScrubber);
    let r = v
        .unseal(
            UnsealInput::Keychain { slot: Some(kc) },
            UnsealOptions::default(),
        )
        .await
        .unwrap();
    assert_eq!(r.slot_id, kc);
    assert!(fx.events().contains(&VaultEvent::Unsealed {
        slot_id: kc,
        slot_kind: SlotKind::Keychain
    }));
    // A locked keychain: KeychainUnavailable; an absent item: bad credential.
    v.seal(SealMode::KeepScrubber);
    fx.keychain.set_failure(Some(KeychainErrorKind::Locked));
    assert_eq!(
        v.unseal(
            UnsealInput::Keychain { slot: None },
            UnsealOptions::default()
        )
        .await
        .unwrap_err(),
        TijoriError::Keychain(KeychainErrorKind::Locked)
    );
    fx.keychain.set_failure(None);
    v.unseal(
        UnsealInput::Keychain { slot: None },
        UnsealOptions::default(),
    )
    .await
    .unwrap();
    v.remove_slot(kc).await.unwrap();
    assert!(fx.keychain.is_empty());
    v.seal(SealMode::KeepScrubber);
    assert_eq!(
        v.unseal(
            UnsealInput::Keychain { slot: Some(kc) },
            UnsealOptions::default()
        )
        .await
        .unwrap_err(),
        TijoriError::BadCredential
    );
}

#[tokio::test]
async fn slot_keychain_item_absent_or_malformed() {
    let fx = Fx::new();
    let v = fx.init().await;
    let kc = v
        .add_slot(NewSlot::Keychain {
            label: "kc".to_owned(),
        })
        .await
        .unwrap();
    v.seal(SealMode::KeepScrubber);
    let account = format!("{}/{kc}", Fx::vid(&v));
    fx.keychain.set("tijori", &account, b"short").await.unwrap();
    let input = || UnsealInput::Keychain { slot: Some(kc) };
    assert_eq!(
        v.unseal(input(), UnsealOptions::default())
            .await
            .unwrap_err(),
        TijoriError::BadCredential
    );
    fx.keychain.delete("tijori", &account).await.unwrap();
    assert_eq!(
        v.unseal(input(), UnsealOptions::default())
            .await
            .unwrap_err(),
        TijoriError::BadCredential
    );
}

#[tokio::test]
async fn slot_keychain_none_is_unavailable_but_passphrase_opens() {
    let fx = Fx::new();
    let v = fx.init().await;
    let kc = v
        .add_slot(NewSlot::Keychain {
            label: "kc".to_owned(),
        })
        .await
        .unwrap();
    v.seal(SealMode::KeepScrubber);
    let mut fx2 = Fx::new();
    fx2.store = fx.store.clone();
    fx2.ckpt = fx.ckpt.clone();
    fx2.with_keychain = false;
    let v2 = fx2.open().await;
    assert_eq!(
        v2.unseal(
            UnsealInput::Keychain { slot: Some(kc) },
            UnsealOptions::default()
        )
        .await
        .unwrap_err(),
        TijoriError::Keychain(KeychainErrorKind::Unavailable)
    );
    unseal(&v2, PASS).await.unwrap();
    assert_eq!(
        v2.add_slot(NewSlot::Keychain {
            label: "kc2".to_owned()
        })
        .await
        .unwrap_err(),
        TijoriError::Keychain(KeychainErrorKind::Unavailable)
    );
    // The keychain slot row stays.
    assert_eq!(v2.list_slots().await.unwrap().len(), 2);
    // And a rekey cannot re-wrap it without a keychain.
    assert_eq!(
        v2.rekey(crate::vault::RekeyOptions::default())
            .await
            .unwrap_err(),
        TijoriError::Keychain(KeychainErrorKind::Unavailable)
    );
}

#[cfg(not(feature = "age"))]
#[tokio::test]
async fn slot_age_needs_the_feature() {
    let fx = Fx::new();
    let v = fx.init().await;
    assert_eq!(
        v.add_slot(NewSlot::Age {
            label: "age".to_owned(),
            recipient: "age1x".to_owned()
        })
        .await
        .unwrap_err(),
        TijoriError::FeatureDisabled("age")
    );
    v.seal(SealMode::KeepScrubber);
    // An age slot row written by another build cannot be opened here.
    fx.store
        .tamper_slots(Fx::vid(&v), |m| {
            let mut s = m.values().next().unwrap().clone();
            s.slot_id = crate::ids::SlotId(uuid::Uuid::from_bytes([0xa9; 16]));
            s.kind = SlotKind::Age;
            m.insert(s.slot_id, s);
        })
        .await;
    assert_eq!(
        v.unseal(
            UnsealInput::Age {
                slot: None,
                identity: "AGE-SECRET-KEY-1X".into()
            },
            UnsealOptions::default()
        )
        .await
        .unwrap_err(),
        TijoriError::FeatureDisabled("age")
    );
    assert_eq!(v.inner().failures, 0);
}

#[tokio::test]
async fn slot_last_removal_refused_and_limits() {
    let fx = Fx::new();
    let v = fx.init().await;
    let first = v.list_slots().await.unwrap()[0].slot_id;
    assert_eq!(
        v.remove_slot(first).await.unwrap_err(),
        TijoriError::Limits(LimitWhat::Slots)
    );
    assert_eq!(
        v.remove_slot(crate::ids::SlotId(uuid::Uuid::from_bytes([1; 16])))
            .await
            .unwrap_err(),
        TijoriError::NotFound
    );
    for i in 0..15 {
        v.add_slot(NewSlot::Keychain {
            label: format!("k{i}"),
        })
        .await
        .unwrap();
    }
    assert_eq!(
        v.add_slot(NewSlot::Keychain {
            label: "k16".to_owned()
        })
        .await
        .unwrap_err(),
        TijoriError::Limits(LimitWhat::Slots)
    );
    // The refused slot's keychain item was cleaned up.
    assert_eq!(fx.keychain.len(), 15);
    assert_eq!(
        v.add_slot(NewSlot::Keychain {
            label: "x".repeat(65)
        })
        .await
        .unwrap_err(),
        TijoriError::Limits(LimitWhat::Label)
    );
    assert_eq!(
        v.add_slot(NewSlot::Passphrase {
            label: "x".repeat(65),
            passphrase: PASS.into(),
            params: Some(test_params())
        })
        .await
        .unwrap_err(),
        TijoriError::Limits(LimitWhat::Label)
    );
}

#[tokio::test]
async fn slot_removed_and_reinserted_quarantines() {
    let fx = Fx::new();
    let v = fx.init().await;
    let vid = Fx::vid(&v);
    let second = v
        .add_slot(NewSlot::Passphrase {
            label: "old".to_owned(),
            passphrase: "old passphrase 1".into(),
            params: Some(test_params()),
        })
        .await
        .unwrap();
    let row = fx
        .store
        .list_slots(vid)
        .await
        .unwrap()
        .into_iter()
        .find(|s| s.slot_id == second)
        .unwrap();
    v.remove_slot(second).await.unwrap();
    v.seal(SealMode::KeepScrubber);
    fx.store
        .tamper_slots(vid, |m| {
            m.insert(row.slot_id, row);
        })
        .await;
    // Even the re-inserted slot's own passphrase opens MK, but the slot set digest no longer matches.
    let r = v
        .unseal(
            UnsealInput::Passphrase {
                slot: Some(second),
                passphrase: "old passphrase 1".into(),
            },
            UnsealOptions::default(),
        )
        .await;
    assert_eq!(
        r.unwrap_err(),
        TijoriError::Quarantined(QuarantineReason::SlotSetChanged)
    );
}

#[tokio::test]
async fn slot_change_passphrase() {
    let fx = Fx::new();
    let v = fx.init().await;
    let first = v.list_slots().await.unwrap()[0].slot_id;
    assert_eq!(
        v.change_passphrase(
            crate::ids::SlotId(uuid::Uuid::from_bytes([1; 16])),
            "x".into(),
            secret("n"),
            None
        )
        .await
        .unwrap_err(),
        TijoriError::NotFound
    );
    let new = v
        .change_passphrase(
            first,
            "main".to_owned(),
            secret("new passphrase 2"),
            Some(test_params()),
        )
        .await
        .unwrap();
    assert!(fx.events().iter().any(|e| matches!(
        e,
        VaultEvent::Committed {
            op: CommitOp::ChangePassphrase,
            ..
        }
    )));
    let slots = v.list_slots().await.unwrap();
    assert_eq!(slots.len(), 1);
    assert_eq!(slots[0].slot_id, new);
    v.seal(SealMode::KeepScrubber);
    assert_eq!(
        unseal(&v, PASS).await.unwrap_err(),
        TijoriError::BadCredential
    );
    unseal(&v, "new passphrase 2").await.unwrap();
}

#[tokio::test]
async fn slot_more_than_four_passphrase_slots_need_an_id() {
    let fx = Fx::new();
    let v = fx.init().await;
    for i in 0..4 {
        v.add_slot(NewSlot::Passphrase {
            label: format!("p{i}"),
            passphrase: format!("passphrase {i}").into(),
            params: Some(test_params()),
        })
        .await
        .unwrap();
    }
    v.seal(SealMode::KeepScrubber);
    assert!(matches!(
        unseal(&v, PASS).await,
        Err(TijoriError::Unsupported(_))
    ));
    let slots = v.list_slots().await.unwrap();
    assert_eq!(slots.len(), 5);
    let id = slots.iter().find(|s| s.label == "p3").unwrap().slot_id;
    v.unseal(
        UnsealInput::Passphrase {
            slot: Some(id),
            passphrase: "passphrase 3".into(),
        },
        UnsealOptions::default(),
    )
    .await
    .unwrap();
}
