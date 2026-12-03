//! `aad_tamper_each_field` (spec 04 §7.2, Tests) and seal/open round trips with `SeededEntropy`.

use super::*;
use crate::error::IntegrityWhat;
use crate::records::VersionRecord;
use crate::store::VaultStore;

/// A vault with one ApiKeyHeader secret, its keys and its stored v1 row.
async fn setup() -> (Fx, Vault, VersionRecord) {
    let fx = Fx::new();
    let v = fx.init().await;
    v.put(PutRequest {
        scope: sc(1),
        handle: h("api"),
        kind: SecretKind::ApiKeyHeader {
            header: crate::ids::HeaderName::parse("x-api-key").unwrap(),
        },
        material: SecretMaterial::ApiKeyHeader {
            value: "api-key-value-123".into(),
        },
        pins: vec![origin("https://api.example"), origin("https://b.example")],
        label: "the label".to_owned(),
    })
    .await
    .unwrap();
    let row = fx
        .store
        .get_version(Fx::vid(&v), sc(1), &h("api"), 1)
        .await
        .unwrap()
        .unwrap();
    (fx, v, row)
}

#[tokio::test]
async fn aad_tamper_each_field_requested_identity() {
    let (_fx, v, row) = setup().await;
    let keys = v.with_live(|l| l.keys.clone()).unwrap();
    let vid = Fx::vid(&v);
    // The genuine identity opens.
    let dek = v
        .unwrap_dek(&keys, &vid, &sc(1), &h("api"), 1, &row)
        .unwrap();
    assert!(
        v.decrypt_payload(&dek, &vid, &sc(1), &h("api"), 1, &row)
            .is_ok()
    );
    // Tags 3–6: another vault, scope, handle or version asked for.
    let other_vault = VaultId(uuid::Uuid::from_bytes([0xee; 16]));
    let cases: [(VaultId, ScopeId, Handle, u32); 4] = [
        (other_vault, sc(1), h("api"), 1),
        (vid, sc(2), h("api"), 1),
        (vid, sc(1), h("api2"), 1),
        (vid, sc(1), h("api"), 2),
    ];
    for (vv, s, hh, n) in cases {
        assert_eq!(
            v.unwrap_dek(&keys, &vv, &s, &hh, n, &row).err(),
            Some(IntegrityWhat::DekWrap),
            "{vv} {s} {hh} {n}"
        );
        // The payload AAD binds the same identity: the right DEK under a wrong identity fails too.
        assert_eq!(
            v.decrypt_payload(&dek, &vv, &s, &hh, n, &row).err(),
            Some(IntegrityWhat::Payload)
        );
    }
}

#[tokio::test]
async fn aad_tamper_each_field_row_metadata() {
    let (fx, v, row) = setup().await;
    let vid = Fx::vid(&v);
    // Tags 7–10 come from the row: kind, kind param, pins, label.
    let edits: [fn(&mut VersionRecord); 6] = [
        |r| r.kind = 1,
        |r| r.kind_param = "x-other".to_owned(),
        |r| r.pins.push("https://evil.example:443".to_owned()),
        |r| r.pins = vec!["https://api.example:443".to_owned()],
        |r| r.label = "relabelled".to_owned(),
        |r| r.label.clear(),
    ];
    for edit in edits {
        let mut bad = row.clone();
        edit(&mut bad);
        fx.store
            .tamper_version(vid, sc(1), &h("api"), 1, |r| *r = Some(bad.clone()))
            .await;
        let (unwraps, decrypts) = v.aead_counts();
        let r = header(&v, "api", "https://api.example/").await;
        assert!(
            matches!(
                r,
                Err(TijoriError::Integrity(IntegrityWhat::DekWrap))
                    | Err(TijoriError::KindMismatch { .. })
            ),
            "{r:?}"
        );
        // Never a payload decrypt.
        assert_eq!(v.aead_counts().1, decrypts);
        assert!(v.aead_counts().0 <= unwraps + 1);
        // Restore and clear the corrupt mark for the next case.
        fx.store
            .tamper_version(vid, sc(1), &h("api"), 1, |r| *r = Some(row.clone()))
            .await;
        v.with_live_mut(|l| {
            l.corrupt.clear();
        })
        .unwrap();
    }
    assert_eq!(
        header(&v, "api", "https://api.example/").await.unwrap(),
        "api-key-value-123"
    );
}

