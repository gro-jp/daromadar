//! `reveal_requires_fresh_passphrase` (feature `reveal`, spec 04 §11.1, Tests): the positive cases. The
//! "absent without the feature" case is the `compile_fail` doctest on [`crate::Vault`].

use std::sync::atomic::Ordering;

use super::*;
use crate::events::UseDenyReason;

fn text(m: &SecretMaterial) -> String {
    match m {
        SecretMaterial::BearerToken { token } => token.expose().to_owned(),
        _ => String::new(),
    }
}

#[tokio::test]
async fn reveal_requires_fresh_passphrase() {
    let fx = Fx::new();
    let v = fx.init().await;
    put_bearer(&v, "a", "secret-token-a1", "https://a.example").await;
    assert_eq!(
        v.reveal(sc(1), &h("a"), secret("wrong passphrase"))
            .await
            .unwrap_err(),
        TijoriError::BadCredential
    );
    let m = v.reveal(sc(1), &h("a"), secret(PASS)).await.unwrap();
    assert_eq!(text(&m), "secret-token-a1");
    assert!(fx.events().iter().any(|e| matches!(
        e,
        VaultEvent::SecretUsed {
            sink: "reveal",
            version: 1,
            ..
        }
    )));
    assert_eq!(fx.gate.seen.lock().unwrap().last().unwrap().1, "reveal");
    // Unknown handle, sealed vault.
    assert_eq!(
        v.reveal(sc(1), &h("none"), secret(PASS)).await.unwrap_err(),
        TijoriError::NotFound
    );
    v.seal(crate::events::SealMode::KeepScrubber);
    assert_eq!(
        v.reveal(sc(1), &h("a"), secret(PASS)).await.unwrap_err(),
        TijoriError::Sealed
    );
}

#[tokio::test]
async fn reveal_after_keychain_unseal_still_needs_the_passphrase() {
    let fx = Fx::new();
    let v = fx.init().await;
    put_bearer(&v, "a", "secret-token-a1", "https://a.example").await;
    v.add_slot(NewSlot::Keychain {
        label: "kc".to_owned(),
    })
    .await
    .unwrap();
    v.seal(crate::events::SealMode::KeepScrubber);
    v.unseal(
        UnsealInput::Keychain { slot: None },
        UnsealOptions::default(),
    )
    .await
    .unwrap();
    assert_eq!(
        v.reveal(sc(1), &h("a"), secret("not it"))
            .await
            .unwrap_err(),
        TijoriError::BadCredential
    );
    assert_eq!(
        text(&v.reveal(sc(1), &h("a"), secret(PASS)).await.unwrap()),
        "secret-token-a1"
    );
}

#[tokio::test]
async fn reveal_failures_are_throttled_and_gated() {
    let fx = Fx::new();
    let v = fx.init().await;
    put_bearer(&v, "a", "secret-token-a1", "https://a.example").await;
    for _ in 0..5 {
        assert_eq!(
            v.reveal(sc(1), &h("a"), secret("bad")).await.unwrap_err(),
            TijoriError::BadCredential
        );
    }
    assert!(matches!(
        v.reveal(sc(1), &h("a"), secret(PASS)).await,
        Err(TijoriError::UnsealThrottled { .. })
    ));
    fx.clock.advance_ms(1_000);
    assert!(v.reveal(sc(1), &h("a"), secret(PASS)).await.is_ok());
    // A failing use gate releases nothing.
    fx.gate.fail.store(true, Ordering::SeqCst);
    assert_eq!(
        v.reveal(sc(1), &h("a"), secret(PASS)).await.unwrap_err(),
        TijoriError::AuditUnavailable
    );
    assert!(fx.events().iter().any(|e| matches!(
        e,
        VaultEvent::UseDenied {
            sink: "reveal",
            reason: UseDenyReason::AuditUnavailable,
            ..
        }
    )));
    // A vault whose only slot is the keychain slot has no passphrase to prove.
    let fx = Fx::new();
    let v = fx.open().await;
    v.init(NewSlot::Keychain {
        label: "kc".to_owned(),
    })
    .await
    .unwrap();
    put_bearer(&v, "a", "secret-token-a1", "https://a.example").await;
    assert_eq!(
        v.reveal(sc(1), &h("a"), secret(PASS)).await.unwrap_err(),
        TijoriError::BadCredential
    );
}
