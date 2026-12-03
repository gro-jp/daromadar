//! `list_while_sealed`, `descriptor_flags`, history and `pin_check_states` (spec 04 §8.2, §10.2).

use super::*;
use crate::error::{IntegrityWhat, QuarantineReason};
use crate::events::SealMode;
use crate::ids::HeaderName;
use crate::material::{TotpAlgorithm, TotpConfig};
use crate::secret::SecretBytes;

async fn put_many(v: &Vault) {
    put_bearer(v, "bearer", "secret-token-b1", "https://a.example").await;
    v.put(PutRequest {
        scope: sc(1),
        handle: h("basic"),
        kind: SecretKind::BasicAuth,
        material: SecretMaterial::BasicAuth {
            username: "alice".into(),
            password: "basic-password".into(),
        },
        pins: vec![origin("https://a.example")],
        label: String::new(),
    })
    .await
    .unwrap();
    for (name, totp) in [("web", true), ("web-nototp", false)] {
        v.put(PutRequest {
            scope: sc(2),
            handle: h(name),
            kind: SecretKind::WebLogin,
            material: SecretMaterial::WebLogin {
                username: "bob".into(),
                password: "web-password-1".into(),
                totp: totp.then(|| TotpConfig {
                    seed: SecretBytes::from(&b"12345678901234567890"[..]),
                    algorithm: TotpAlgorithm::Sha1,
                    digits: 6,
                    period_s: 30,
                }),
            },
            pins: vec![origin("https://login.example")],
            label: "web".to_owned(),
        })
        .await
        .unwrap();
    }
    v.put(PutRequest {
        scope: sc(1),
        handle: h("api"),
        kind: SecretKind::ApiKeyHeader {
            header: HeaderName::parse("X-Api-Key").unwrap(),
        },
        material: SecretMaterial::ApiKeyHeader {
            value: "api-key-value-1".into(),
        },
        pins: vec![origin("https://a.example")],
        label: String::new(),
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn descriptor_flags() {
    let fx = Fx::new();
    let v = fx.init().await;
    put_many(&v).await;
    let all = v.list(None).await.unwrap();
    assert_eq!(all.len(), 5);
    assert!(all.iter().all(|d| d.verified));
    let get = |name: &str| all.iter().find(|d| d.handle == h(name)).unwrap().clone();
    assert!(!get("bearer").has_username && !get("bearer").has_totp);
    assert!(get("basic").has_username && !get("basic").has_totp);
    assert!(get("web").has_username && get("web").has_totp);
    assert!(get("web-nototp").has_username && !get("web-nototp").has_totp);
    assert_eq!(get("api").kind.name(), "api-key");
    assert_eq!(
        get("api").kind,
        SecretKind::ApiKeyHeader {
            header: HeaderName::parse("x-api-key").unwrap()
        }
    );
    assert_eq!(get("bearer").pins, vec!["https://a.example:443".to_owned()]);
    assert_eq!(get("bearer").label, "label bearer");
    assert_eq!(v.list(Some(sc(2))).await.unwrap().len(), 2);
    let d = v.describe(sc(2), &h("web")).await.unwrap();
    assert_eq!(d.current_version, 1);
    assert!(d.verified);
    assert_eq!(
        v.describe(sc(1), &h("nope")).await.unwrap_err(),
        TijoriError::NotFound
    );
    v.delete(sc(1), &h("bearer"), None).await.unwrap();
    assert_eq!(
        v.describe(sc(1), &h("bearer")).await.unwrap_err(),
        TijoriError::Tombstoned
    );
    assert_eq!(v.list(None).await.unwrap().len(), 4);
    // History lists every version, destroyed ones with their destruction time.
    v.rotate(
        sc(1),
        &h("basic"),
        SecretMaterial::BasicAuth {
            username: "alice".into(),
            password: "basic-password-2".into(),
        },
        None,
    )
    .await
    .unwrap();
    let hist = v.history(sc(1), &h("basic")).await.unwrap();
    assert_eq!(hist.len(), 2);
    assert!(hist[0].destroyed_at_ms.is_some());
    assert!(hist[1].destroyed_at_ms.is_none());
    assert_eq!(hist[1].kind, "basic");
}

#[tokio::test]
async fn list_while_sealed() {
    let fx = Fx::new();
    let v = fx.init().await;
    let vid = Fx::vid(&v);
    put_many(&v).await;
    v.seal(SealMode::KeepScrubber);
    let all = v.list(None).await.unwrap();
    assert_eq!(all.len(), 5);
    assert!(all.iter().all(|d| !d.verified));
    assert!(!v.describe(sc(2), &h("web")).await.unwrap().verified);
    assert_eq!(v.history(sc(2), &h("web")).await.unwrap().len(), 1);
    // A T3 writer can alter what is shown while sealed (display data only).
    fx.store
        .tamper_version(vid, sc(1), &h("bearer"), 1, |r| {
            r.as_mut().unwrap().label = "forged".to_owned()
        })
        .await;
    assert_eq!(
        v.describe(sc(1), &h("bearer")).await.unwrap().label,
        "forged"
    );
    // Unsealed: verified except the tampered handle.
    unseal(&v, PASS).await.unwrap();
    let all = v.list(None).await.unwrap();
    for d in &all {
        assert_eq!(d.verified, d.handle != h("bearer"), "{}", d.handle);
    }
    // Quarantined: still Ok, unverified.
    v.seal(SealMode::KeepScrubber);
    fx.ckpt.put_raw(vid, None);
    assert!(unseal(&v, PASS).await.is_err());
    assert_eq!(
        v.state(),
        VaultState::Quarantined(QuarantineReason::CheckpointMissing)
    );
    let all = v.list(None).await.unwrap();
    assert_eq!(all.len(), 5);
    assert!(all.iter().all(|d| !d.verified));
    // A row without a decodable kind is skipped from lists; describe reports it.
    fx.store
        .tamper_version(vid, sc(1), &h("api"), 1, |r| {
            r.as_mut().unwrap().kind_param = "host".to_owned()
        })
        .await;
    assert_eq!(v.list(None).await.unwrap().len(), 4);
    assert_eq!(
        v.describe(sc(1), &h("api")).await.unwrap_err(),
        TijoriError::Integrity(IntegrityWhat::VersionRow)
    );
    fx.store
        .tamper_version(vid, sc(1), &h("api"), 1, |r| *r = None)
        .await;
    assert_eq!(v.list(None).await.unwrap().len(), 4);
}

#[tokio::test]
async fn list_unsealed_with_tampered_dek() {
    let fx = Fx::new();
    let v = fx.init().await;
    let vid = Fx::vid(&v);
    put_many(&v).await;
    // Tampered while unsealed: list unwraps the DEK blob and reports it unverified.
    fx.store
        .tamper_version(vid, sc(1), &h("basic"), 1, |r| {
            r.as_mut().unwrap().sealed.as_mut().unwrap().wrapped_dek[0] ^= 1;
        })
        .await;
    let (_, decrypts) = v.aead_counts();
    let all = v.list(None).await.unwrap();
    assert_eq!(v.aead_counts().1, decrypts, "list never decrypts a payload");
    for d in &all {
        assert_eq!(d.verified, d.handle != h("basic"), "{}", d.handle);
    }
}

#[tokio::test]
async fn pin_check_states() {
    let fx = Fx::new();
    let v = fx.init().await;
    let rows = crate::pins::tests::match_vectors();
    // One secret per distinct pin (rows sharing a pin share it); env pins get an EnvVar secret.
    let mut names = Vec::new();
    let mut made: Vec<(&str, String)> = Vec::new();
    for (i, (pin, _, _)) in rows.iter().enumerate() {
        if let Some((_, name)) = made.iter().find(|(p, _)| p == pin) {
            names.push(name.clone());
            continue;
        }
        let name = format!("p{i}");
        made.push((pin, name.clone()));
        let spec = if let Some(n) = pin.strip_prefix("env:") {
            PinSpec::EnvVar { name: n.to_owned() }
        } else {
            PinSpec::Origin {
                url: (*pin).to_owned(),
                allow_subdomains: pin.contains('*'),
                insecure_loopback: pin.starts_with("http:"),
            }
        };
        v.put(PutRequest {
            scope: sc(1),
            handle: h(&name),
            kind: SecretKind::BearerToken,
            material: bearer("bearer-token-xyz"),
            pins: vec![spec],
            label: String::new(),
        })
        .await
        .unwrap();
        names.push(name);
    }
    let before = v.aead_counts();
    for (i, (pin, target, want)) in rows.iter().enumerate() {
        let pc = v.pin_check(sc(1), &h(&names[i]), target).await.unwrap();
        assert_eq!(pc.matched, *want, "row {}: {pin} {target}", i + 1);
        assert!(pc.verified);
        let pins = vec![(*pin).to_owned()];
        assert_eq!(crate::pins::match_origin(&pins, target).is_ok(), pc.matched);
        assert!(!pc.target_origin.contains('?'));
    }
    assert_eq!(
        v.aead_counts(),
        before,
        "pin_check performs no AEAD operation"
    );
    // The step-6 decision of use_secret agrees.
    for (i, (_, target, want)) in rows.iter().enumerate() {
        let r = header(&v, &names[i], target).await;
        assert_eq!(r.is_ok(), *want, "row {}", i + 1);
    }
    v.seal(SealMode::KeepScrubber);
    let pc = v.pin_check(sc(1), &h(&names[0]), rows[0].1).await.unwrap();
    assert!(pc.matched && !pc.verified);
    assert_eq!(pc.target_origin, "https://api.stripe.com:443");
    assert_eq!(
        v.pin_check(sc(1), &h("none"), "https://a")
            .await
            .unwrap_err(),
        TijoriError::NotFound
    );
    unseal(&v, PASS).await.unwrap();
    v.delete(sc(1), &h(&names[0]), None).await.unwrap();
    assert_eq!(
        v.pin_check(sc(1), &h(&names[0]), rows[0].1)
            .await
            .unwrap_err(),
        TijoriError::Tombstoned
    );
    // A row changed after the last unseal is shown unverified.
    let vid = Fx::vid(&v);
    fx.store
        .tamper_version(vid, sc(1), &h(&names[16]), 1, |r| {
            r.as_mut().unwrap().label = "x".to_owned()
        })
        .await;
    assert!(
        !v.pin_check(sc(1), &h(&names[16]), rows[16].1)
            .await
            .unwrap()
            .verified
    );
    fx.store
        .tamper_version(vid, sc(1), &h(&names[16]), 1, |r| *r = None)
        .await;
    assert_eq!(
        v.pin_check(sc(1), &h(&names[16]), rows[16].1)
            .await
            .unwrap_err(),
        TijoriError::Integrity(IntegrityWhat::VersionRow)
    );
}
