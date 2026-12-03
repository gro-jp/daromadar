//! Feature `age` (spec 04 §4.4, §17.1): age key slots, export and import.

use super::*;
use crate::age_crypt::tests::{ID1, ID2, identity, public_comment};
use crate::canon::Writer;
use crate::error::{AgeErrorKind, IntegrityWhat, LimitWhat, PinError, QuarantineReason};
use crate::events::{CommitOp, SealMode, UnsealFailReason};
use crate::ids::HeaderName;
use crate::secret::SecretBytes;
use crate::sinks::{EnvTarget, EnvVarSink};
use crate::slots::SlotKind;
use crate::store::VaultStore;
use crate::vault::{ExportTarget, ImportKey, ImportPolicy, OnConflict, RekeyOptions};

fn age_slot(id: &str) -> NewSlot {
    NewSlot::Age {
        label: "backup key".to_owned(),
        recipient: public_comment(id).to_owned(),
    }
}

fn age_input(id: &str) -> UnsealInput {
    UnsealInput::Age {
        slot: None,
        identity: secret(id),
    }
}

fn failed_reasons(fx: &Fx) -> Vec<UnsealFailReason> {
    fx.events()
        .iter()
        .filter_map(|e| match e {
            VaultEvent::UnsealFailed { reason, .. } => Some(*reason),
            _ => None,
        })
        .collect()
}

#[tokio::test]
async fn slot_age_opens_the_vault() {
    let fx = Fx::new();
    let v = fx.init().await;
    put_bearer(&v, "a", "secret-token-a1", "https://a.example").await;
    let slot = v.add_slot(age_slot(ID1)).await.unwrap();
    let row = fx
        .store
        .list_slots(Fx::vid(&v))
        .await
        .unwrap()
        .into_iter()
        .find(|s| s.slot_id == slot)
        .unwrap();
    assert_eq!(row.kind, SlotKind::Age);
    assert_eq!(row.wrap_nonce, None);
    assert!(row.wrapped_mk.starts_with(b"age-encryption.org/v1\n"));
    v.seal(SealMode::Full);
    fx.obs.clear();
    // The wrong identity is a bad credential and counts as a failure.
    assert_eq!(
        v.unseal(age_input(ID2), UnsealOptions::default())
            .await
            .unwrap_err(),
        TijoriError::BadCredential
    );
    assert_eq!(failed_reasons(&fx), [UnsealFailReason::AgeDecrypt]);
    assert_eq!(v.inner().failures, 1);
    // Identity text that does not parse never reaches a slot.
    for (text, kind) in [
        ("not an identity", AgeErrorKind::InvalidIdentity),
        ("AGE-PLUGIN-YUBIKEY-1QQQQ", AgeErrorKind::PluginIdentity),
    ] {
        assert_eq!(
            v.unseal(age_input(text), UnsealOptions::default())
                .await
                .unwrap_err(),
            TijoriError::Age(kind)
        );
    }
    assert_eq!(v.inner().failures, 1);
    let r = v
        .unseal(age_input(ID1), UnsealOptions::default())
        .await
        .unwrap();
    assert_eq!(r.slot_id, slot);
    assert_eq!(
        header(&v, "a", "https://a.example/").await.unwrap(),
        "Bearer secret-token-a1"
    );
    // A recipient that is not a native X25519 key is refused when the slot is added.
    assert_eq!(
        v.add_slot(NewSlot::Age {
            label: "ssh".to_owned(),
            recipient: "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIHsKLqeplhpW".to_owned(),
        })
        .await
        .unwrap_err(),
        TijoriError::Age(AgeErrorKind::UnsupportedRecipient)
    );
    assert_eq!(
        v.add_slot(NewSlot::Age {
            label: "x".repeat(65),
            recipient: public_comment(ID1).to_owned(),
        })
        .await
        .unwrap_err(),
        TijoriError::Limits(LimitWhat::Label)
    );
}

