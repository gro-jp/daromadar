//! SEC-VLT rows of spec 14 §10 (INV-03, INV-04), tier F, against `MemVaultStore`'s tamper hooks, which play the
//! database writer (T3) of spec 04 §2.

use std::sync::atomic::Ordering;

use super::super::*;
use crate::encode::{self, B64};
use crate::error::{IntegrityWhat, PinError, QuarantineReason};
use crate::events::SealMode;
use crate::material::SecretMaterial;
use crate::pins::{canonical_pin, match_origin};
use crate::records::{HeadRecord, VersionRecord};
use crate::sinks::{BrowserFillSink, BrowserFillTarget, FieldRole, FillDelivery};
use crate::store::VaultStore;

async fn row(
    fx: &Fx,
    v: &Vault,
    scope: ScopeId,
    name: &str,
    version: u32,
) -> Option<VersionRecord> {
    fx.store
        .get_version(Fx::vid(v), scope, &h(name), version)
        .await
        .unwrap()
}

async fn head(fx: &Fx, v: &Vault, name: &str) -> HeadRecord {
    fx.store
        .list_heads(Fx::vid(v))
        .await
        .unwrap()
        .into_iter()
        .find(|x| x.handle == h(name))
        .unwrap()
}

/// Uses `name` through `HttpHeaderSink`; also reports whether the closure ran.
async fn use_header(v: &Vault, name: &str, url: &str) -> (Result<String, TijoriError>, bool) {
    let ran = std::sync::atomic::AtomicBool::new(false);
    let r = v
        .use_secret(
            HttpHeaderSink,
            http(name, url),
            async |d: crate::sinks::HeaderDelivery| {
                ran.store(true, Ordering::SeqCst);
                d.value.expose().to_owned()
            },
        )
        .await;
    (r, ran.load(Ordering::SeqCst))
}

/// Replaces the stored row and clears the in-memory corrupt mark so the next case starts clean.
async fn put_row(fx: &Fx, v: &Vault, r: &VersionRecord) {
    fx.store
        .tamper_version(Fx::vid(v), r.scope, &r.handle, r.version, |x| {
            *x = Some(r.clone());
        })
        .await;
    v.with_live_mut(|l| l.corrupt.clear()).unwrap();
}

#[tokio::test]
async fn sec_vlt_01_flip_each_aad_field() {
    let fx = Fx::new();
    let v = fx.init().await;
    put_bearer(&v, "a", "secret-token-a1", "https://a.example").await;
    let good = row(&fx, &v, sc(1), "a", 1).await.unwrap();
    // Every AAD field the row carries (tags 7–10) and every ciphertext byte group.
    type Edit = Box<dyn Fn(&mut VersionRecord)>;
    let edits: Vec<(&str, Edit)> = vec![
        ("kind", Box::new(|r| r.kind = 2)),
        (
            "kind_param",
            Box::new(|r| r.kind_param = "x-api-key".to_owned()),
        ),
        (
            "pins",
            Box::new(|r| {
                r.pins.push("https://b.example:443".to_owned());
                r.pins.sort();
            }),
        ),
        ("label", Box::new(|r| r.label.push('!'))),
        (
            "dek_nonce",
            Box::new(|r| r.sealed.as_mut().unwrap().dek_nonce[0] ^= 1),
        ),
        (
            "wrapped_dek",
            Box::new(|r| r.sealed.as_mut().unwrap().wrapped_dek[5] ^= 1),
        ),
        (
            "payload_nonce",
            Box::new(|r| r.sealed.as_mut().unwrap().payload_nonce[3] ^= 1),
        ),
        (
            "payload_ct",
            Box::new(|r| r.sealed.as_mut().unwrap().payload_ct[0] ^= 1),
        ),
        (
            "payload_tag",
            Box::new(|r| *r.sealed.as_mut().unwrap().payload_ct.last_mut().unwrap() ^= 1),
        ),
    ];
    for (what, edit) in &edits {
        let mut bad = good.clone();
        edit(&mut bad);
        put_row(&fx, &v, &bad).await;
        let (r, ran) = use_header(&v, "a", "https://a.example/").await;
        assert!(matches!(r, Err(TijoriError::Integrity(_))), "{what}: {r:?}");
        assert!(!ran, "{what}: no plaintext delivered");
        assert!(
            fx.events().iter().any(|e| matches!(
                e,
                VaultEvent::IntegrityAlarm { handle: Some(x), .. } if *x == h("a")
            )),
            "{what}"
        );
    }
    put_row(&fx, &v, &good).await;
    assert_eq!(
        use_header(&v, "a", "https://a.example/").await.0.unwrap(),
        "Bearer secret-token-a1"
    );
}