#[tokio::test]
async fn aad_swap_wrapped_deks_between_versions_and_handles() {
    let fx = Fx::new();
    let v = fx.init().await;
    let vid = Fx::vid(&v);
    put_bearer(&v, "a", "secret-token-a1", "https://a.example").await;
    put_bearer(&v, "b", "secret-token-b1", "https://a.example").await;
    let a1 = fx
        .store
        .get_version(vid, sc(1), &h("a"), 1)
        .await
        .unwrap()
        .unwrap();
    v.rotate(sc(1), &h("a"), bearer("secret-token-a2"), None)
        .await
        .unwrap();
    // Between versions: v1's sealed payload placed in the v2 row.
    let a2 = fx
        .store
        .get_version(vid, sc(1), &h("a"), 2)
        .await
        .unwrap()
        .unwrap();
    let mut moved = a2.clone();
    moved.sealed = a1.sealed.clone();
    fx.store
        .tamper_version(vid, sc(1), &h("a"), 2, |r| *r = Some(moved))
        .await;
    assert_eq!(
        header(&v, "a", "https://a.example/").await.unwrap_err(),
        TijoriError::Integrity(IntegrityWhat::DekWrap)
    );
    // Between handles: a's sealed payload placed in b's row.
    let b1 = fx
        .store
        .get_version(vid, sc(1), &h("b"), 1)
        .await
        .unwrap()
        .unwrap();
    let mut moved = b1.clone();
    moved.sealed = a2.sealed.clone();
    fx.store
        .tamper_version(vid, sc(1), &h("b"), 1, |r| *r = Some(moved))
        .await;
    assert_eq!(
        header(&v, "b", "https://a.example/").await.unwrap_err(),
        TijoriError::Integrity(IntegrityWhat::DekWrap)
    );
    // Only the payload swapped (DEK wrap intact): the payload tag fails.
    let mut half = b1.clone();
    if let (Some(dst), Some(src)) = (half.sealed.as_mut(), a2.sealed.as_ref()) {
        dst.payload_ct.clone_from(&src.payload_ct);
        dst.payload_nonce = src.payload_nonce;
    }
    fx.store
        .tamper_version(vid, sc(1), &h("b"), 1, |r| *r = Some(half))
        .await;
    v.with_live_mut(|l| l.corrupt.clear()).unwrap();
    assert_eq!(
        header(&v, "b", "https://a.example/").await.unwrap_err(),
        TijoriError::Integrity(IntegrityWhat::Payload)
    );
}

#[tokio::test]
async fn aad_seal_open_roundtrip_every_kind() {
    let fx = Fx::new();
    let v = fx.init().await;
    let keys = v.with_live(|l| l.keys.clone()).unwrap();
    let vid = Fx::vid(&v);
    for (i, (kind, m)) in crate::material::tests::all_materials()
        .into_iter()
        .enumerate()
    {
        let hh = h(&format!("k{i}"));
        let kp = m.kind_param(&kind);
        let row = v
            .seal_version(
                &keys,
                &vid,
                sc(1),
                &hh,
                1,
                (
                    kind.code(),
                    kp,
                    vec!["https://a.example:443".to_owned()],
                    String::new(),
                ),
                &m,
                1,
            )
            .unwrap();
        let dek = v.unwrap_dek(&keys, &vid, &sc(1), &hh, 1, &row).unwrap();
        let back = v.decrypt_payload(&dek, &vid, &sc(1), &hh, 1, &row).unwrap();
        assert_eq!(
            back.encode().unwrap().as_slice(),
            m.encode().unwrap().as_slice()
        );
        // A WebLogin whose TOTP presence disagrees with the kind param fails as Payload.
        if kind.code() == 4 {
            let mut lie = row.clone();
            lie.kind_param = if row.kind_param == "totp" {
                String::new()
            } else {
                "totp".to_owned()
            };
            let lie = v
                .seal_version(
                    &keys,
                    &vid,
                    sc(1),
                    &hh,
                    1,
                    (4, lie.kind_param.clone(), lie.pins.clone(), String::new()),
                    &m,
                    1,
                )
                .unwrap();
            let dek = v.unwrap_dek(&keys, &vid, &sc(1), &hh, 1, &lie).unwrap();
            assert_eq!(
                v.decrypt_payload(&dek, &vid, &sc(1), &hh, 1, &lie).err(),
                Some(IntegrityWhat::Payload)
            );
        }
        // A destroyed row has nothing to open.
        let mut gone = row.clone();
        gone.sealed = None;
        assert_eq!(
            v.unwrap_dek(&keys, &vid, &sc(1), &hh, 1, &gone).err(),
            Some(IntegrityWhat::VersionRow)
        );
        assert_eq!(
            v.decrypt_payload(&dek, &vid, &sc(1), &hh, 1, &gone).err(),
            Some(IntegrityWhat::VersionRow)
        );
    }
}