#[tokio::test]
async fn slot_age_binding_names_vault_and_slot() {
    let fx = Fx::new();
    let v = fx.init().await;
    let a = v.add_slot(age_slot(ID1)).await.unwrap();
    let b = v.add_slot(age_slot(ID1)).await.unwrap();
    v.seal(SealMode::Full);
    // A T3 writer swaps the two age files: each opens, but names the other slot.
    fx.store
        .tamper_slots(Fx::vid(&v), |slots| {
            let wa = slots[&a].wrapped_mk.clone();
            let wb = slots[&b].wrapped_mk.clone();
            slots.get_mut(&a).unwrap().wrapped_mk = wb;
            slots.get_mut(&b).unwrap().wrapped_mk = wa;
        })
        .await;
    fx.obs.clear();
    assert_eq!(
        v.unseal(
            UnsealInput::Age {
                slot: Some(b),
                identity: secret(ID1),
            },
            UnsealOptions::default()
        )
        .await
        .unwrap_err(),
        TijoriError::Integrity(IntegrityWhat::SlotBinding)
    );
    assert_eq!(failed_reasons(&fx), [UnsealFailReason::SlotCorrupt]);
    assert_state(&v, VaultState::Sealed);
}

#[tokio::test]
async fn init_with_age_slot_and_rekey_rewraps_it() {
    let fx = Fx::new();
    let v = fx.open().await;
    v.init(age_slot(ID1)).await.unwrap();
    put_bearer(&v, "a", "secret-token-a1", "https://a.example").await;
    let before = fx.store.list_slots(Fx::vid(&v)).await.unwrap()[0].clone();
    let r = v.rekey(RekeyOptions::default()).await.unwrap();
    assert_eq!(r.slots_kept, [before.slot_id]);
    let after = fx.store.list_slots(Fx::vid(&v)).await.unwrap()[0].clone();
    assert_eq!(after.params, before.params);
    assert_ne!(after.wrapped_mk, before.wrapped_mk);
    v.seal(SealMode::Full);
    v.unseal(age_input(ID1), UnsealOptions::default())
        .await
        .unwrap();
    assert_eq!(
        header(&v, "a", "https://a.example/").await.unwrap(),
        "Bearer secret-token-a1"
    );
}

#[tokio::test]
async fn age_slot_accepts_a_rollback() {
    let fx = Fx::new();
    let v = fx.init().await;
    v.add_slot(age_slot(ID1)).await.unwrap();
    let snap = fx.store.snapshot().await;
    put_bearer(&v, "a", "secret-token-a1", "https://a.example").await;
    v.seal(SealMode::Full);
    fx.store.restore_snapshot(snap).await;
    assert_eq!(
        v.unseal(age_input(ID1), UnsealOptions::default())
            .await
            .unwrap_err(),
        TijoriError::Quarantined(QuarantineReason::RollbackDetected)
    );
    let r = v
        .unseal(
            age_input(ID1),
            UnsealOptions {
                accept_rollback: true,
                ..UnsealOptions::default()
            },
        )
        .await
        .unwrap();
    assert!(r.rebaselined);
    assert_state(&v, VaultState::Unsealed);
}

/// Secrets of several kinds in two scopes, one of them deleted.
async fn fill(v: &Vault) {
    let put = |scope: u8, name: &str, kind: SecretKind, material: SecretMaterial| {
        v.put(PutRequest {
            scope: sc(scope),
            handle: h(name),
            kind,
            material,
            pins: vec![
                origin("https://a.example/login"),
                crate::pins::PinSpec::EnvVar {
                    name: "TOKEN".to_owned(),
                },
            ],
            label: format!("label {name}"),
        })
    };
    put(1, "a", SecretKind::BearerToken, bearer("secret-token-a1"))
        .await
        .unwrap();
    put(
        1,
        "api",
        SecretKind::ApiKeyHeader {
            header: HeaderName::parse("x-api-key").unwrap(),
        },
        SecretMaterial::ApiKeyHeader {
            value: "api-key-value-1".into(),
        },
    )
    .await
    .unwrap();
    put(
        2,
        "web",
        SecretKind::WebLogin,
        SecretMaterial::WebLogin {
            username: "user".into(),
            password: "web-password-1".into(),
            totp: Some(crate::material::TotpConfig {
                seed: SecretBytes::from(&b"12345678901234567890"[..]),
                algorithm: crate::material::TotpAlgorithm::Sha1,
                digits: 6,
                period_s: 30,
            }),
        },
    )
    .await
    .unwrap();
    put(
        2,
        "opaque",
        SecretKind::Opaque,
        SecretMaterial::Opaque {
            bytes: SecretBytes::from(&b"opaque-value-1"[..]),
        },
    )
    .await
    .unwrap();
    put(
        1,
        "gone",
        SecretKind::BearerToken,
        bearer("secret-token-gone"),
    )
    .await
    .unwrap();
    v.delete(sc(1), &h("gone"), None).await.unwrap();
}