#[tokio::test]
async fn sec_vlt_01_move_ciphertext_to_other_handle_version_or_scope() {
    let fx = Fx::new();
    let v = fx.init().await;
    let pin = "https://a.example";
    put_bearer(&v, "a", "secret-token-a1", pin).await;
    put_bearer(&v, "b", "secret-token-b1", pin).await;
    v.put(PutRequest {
        scope: sc(2),
        handle: h("a"),
        kind: SecretKind::BearerToken,
        material: bearer("secret-token-s2"),
        pins: vec![origin(pin)],
        label: "label a".to_owned(),
    })
    .await
    .unwrap();
    let a1 = row(&fx, &v, sc(1), "a", 1).await.unwrap();
    v.rotate(sc(1), &h("a"), bearer("secret-token-a2"), None)
        .await
        .unwrap();
    let a2 = row(&fx, &v, sc(1), "a", 2).await.unwrap();
    let b1 = row(&fx, &v, sc(1), "b", 1).await.unwrap();
    let s2 = row(&fx, &v, sc(2), "a", 1).await.unwrap();
    // To another version: v1's ciphertext in the v2 row.
    let mut moved = a2.clone();
    moved.sealed.clone_from(&a1.sealed);
    put_row(&fx, &v, &moved).await;
    let (r, ran) = use_header(&v, "a", "https://a.example/").await;
    assert_eq!(r, Err(TijoriError::Integrity(IntegrityWhat::DekWrap)));
    assert!(!ran);
    put_row(&fx, &v, &a2).await;
    // To another handle: a's v1 ciphertext in b's v1 row (metadata identical but for the handle).
    let mut moved = b1.clone();
    moved.sealed.clone_from(&a1.sealed);
    moved.label.clone_from(&a1.label);
    put_row(&fx, &v, &moved).await;
    let (r, ran) = use_header(&v, "b", "https://a.example/").await;
    assert_eq!(r, Err(TijoriError::Integrity(IntegrityWhat::DekWrap)));
    assert!(!ran);
    put_row(&fx, &v, &b1).await;
    // To another scope (workspace): scope 1's v1 ciphertext in scope 2's v1 row (same handle, pins and label).
    assert_eq!((&s2.label, &s2.pins), (&a1.label, &a1.pins));
    let mut moved = s2.clone();
    moved.sealed.clone_from(&a1.sealed);
    put_row(&fx, &v, &moved).await;
    let mut req = http("a", "https://a.example/");
    req.scope = sc(2);
    let r = v
        .use_secret(
            HttpHeaderSink,
            req,
            async |_d: crate::sinks::HeaderDelivery| (),
        )
        .await;
    assert_eq!(r, Err(TijoriError::Integrity(IntegrityWhat::DekWrap)));
    put_row(&fx, &v, &s2).await;
    assert!(use_header(&v, "a", "https://a.example/").await.0.is_ok());
    assert!(use_header(&v, "b", "https://a.example/").await.0.is_ok());
}

fn fill_target(frame: &str) -> BrowserFillTarget {
    BrowserFillTarget {
        frame_url: frame.to_owned(),
        ancestor_urls: Vec::new(),
        form_action: Some(frame.to_owned()),
        submit_override: None,
        role: FieldRole::Password,
        input_type: "password".to_owned(),
        document_id: "doc-1".to_owned(),
    }
}

