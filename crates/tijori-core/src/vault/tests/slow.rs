//! Slow tier (spec 04 Tests, spec 14 §Tests): the vault with the real Argon2id defaults (m = 64 MiB, t = 3,
//! p = 4) under `KdfPolicy::Standard`, and the SEC-VLT tamper and rollback checks re-run on it.

use super::*;
use crate::error::{IntegrityWhat, QuarantineReason};
use crate::events::SealMode;
use crate::store::VaultStore;

#[tokio::test]
async fn real_argon2id_defaults_unseal() {
    let fx = Fx::new();
    let v = fx
        .open_with(VaultConfig {
            kdf_policy: KdfPolicy::Standard,
            ..VaultConfig::default()
        })
        .await;
    v.init(NewSlot::Passphrase {
        label: "main".to_owned(),
        passphrase: secret(PASS),
        params: None,
    })
    .await
    .unwrap();
    let slot = &fx.store.list_slots(Fx::vid(&v)).await.unwrap()[0];
    let p = Argon2Params::decode(&slot.params).unwrap();
    assert_eq!(
        (p.m_kib, p.t_cost, p.p_cost, p.salt.len()),
        (65_536, 3, 4, 32)
    );
    put_bearer(&v, "a", "secret-token-v1", "https://a.example").await;
    v.seal(SealMode::Full);
    assert_eq!(
        unseal(&v, "wrong passphrase").await.unwrap_err(),
        TijoriError::BadCredential
    );
    unseal(&v, PASS).await.unwrap();
    assert_eq!(
        header(&v, "a", "https://a.example/").await.unwrap(),
        "Bearer secret-token-v1"
    );
    // SEC-VLT-01 / 02 / 04 with real parameters: tamper, restore an old row, rotate.
    let vid = Fx::vid(&v);
    let v1 = fx
        .store
        .get_version(vid, sc(1), &h("a"), 1)
        .await
        .unwrap()
        .unwrap();
    v.rotate(sc(1), &h("a"), bearer("secret-token-v2"), None)
        .await
        .unwrap();
    assert!(
        fx.store
            .get_version(vid, sc(1), &h("a"), 1)
            .await
            .unwrap()
            .unwrap()
            .sealed
            .is_none()
    );
    fx.store
        .tamper_version(vid, sc(1), &h("a"), 1, |r| *r = Some(v1))
        .await;
    assert_eq!(
        header(&v, "a", "https://a.example/").await.unwrap(),
        "Bearer secret-token-v2"
    );
    fx.store
        .tamper_version(vid, sc(1), &h("a"), 2, |r| {
            r.as_mut().unwrap().label.push('!');
        })
        .await;
    assert_eq!(
        header(&v, "a", "https://a.example/").await.unwrap_err(),
        TijoriError::Integrity(IntegrityWhat::DekWrap)
    );
    fx.store
        .tamper_head(vid, sc(1), &h("a"), |x| x.as_mut().unwrap().min_version = 1)
        .await;
    let fresh = fx
        .open_with(VaultConfig {
            kdf_policy: KdfPolicy::Standard,
            ..VaultConfig::default()
        })
        .await;
    assert_eq!(
        unseal(&fresh, PASS).await.unwrap_err(),
        TijoriError::Quarantined(QuarantineReason::HeadMacInvalid)
    );
}