/// Descriptors without the fields import does not keep (versions, times, verification).
async fn shapes(v: &Vault) -> Vec<(ScopeId, Handle, SecretKind, Vec<String>, String, bool)> {
    v.list(None)
        .await
        .unwrap()
        .into_iter()
        .map(|d| (d.scope, d.handle, d.kind, d.pins, d.label, d.has_totp))
        .collect()
}

async fn env(v: &Vault, scope: u8, name: &str) -> Result<String, TijoriError> {
    v.use_secret(
        EnvVarSink,
        UseRequest {
            scope: sc(scope),
            handle: h(name),
            target: EnvTarget {
                name: "TOKEN".to_owned(),
            },
            correlation: None,
        },
        async |d: crate::sinks::EnvDelivery| d.value.expose().to_owned(),
    )
    .await
}

#[tokio::test]
async fn export_import_roundtrip() {
    let fx = Fx::new();
    let a = fx.init().await;
    fill(&a).await;
    let bundle = a
        .export(ExportTarget::Recipient(public_comment(ID1).to_owned()))
        .await
        .unwrap();
    assert!(bundle.starts_with(b"age-encryption.org/v1\n"));
    let fx2 = Fx::new();
    let b = fx2.init().await;
    // The wrong identity opens nothing.
    assert_eq!(
        b.import(
            &bundle,
            ImportKey::Identity(&identity(ID2)),
            ImportPolicy {
                on_conflict: OnConflict::Fail
            }
        )
        .await
        .unwrap_err(),
        TijoriError::Age(AgeErrorKind::NoMatchingIdentity)
    );
    let id = identity(ID1);
    let key = || ImportKey::Identity(&id);
    let policy = |on_conflict| ImportPolicy { on_conflict };
    let r = b
        .import(&bundle, key(), policy(OnConflict::Fail))
        .await
        .unwrap();
    assert_eq!((r.imported, r.replaced, r.skipped), (4, 0, 0));
    assert_eq!(shapes(&b).await, shapes(&a).await);
    assert!(
        b.list(None)
            .await
            .unwrap()
            .iter()
            .all(|d| d.current_version == 1 && d.verified)
    );
    assert_eq!(env(&b, 1, "a").await.unwrap(), "secret-token-a1");
    assert_eq!(env(&b, 1, "api").await.unwrap(), "api-key-value-1");
    assert_eq!(env(&b, 2, "opaque").await.unwrap(), "opaque-value-1");
    assert_eq!(
        b.describe(sc(1), &h("gone")).await.unwrap_err(),
        TijoriError::NotFound
    );
    // The imported values are scrubbed.
    let (out, _) = b.scrubber().scrub_str("web-password-1");
    assert_eq!(out, "[REDACTED:vault://test/web]");
    // A second import: Skip keeps everything and commits nothing; Fail refuses; Replace makes version 2.
    let counter = b.with_live(|l| l.vault.counter).unwrap();
    let r = b
        .import(&bundle, key(), policy(OnConflict::Skip))
        .await
        .unwrap();
    assert_eq!((r.counter, r.imported, r.skipped), (None, 0, 4));
    assert_eq!(
        b.import(&bundle, key(), policy(OnConflict::Fail))
            .await
            .unwrap_err(),
        TijoriError::AlreadyExists
    );
    assert_eq!(b.with_live(|l| l.vault.counter).unwrap(), counter);
    let r = b
        .import(&bundle, key(), policy(OnConflict::Replace))
        .await
        .unwrap();
    assert_eq!((r.counter, r.replaced), (Some(counter + 1), 4));
    assert!(
        b.list(None)
            .await
            .unwrap()
            .iter()
            .all(|d| d.current_version == 2)
    );
    assert_eq!(env(&b, 1, "a").await.unwrap(), "secret-token-a1");
    // Export requires Unsealed.
    a.seal(SealMode::KeepScrubber);
    assert_eq!(
        a.export(ExportTarget::Recipient(public_comment(ID1).to_owned()))
            .await
            .unwrap_err(),
        TijoriError::Sealed
    );
    assert_eq!(
        a.import(&bundle, key(), policy(OnConflict::Skip))
            .await
            .unwrap_err(),
        TijoriError::Sealed
    );
}