#[tokio::test]
async fn sec_vlt_01_widened_pins_fill_refused() {
    let fx = Fx::new();
    let v = fx.init().await;
    v.put(PutRequest {
        scope: sc(1),
        handle: h("login"),
        kind: SecretKind::WebLogin,
        material: SecretMaterial::WebLogin {
            username: "alice".into(),
            password: "login-password-1".into(),
            totp: None,
        },
        pins: vec![origin("https://login.example")],
        label: "login".to_owned(),
    })
    .await
    .unwrap();
    let fill = async |frame: &str| {
        let ran = std::sync::atomic::AtomicBool::new(false);
        let r = v
            .use_secret(
                BrowserFillSink,
                UseRequest {
                    scope: sc(1),
                    handle: h("login"),
                    target: fill_target(frame),
                    correlation: None,
                },
                async |d: FillDelivery| {
                    ran.store(true, Ordering::SeqCst);
                    d.value.expose().to_owned()
                },
            )
            .await;
        (r, ran.load(Ordering::SeqCst))
    };
    assert_eq!(
        fill("https://login.example/signin").await.0.unwrap(),
        "login-password-1"
    );
    // Before the widening the foreign origin is refused at the pin check.
    assert!(matches!(
        fill("https://evil.example/signin").await.0,
        Err(TijoriError::PinViolation { .. })
    ));
    // A direct store write widens the row's pins.
    let mut wide = row(&fx, &v, sc(1), "login", 1).await.unwrap();
    wide.pins.push("https://evil.example:443".to_owned());
    wide.pins.sort();
    put_row(&fx, &v, &wide).await;
    let (_, decrypts) = v.aead_counts();
    let (r, ran) = fill("https://evil.example/signin").await;
    assert_eq!(r, Err(TijoriError::Integrity(IntegrityWhat::DekWrap)));
    assert!(!ran, "the widened origin receives nothing");
    assert_eq!(v.aead_counts().1, decrypts, "no payload decrypt");
    assert!(fx.events().iter().any(|e| matches!(
        e,
        VaultEvent::UseDenied {
            reason: crate::events::UseDenyReason::Integrity,
            sink: "browser_fill",
            ..
        }
    )));
    // The handle stays unusable (Corrupt) until the owner acts, even for the genuine origin.
    assert!(matches!(
        fill("https://login.example/signin").await.0,
        Err(TijoriError::Integrity(_))
    ));
}

#[tokio::test]
async fn sec_vlt_02_restore_old_version_row_and_head() {
    let fx = Fx::new();
    let v = fx.init().await;
    put_bearer(&v, "a", "secret-token-v1", "https://a.example").await;
    let old_row = row(&fx, &v, sc(1), "a", 1).await.unwrap();
    let old_head = head(&fx, &v, "a").await;
    v.rotate(sc(1), &h("a"), bearer("secret-token-v2"), None)
        .await
        .unwrap();
    // The writer restores the v1 row (with its wrapped DEK) and the validly MAC'd v1 head.
    put_row(&fx, &v, &old_row).await;
    fx.store
        .tamper_head(Fx::vid(&v), sc(1), &h("a"), |x| *x = Some(old_head.clone()))
        .await;
    // The live process never serves v1: its verified head still names v2.
    assert_eq!(
        use_header(&v, "a", "https://a.example/").await.0.unwrap(),
        "Bearer secret-token-v2"
    );
    // The next refresh or unseal sees a heads digest that the MAC'd vault row does not cover.
    let fresh = fx.open().await;
    assert_eq!(
        unseal(&fresh, PASS).await.unwrap_err(),
        TijoriError::Quarantined(QuarantineReason::VaultMacInvalid)
    );
    let (r, ran) = use_header(&fresh, "a", "https://a.example/").await;
    assert_eq!(
        r,
        Err(TijoriError::Quarantined(QuarantineReason::VaultMacInvalid))
    );
    assert!(!ran);
}

#[tokio::test]
async fn sec_vlt_02_lower_min_version() {
    let fx = Fx::new();
    let v = fx.init().await;
    put_bearer(&v, "a", "secret-token-v1", "https://a.example").await;
    let old_row = row(&fx, &v, sc(1), "a", 1).await.unwrap();
    v.rotate(sc(1), &h("a"), bearer("secret-token-v2"), None)
        .await
        .unwrap();
    put_row(&fx, &v, &old_row).await;
    // The current head with min_version (and current) lowered, MAC unchanged.
    fx.store
        .tamper_head(Fx::vid(&v), sc(1), &h("a"), |x| {
            let x = x.as_mut().unwrap();
            x.min_version = 1;
            x.current_version = 1;
        })
        .await;
    // Only min_version lowered.
    let fx2 = Fx::new();
    let v2 = fx2.init().await;
    put_bearer(&v2, "a", "secret-token-v1", "https://a.example").await;
    v2.rotate(sc(1), &h("a"), bearer("secret-token-v2"), None)
        .await
        .unwrap();
    fx2.store
        .tamper_head(Fx::vid(&v2), sc(1), &h("a"), |x| {
            x.as_mut().unwrap().min_version = 1;
        })
        .await;
    for (f, vault) in [(&fx, &v), (&fx2, &v2)] {
        let fresh = f.open().await;
        assert_eq!(
            unseal(&fresh, PASS).await.unwrap_err(),
            TijoriError::Quarantined(QuarantineReason::HeadMacInvalid)
        );
        assert!(
            use_header(&fresh, "a", "https://a.example/")
                .await
                .0
                .is_err()
        );
        // A live process catches it when it re-verifies the store after its next commit.
        let r = vault
            .put(PutRequest {
                scope: sc(1),
                handle: h("z"),
                kind: SecretKind::BearerToken,
                material: bearer("secret-token-z1"),
                pins: vec![origin("https://a.example")],
                label: String::new(),
            })
            .await;
        assert_eq!(
            r.unwrap_err(),
            TijoriError::Quarantined(QuarantineReason::HeadMacInvalid)
        );
        assert!(matches!(
            vault.state(),
            VaultState::Quarantined(QuarantineReason::HeadMacInvalid)
        ));
        assert!(
            use_header(vault, "a", "https://a.example/")
                .await
                .0
                .is_err()
        );
    }
}

#[tokio::test]
async fn sec_vlt_02_clear_tombstone() {
    let fx = Fx::new();
    let v = fx.init().await;
    put_bearer(&v, "a", "secret-token-v1", "https://a.example").await;
    let live_head = head(&fx, &v, "a").await;
    let live_row = row(&fx, &v, sc(1), "a", 1).await.unwrap();
    v.delete(sc(1), &h("a"), None).await.unwrap();
    assert_eq!(
        use_header(&v, "a", "https://a.example/").await.0,
        Err(TijoriError::Tombstoned)
    );
    // Clearing the flag in place breaks the head MAC.
    fx.store
        .tamper_head(Fx::vid(&v), sc(1), &h("a"), |x| {
            x.as_mut().unwrap().tombstoned = false;
        })
        .await;
    let fresh = fx.open().await;
    assert_eq!(
        unseal(&fresh, PASS).await.unwrap_err(),
        TijoriError::Quarantined(QuarantineReason::HeadMacInvalid)
    );
    // Restoring the pre-delete head and row (both genuine) breaks the heads digest.
    fx.store
        .tamper_head(Fx::vid(&v), sc(1), &h("a"), |x| {
            *x = Some(live_head.clone())
        })
        .await;
    put_row(&fx, &v, &live_row).await;
    let fresh = fx.open().await;
    assert_eq!(
        unseal(&fresh, PASS).await.unwrap_err(),
        TijoriError::Quarantined(QuarantineReason::VaultMacInvalid)
    );
    assert_eq!(
        use_header(&v, "a", "https://a.example/").await.0,
        Err(TijoriError::Tombstoned)
    );
}

#[tokio::test]
async fn sec_vlt_04_rotated_version_destroyed() {
    let fx = Fx::new();
    let v = fx.init().await;
    put_bearer(&v, "a", "secret-token-v1", "https://a.example").await;
    let v1 = row(&fx, &v, sc(1), "a", 1).await.unwrap();
    assert!(v1.sealed.is_some());
    v.rotate(sc(1), &h("a"), bearer("secret-token-v2"), None)
        .await
        .unwrap();
    // The old version's ciphertext and wrapped DEK are gone; its metadata stays for history.
    let after = row(&fx, &v, sc(1), "a", 1).await.unwrap();
    assert!(after.sealed.is_none());
    assert_eq!(after.destroyed_at_ms, Some(T0));
    assert_eq!(
        (after.label.as_str(), &after.pins),
        (v1.label.as_str(), &v1.pins)
    );
    let hist = v.history(sc(1), &h("a")).await.unwrap();
    assert_eq!(hist[0].destroyed_at_ms, Some(T0));
    assert_eq!(hist[1].destroyed_at_ms, None);
    // Nothing can decrypt it: the destroyed row fails the row check before any AEAD operation.
    let keys = v.with_live(|l| l.keys.clone()).unwrap();
    let hd = HeadRecord {
        current_version: 1,
        min_version: 1,
        ..head(&fx, &v, "a").await
    };
    assert_eq!(
        v.open_version(&keys, &Fx::vid(&v), &hd, Some(&after)).err(),
        Some(IntegrityWhat::VersionRow)
    );
    // Uses deliver v2 only; a plain rekey and a full rekey never bring v1 back.
    assert_eq!(
        use_header(&v, "a", "https://a.example/").await.0.unwrap(),
        "Bearer secret-token-v2"
    );
    v.rekey(crate::vault::RekeyOptions {
        full: true,
        passphrases: vec![(v.list_slots().await.unwrap()[0].slot_id, secret(PASS))],
        ..Default::default()
    })
    .await
    .unwrap();
    for n in 1..=2 {
        assert!(
            row(&fx, &v, sc(1), "a", n).await.unwrap().sealed.is_none(),
            "v{n}"
        );
    }
    assert_eq!(
        use_header(&v, "a", "https://a.example/").await.0.unwrap(),
        "Bearer secret-token-v2"
    );
}