/// An export plaintext built by hand from `entries` (each a finished entry record), encrypted to ID1.
fn bundle_of(entries: &[Vec<u8>]) -> Vec<u8> {
    let mut w = Writer::new("tijori.export.v1");
    w.uuid(2, &uuid::Uuid::nil()).u64(3, 1).i64(4, T0);
    for e in entries {
        w.bytes(5, e);
    }
    crate::age_crypt::seal_to(&identity(ID1).recipient(), &w.finish()).unwrap()
}

fn entry(name: &str, pin: &str) -> Vec<u8> {
    entry_with(name, pin, "")
}

/// A bearer-token entry with the given kind param (a bearer token has none).
fn entry_with(name: &str, pin: &str, kind_param: &str) -> Vec<u8> {
    let mut e = Writer::new("tijori.export-entry.v1");
    e.uuid(2, &sc(1).0)
        .str(3, h(name).as_str())
        .u8(4, 1)
        .str(5, kind_param)
        .str_list(6, &[pin.to_owned()])
        .str(7, "")
        .bytes(8, &bearer("imported-token-1").encode().unwrap());
    e.finish().to_vec()
}

#[tokio::test]
async fn import_is_one_commit() {
    let fx = Fx::new();
    let v = fx.init().await;
    let id = identity(ID1);
    let policy = ImportPolicy {
        on_conflict: OnConflict::Fail,
    };
    let before = v.with_live(|l| l.vault.counter).unwrap();
    fx.obs.clear();
    let ok = bundle_of(&[
        entry("x", "https://a.example"),
        entry("y", "https://a.example"),
        entry("z", "https://*.example.com"),
    ]);
    let r = v.import(&ok, ImportKey::Identity(&id), policy).await;
    // The wildcard needs the opt-in, which import re-derives from the canonical form, so it is accepted.
    let r = r.unwrap();
    assert_eq!(r.counter, Some(before + 1));
    assert_eq!(r.imported, 3);
    let commits: Vec<CommitOp> = fx
        .events()
        .iter()
        .filter_map(|e| match e {
            VaultEvent::Committed { op, .. } => Some(*op),
            _ => None,
        })
        .collect();
    assert_eq!(commits, [CommitOp::Import]);
    // One entry that does not validate refuses the whole bundle: nothing is applied.
    let counter = v.with_live(|l| l.vault.counter).unwrap();
    for (bad, err) in [
        (
            bundle_of(&[
                entry("p", "https://a.example"),
                entry("q", "http://a.example"),
            ]),
            TijoriError::InvalidPin(PinError::InsecureScheme),
        ),
        (
            bundle_of(&[
                entry("p", "https://a.example"),
                entry("p", "https://a.example"),
            ]),
            TijoriError::InvalidInput("duplicate handle in import bundle"),
        ),
        (
            crate::age_crypt::seal_to(&id.recipient(), b"not a bundle").unwrap(),
            TijoriError::InvalidInput("import bundle"),
        ),
    ] {
        assert_eq!(
            v.import(&bad, ImportKey::Identity(&id), policy)
                .await
                .unwrap_err(),
            err
        );
    }
    assert_eq!(v.with_live(|l| l.vault.counter).unwrap(), counter);
    assert_eq!(
        v.describe(sc(1), &h("p")).await.unwrap_err(),
        TijoriError::NotFound
    );
}

#[tokio::test]
async fn import_revives_a_deleted_handle_and_checks_kind_params() {
    let fx = Fx::new();
    let v = fx.init().await;
    let id = identity(ID1);
    let policy = ImportPolicy {
        on_conflict: OnConflict::Fail,
    };
    put_bearer(&v, "x", "secret-token-x1", "https://a.example").await;
    v.delete(sc(1), &h("x"), None).await.unwrap();
    // A tombstoned handle takes the import as its next version, as `put` would.
    let r = v
        .import(
            &bundle_of(&[entry("x", "https://a.example")]),
            ImportKey::Identity(&id),
            policy,
        )
        .await
        .unwrap();
    assert_eq!((r.imported, r.replaced, r.skipped), (1, 0, 0));
    assert_eq!(v.describe(sc(1), &h("x")).await.unwrap().current_version, 2);
    assert_eq!(
        header(&v, "x", "https://a.example/").await.unwrap(),
        "Bearer imported-token-1"
    );
    // A kind param the material does not have refuses the bundle.
    assert_eq!(
        v.import(
            &bundle_of(&[entry_with("y", "https://a.example", "totp")]),
            ImportKey::Identity(&id),
            policy
        )
        .await
        .unwrap_err(),
        TijoriError::InvalidInput("import bundle")
    );
}