#[tokio::test]
async fn sec_vlt_06_exact_origin_pins() {
    let pins = vec![canonical_pin(&origin("https://a.example")).unwrap()];
    assert_eq!(pins[0], "https://a.example:443");
    assert!(match_origin(&pins, "https://a.example/path").is_ok());
    for bad in [
        "https://a.example.evil/",
        "http://a.example/",
        "https://a.example:8443/",
        "https://x.a.example/",
        "https://a.example./",
        "https://a.example@evil.example/",
    ] {
        assert!(match_origin(&pins, bad).is_err(), "{bad}");
    }
    // The same decisions on the use path, with no plaintext for a refused target.
    let fx = Fx::new();
    let v = fx.init().await;
    put_bearer(&v, "a", "secret-token-a1", "https://a.example").await;
    assert!(use_header(&v, "a", "https://a.example/x").await.0.is_ok());
    for bad in [
        "https://a.example.evil/",
        "http://a.example/",
        "https://a.example:8443/",
    ] {
        let (r, ran) = use_header(&v, "a", bad).await;
        assert!(r.is_err() && !ran, "{bad}");
    }
}

#[tokio::test]
async fn sec_vlt_06_wildcard_pins() {
    let wild = |url: &str| PinSpec::Origin {
        url: url.to_owned(),
        allow_subdomains: true,
        insecure_loopback: false,
    };
    // Shared-hosting suffixes are refused at creation, even with the opt-in.
    for shared in [
        "https://*.githubusercontent.com",
        "https://*.github.io",
        "https://*.s3.amazonaws.com",
        "https://*.vercel.app",
    ] {
        assert_eq!(
            canonical_pin(&wild(shared)),
            Err(PinError::SharedHostingSuffix),
            "{shared}"
        );
    }
    assert_eq!(
        canonical_pin(&origin("https://*.example.com")),
        Err(PinError::WildcardNotAllowed)
    );
    let pins = vec![canonical_pin(&wild("https://*.example.com")).unwrap()];
    assert!(match_origin(&pins, "https://a.example.com/").is_ok());
    for bad in [
        "https://a.b.example.com/",
        "https://example.com/",
        "https://a.example.com.evil.net/",
        "http://a.example.com/",
    ] {
        assert!(match_origin(&pins, bad).is_err(), "{bad}");
    }
    // Through the vault: the wildcard secret reaches one label below the base only.
    let fx = Fx::new();
    let v = fx.init().await;
    v.put(PutRequest {
        scope: sc(1),
        handle: h("w"),
        kind: SecretKind::BearerToken,
        material: bearer("wildcard-token-1"),
        pins: vec![wild("https://*.example.com")],
        label: String::new(),
    })
    .await
    .unwrap();
    assert!(
        use_header(&v, "w", "https://a.example.com/")
            .await
            .0
            .is_ok()
    );
    let (r, ran) = use_header(&v, "w", "https://a.b.example.com/").await;
    assert!(matches!(r, Err(TijoriError::PinViolation { .. })) && !ran);
    let shared = v
        .put(PutRequest {
            scope: sc(1),
            handle: h("s"),
            kind: SecretKind::BearerToken,
            material: bearer("wildcard-token-2"),
            pins: vec![wild("https://*.github.io")],
            label: String::new(),
        })
        .await;
    assert_eq!(
        shared.unwrap_err(),
        TijoriError::InvalidPin(PinError::SharedHostingSuffix)
    );
}

/// Every byte the store and the checkpoint file hold, and the Debug text of every row and event.
async fn everything_stored(fx: &Fx, v: &Vault) -> (Vec<u8>, String) {
    let vid = Fx::vid(v);
    let s = &fx.store;
    let mut bytes = Vec::new();
    let mut text = String::new();
    let vault = s.load_vault(vid).await.unwrap().unwrap();
    for b in [
        &vault.heads_digest[..],
        &vault.slots_digest,
        &vault.checkpoint_pubkey,
        &vault.checkpoint_prev_pubkey,
        &vault.host_root_nonce,
        &vault.host_root_ct,
        &vault.mac,
    ] {
        bytes.extend_from_slice(b);
    }
    text.push_str(&format!("{vault:?}"));
    for slot in s.list_slots(vid).await.unwrap() {
        bytes.extend_from_slice(&slot.params);
        bytes.extend_from_slice(slot.wrap_nonce.as_ref().map_or(&[][..], |n| &n[..]));
        bytes.extend_from_slice(&slot.wrapped_mk);
        text.push_str(&format!("{slot:?}"));
    }
    for hd in s.list_heads(vid).await.unwrap() {
        bytes.extend_from_slice(&hd.mac);
        text.push_str(&format!("{hd:?}"));
        for r in s.list_versions(vid, hd.scope, &hd.handle).await.unwrap() {
            if let Some(p) = &r.sealed {
                for b in [
                    &p.dek_nonce[..],
                    &p.wrapped_dek,
                    &p.payload_nonce,
                    &p.payload_ct,
                ] {
                    bytes.extend_from_slice(b);
                }
            }
            text.push_str(&format!("{r:?}"));
        }
    }
    for c in s.checkpoints(vid).await {
        bytes.extend_from_slice(&c.body);
        bytes.extend_from_slice(&c.signature);
        text.push_str(&format!("{c:?}"));
    }
    bytes.extend(
        crate::store::CheckpointStore::read(&*fx.ckpt, vid)
            .unwrap()
            .unwrap(),
    );
    for e in fx.events() {
        text.push_str(&format!("{e:?}"));
    }
    text.push_str(&format!("{v:?}"));
    (bytes, text)
}

/// The forms a 32-byte key could take in stored bytes or text.
fn assert_absent(key: &[u8; 32], what: &str, bytes: &[u8], text: &str) {
    assert!(!bytes.windows(32).any(|w| w == key), "{what}: raw");
    assert!(!bytes.windows(16).any(|w| w == &key[..16]), "{what}: half");
    let hex: String = key.iter().map(|b| format!("{b:02x}")).collect();
    let dec = format!("{key:?}");
    let b64 = String::from_utf8(encode::base64(key, B64::Std, false).to_vec()).unwrap();
    for form in [hex.as_str(), &dec[1..dec.len() - 1], b64.as_str()] {
        assert!(!text.contains(form), "{what}: text");
        assert!(
            !bytes.windows(form.len()).any(|w| w == form.as_bytes()),
            "{what}: encoded"
        );
    }
}

#[tokio::test]
async fn sec_vlt_08_master_key_never_stored() {
    let fx = Fx::new();
    let v = fx.init().await;
    put_bearer(&v, "a", "secret-token-a1", "https://a.example").await;
    v.rotate(sc(1), &h("a"), bearer("secret-token-a2"), None)
        .await
        .unwrap();
    v.add_slot(NewSlot::Keychain {
        label: "kc".to_owned(),
    })
    .await
    .unwrap();
    let mut keys_seen = Vec::new();
    let snap = |v: &Vault| {
        v.with_live(|l| {
            [
                *l.keys.mk,
                *l.keys.kwk,
                *l.keys.hmk,
                *l.keys.csk,
                *l.keys.host_root,
            ]
        })
        .unwrap()
    };
    keys_seen.push(snap(&v));
    let pass_slot_id = v
        .list_slots()
        .await
        .unwrap()
        .into_iter()
        .find(|s| s.kind == crate::slots::SlotKind::Passphrase)
        .unwrap()
        .slot_id;
    v.rekey(crate::vault::RekeyOptions {
        rotate_host_root: true,
        passphrases: vec![(pass_slot_id, secret(PASS))],
        ..Default::default()
    })
    .await
    .unwrap();
    keys_seen.push(snap(&v));
    v.seal(SealMode::Full);
    let (bytes, text) = everything_stored(&fx, &v).await;
    assert!(bytes.len() > 1_000);
    let names = ["mk", "kwk", "hmk", "csk", "host_root"];
    for keys in &keys_seen {
        for (k, name) in keys.iter().zip(names) {
            assert_absent(k, name, &bytes, &text);
        }
    }
    // The keychain item holds a slot key, never the MK.
    let vid = Fx::vid(&v);
    let kc = v.list_slots().await.unwrap();
    for s in kc
        .iter()
        .filter(|s| s.kind == crate::slots::SlotKind::Keychain)
    {
        let item = crate::slots::KeychainBackend::get(
            &*fx.keychain,
            crate::slots::KEYCHAIN_SERVICE,
            &format!("{vid}/{}", s.slot_id),
        )
        .await
        .unwrap()
        .unwrap();
        for keys in &keys_seen {
            assert_ne!(item.as_slice(), &keys[0][..]);
        }
    }
}