#[tokio::test]
async fn import_respects_the_scrub_pattern_limit() {
    let fx = Fx::new();
    let v = fx
        .open_with(VaultConfig {
            scrub: crate::scrub::ScrubConfig {
                max_patterns: 1,
                ..crate::scrub::ScrubConfig::default()
            },
            ..Fx::cfg()
        })
        .await;
    v.init(pass_slot(PASS)).await.unwrap();
    let counter = v.with_live(|l| l.vault.counter).unwrap();
    assert_eq!(
        v.import(
            &bundle_of(&[entry("x", "https://a.example")]),
            ImportKey::Identity(&identity(ID1)),
            ImportPolicy {
                on_conflict: OnConflict::Fail
            }
        )
        .await
        .unwrap_err(),
        TijoriError::Limits(LimitWhat::ScrubPatterns)
    );
    assert_eq!(v.with_live(|l| l.vault.counter).unwrap(), counter);
}

#[tokio::test]
async fn export_quarantines_on_a_head_tampered_without_a_commit() {
    let fx = Fx::new();
    let v = fx.init().await;
    put_bearer(&v, "a", "secret-token-a1", "https://a.example").await;
    // The counter does not move, so the refresh inside export sees nothing; the row check after it does.
    fx.store
        .tamper_head(Fx::vid(&v), sc(1), &h("a"), |hd| {
            hd.as_mut().unwrap().min_version = 0
        })
        .await;
    assert_eq!(
        v.export(ExportTarget::Recipient(public_comment(ID1).to_owned()))
            .await
            .unwrap_err(),
        TijoriError::Quarantined(QuarantineReason::HeadMacInvalid)
    );
}

#[tokio::test]
async fn export_refuses_a_corrupt_version() {
    let fx = Fx::new();
    let v = fx.init().await;
    put_bearer(&v, "a", "secret-token-a1", "https://a.example").await;
    fx.store
        .tamper_version(Fx::vid(&v), sc(1), &h("a"), 1, |r| {
            r.as_mut().unwrap().label = "relabelled".to_owned();
        })
        .await;
    assert_eq!(
        v.export(ExportTarget::Recipient(public_comment(ID1).to_owned()))
            .await
            .unwrap_err(),
        TijoriError::Integrity(IntegrityWhat::DekWrap)
    );
    assert_eq!(
        v.export(ExportTarget::Recipient("age1notakey".to_owned()))
            .await
            .unwrap_err(),
        TijoriError::Age(AgeErrorKind::InvalidRecipient)
    );
}

/// Passphrase exports use age's scrypt recipient, whose work factor age calibrates to about one second on the
/// machine that encrypts, and decryption repeats that work: too slow for the fast tier.
mod slow {
    use super::*;

    #[tokio::test]
    async fn export_import_passphrase_roundtrip() {
        let fx = Fx::new();
        let a = fx.init().await;
        put_bearer(&a, "a", "secret-token-a1", "https://a.example").await;
        let bundle = a
            .export(ExportTarget::Passphrase(secret("export passphrase 1")))
            .await
            .unwrap();
        assert!(bundle.starts_with(b"age-encryption.org/v1\n"));
        let fx2 = Fx::new();
        let b = fx2.init().await;
        let policy = ImportPolicy {
            on_conflict: OnConflict::Fail,
        };
        // A wrong passphrase, and an X25519 identity, open no stanza of a passphrase bundle.
        for key in [
            ImportKey::Passphrase(secret("another passphrase")),
            ImportKey::Identity(&identity(ID1)),
        ] {
            assert_eq!(
                b.import(&bundle, key, policy).await.unwrap_err(),
                TijoriError::Age(AgeErrorKind::NoMatchingIdentity)
            );
        }
        let r = b
            .import(
                &bundle,
                ImportKey::Passphrase(secret("export passphrase 1")),
                policy,
            )
            .await
            .unwrap();
        assert_eq!((r.imported, r.counter.is_some()), (1, true));
        assert_eq!(
            header(&b, "a", "https://a.example/").await.unwrap(),
            "Bearer secret-token-a1"
        );
    }
}
