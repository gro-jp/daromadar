//! `state_machine_table`: one test per row of spec 04 §5, including the throttle timings with `FixedClock`.

use super::*;
use crate::error::{IntegrityWhat, QuarantineReason};
use crate::events::{CommitOp, SealMode, UnsealFailReason};
use crate::ids::HostKeyLabel;
use crate::store::CheckpointStore;

#[tokio::test]
async fn sm_uninitialized_init_unseals_and_checkpoints() {
    let fx = Fx::new();
    let v = fx.open().await;
    assert_state(&v, VaultState::Uninitialized);
    assert_eq!(v.vault_id(), None);
    let r = v.init(pass_slot(PASS)).await.unwrap();
    assert_eq!(r.counter, 1);
    assert_state(&v, VaultState::Unsealed);
    assert!(v.scrubber().armed());
    assert!(fx.ckpt.read(r.vault_id).unwrap().is_some());
    let ev = fx.events();
    assert!(ev.contains(&VaultEvent::CheckpointWritten { counter: 1 }));
    assert!(ev.iter().any(|e| matches!(
        e,
        VaultEvent::Committed {
            op: CommitOp::Init,
            counter: 1,
            ..
        }
    )));
    assert_eq!(
        v.init(pass_slot(PASS)).await.unwrap_err(),
        TijoriError::AlreadyInitialized
    );
    // A second handle on the same store opens Sealed, and init there loses the race.
    let v2 = fx.open().await;
    assert_state(&v2, VaultState::Sealed);
    assert_eq!(
        v2.init(pass_slot(PASS)).await.unwrap_err(),
        TijoriError::AlreadyInitialized
    );
    assert!(format!("{v:?}").contains("Unsealed"));
    assert_eq!(v.config().unseal_backoff_after, 5);
}

#[tokio::test]
async fn sm_uninitialized_other_ops_fail() {
    let fx = Fx::new();
    let v = fx.open().await;
    assert_eq!(
        unseal(&v, PASS).await.unwrap_err(),
        TijoriError::Uninitialized
    );
    assert_eq!(v.list(None).await.unwrap_err(), TijoriError::Uninitialized);
    assert_eq!(
        v.list_slots().await.unwrap_err(),
        TijoriError::Uninitialized
    );
    assert_eq!(
        v.derive_subkey(&HostKeyLabel::parse("a/v1").unwrap())
            .unwrap_err(),
        TijoriError::Uninitialized
    );
    assert_eq!(
        header(&v, "a", "https://a.example/").await.unwrap_err(),
        TijoriError::Uninitialized
    );
    assert_eq!(
        v.delete(sc(1), &h("a"), None).await.unwrap_err(),
        TijoriError::Uninitialized
    );
    assert_eq!(v.refresh().await.unwrap_err(), TijoriError::Uninitialized);
    assert_eq!(
        v.pin_check(sc(1), &h("a"), "https://a").await.unwrap_err(),
        TijoriError::Uninitialized
    );
    v.seal(SealMode::Full);
    assert_state(&v, VaultState::Uninitialized);
}

#[tokio::test]
async fn sm_open_picks_the_only_vault_and_refuses_ambiguity() {
    let fx = Fx::new();
    let v = fx.init().await;
    let vid = Fx::vid(&v);
    assert_eq!(fx.open().await.vault_id(), Some(vid));
    // Configured id without a row: Uninitialized, and init uses that id.
    let other = VaultId(uuid::Uuid::from_bytes([0xab; 16]));
    let cfg = VaultConfig {
        vault_id: Some(other),
        ..Fx::cfg()
    };
    let v2 = fx.open_with(cfg.clone()).await;
    assert_state(&v2, VaultState::Uninitialized);
    assert_eq!(v2.init(pass_slot(PASS)).await.unwrap().vault_id, other);
    assert!(matches!(
        Vault::open(Fx::cfg(), fx.deps()).await,
        Err(TijoriError::Unsupported(_))
    ));
}

#[tokio::test]
async fn sm_sealed_bad_credential_counts_and_alarms() {
    let fx = Fx::new();
    let v = fx.init().await;
    v.seal(SealMode::KeepScrubber);
    fx.obs.clear();
    assert_eq!(
        unseal(&v, "wrong").await.unwrap_err(),
        TijoriError::BadCredential
    );
    assert_state(&v, VaultState::Sealed);
    assert_eq!(v.inner().failures, 1);
    assert!(fx.events().iter().any(|e| matches!(
        e,
        VaultEvent::UnsealFailed {
            reason: UnsealFailReason::BadCredential,
            ..
        }
    )));
    let r = unseal(&v, PASS).await.unwrap();
    assert_eq!(v.inner().failures, 0);
    assert!(!r.rebaselined && !r.catch_up_checkpoint);
    assert!(
        fx.events()
            .iter()
            .any(|e| matches!(e, VaultEvent::Unsealed { .. }))
    );
    assert_eq!(
        unseal(&v, PASS).await.unwrap_err(),
        TijoriError::Unsupported("vault is already unsealed")
    );
}

#[tokio::test]
async fn sm_sealed_throttle_timings() {
    let fx = Fx::new();
    let v = fx.init().await;
    v.seal(SealMode::KeepScrubber);
    for _ in 0..5 {
        assert_eq!(
            unseal(&v, "wrong").await.unwrap_err(),
            TijoriError::BadCredential
        );
    }
    fx.obs.clear();
    // n = 5: 1000 ms; the throttled attempt reaches no slot and emits nothing.
    assert_eq!(
        unseal(&v, PASS).await.unwrap_err(),
        TijoriError::UnsealThrottled {
            retry_after_ms: 1000
        }
    );
    assert!(fx.events().is_empty());
    fx.clock.advance_ms(400);
    assert_eq!(
        unseal(&v, PASS).await.unwrap_err(),
        TijoriError::UnsealThrottled {
            retry_after_ms: 600
        }
    );
    fx.clock.advance_ms(600);
    assert_eq!(
        unseal(&v, "wrong").await.unwrap_err(),
        TijoriError::BadCredential
    );
    // n = 6: 2000 ms.
    assert_eq!(
        unseal(&v, PASS).await.unwrap_err(),
        TijoriError::UnsealThrottled {
            retry_after_ms: 2000
        }
    );
    // Cap at 60 s.
    v.inner().failures = 40;
    assert_eq!(
        unseal(&v, PASS).await.unwrap_err(),
        TijoriError::UnsealThrottled {
            retry_after_ms: 60_000
        }
    );
    fx.clock.advance_ms(60_000);
    unseal(&v, PASS).await.unwrap();
    assert_state(&v, VaultState::Unsealed);
}

#[tokio::test]
async fn sm_sealed_integrity_failure_quarantines() {
    let fx = Fx::new();
    let v = fx.init().await;
    let vid = Fx::vid(&v);
    v.seal(SealMode::KeepScrubber);
    fx.store.tamper_vault(vid, |r| r.mac[0] ^= 1).await;
    assert_eq!(
        unseal(&v, PASS).await.unwrap_err(),
        TijoriError::Quarantined(QuarantineReason::VaultMacInvalid)
    );
    assert_state(
        &v,
        VaultState::Quarantined(QuarantineReason::VaultMacInvalid),
    );
    assert!(fx.events().iter().any(|e| matches!(
        e,
        VaultEvent::IntegrityAlarm {
            what: IntegrityWhat::VaultMac,
            ..
        }
    )));
    // Quarantined: everything else is refused, keys are gone.
    assert_eq!(
        unseal(&v, PASS).await.unwrap_err(),
        TijoriError::Quarantined(QuarantineReason::VaultMacInvalid)
    );
    assert_eq!(
        put_bearer_err(&v).await,
        TijoriError::Quarantined(QuarantineReason::VaultMacInvalid)
    );
    assert_eq!(
        v.derive_subkey(&HostKeyLabel::parse("a/v1").unwrap())
            .unwrap_err(),
        TijoriError::Quarantined(QuarantineReason::VaultMacInvalid)
    );
    // accept_rollback does not launder a bad MAC.
    let r = v
        .unseal(
            pass_input(PASS),
            UnsealOptions {
                accept_rollback: true,
                accept_missing_checkpoint: true,
            },
        )
        .await;
    assert_eq!(
        r.unwrap_err(),
        TijoriError::Quarantined(QuarantineReason::VaultMacInvalid)
    );
}

async fn put_bearer_err(v: &Vault) -> TijoriError {
    v.put(PutRequest {
        scope: sc(1),
        handle: h("x"),
        kind: SecretKind::BearerToken,
        material: bearer("tok-tok-tok"),
        pins: vec![origin("https://a.example")],
        label: String::new(),
    })
    .await
    .unwrap_err()
}

#[tokio::test]
async fn sm_unsealed_seal_drops_keys() {
    let fx = Fx::new();
    let v = fx.init().await;
    put_bearer(&v, "a", "secret-token-a1", "https://a.example").await;
    v.seal(SealMode::KeepScrubber);
    assert_state(&v, VaultState::Sealed);
    assert!(v.scrubber().armed());
    assert_eq!(
        v.derive_subkey(&HostKeyLabel::parse("a/v1").unwrap())
            .unwrap_err(),
        TijoriError::Sealed
    );
    assert_eq!(
        header(&v, "a", "https://a.example/").await.unwrap_err(),
        TijoriError::Sealed
    );
    assert!(fx.events().iter().any(|e| matches!(
        e,
        VaultEvent::UseDenied {
            reason: crate::events::UseDenyReason::Sealed,
            ..
        }
    )));
    assert_eq!(put_bearer_err(&v).await, TijoriError::Sealed);
    v.seal(SealMode::Full); // no-op while sealed
    assert!(v.scrubber().armed());
    unseal(&v, PASS).await.unwrap();
    v.seal(SealMode::Full);
    assert!(!v.scrubber().armed());
    assert!(fx.events().contains(&VaultEvent::Sealed {
        mode: SealMode::Full
    }));
}

#[tokio::test]
async fn sm_unsealed_store_ahead_refreshes() {
    let fx = Fx::new();
    let a = fx.init().await;
    let b = fx.reopen().await;
    put_bearer(&b, "x", "token-from-b-1", "https://a.example").await;
    // a's cache is behind; the use refreshes first.
    assert_eq!(
        header(&a, "x", "https://a.example/").await.unwrap(),
        "Bearer token-from-b-1"
    );
    let r = a.refresh().await.unwrap();
    assert_eq!(r.previous_counter, r.counter);
    // a writes after b wrote again: refresh, then commit.
    b.rotate(sc(1), &h("x"), bearer("token-from-b-2"), None)
        .await
        .unwrap();
    assert_eq!(
        a.rotate(sc(1), &h("x"), bearer("token-from-a-3"), Some(2))
            .await
            .unwrap(),
        3
    );
    assert_eq!(
        header(&b, "x", "https://a.example/").await.unwrap(),
        "Bearer token-from-a-3"
    );
}

#[tokio::test]
async fn sm_unsealed_store_behind_quarantines() {
    let fx = Fx::new();
    let v = fx.init().await;
    let snap = fx.store.snapshot().await;
    put_bearer(&v, "a", "secret-token-a1", "https://a.example").await;
    fx.store.restore_snapshot(snap).await;
    assert_eq!(
        header(&v, "a", "https://a.example/").await.unwrap_err(),
        TijoriError::Quarantined(QuarantineReason::RollbackDetected)
    );
    assert!(fx.events().iter().any(|e| matches!(
        e,
        VaultEvent::RollbackDetected {
            db_counter: 1,
            checkpoint_counter: 2
        }
    )));
}

#[tokio::test]
async fn sm_unsealed_vault_row_gone_quarantines() {
    let fx = Fx::new();
    let v = fx.init().await;
    fx.store
        .restore_snapshot(crate::mem::MemSnapshot::default())
        .await;
    assert_eq!(
        v.refresh().await.unwrap_err(),
        TijoriError::Quarantined(QuarantineReason::VaultMacInvalid)
    );
}

#[tokio::test]
async fn sm_unsealed_one_version_failing_aad_marks_only_that_handle() {
    let fx = Fx::new();
    let v = fx.init().await;
    let vid = Fx::vid(&v);
    put_bearer(&v, "a", "secret-token-a1", "https://a.example").await;
    put_bearer(&v, "b", "secret-token-b1", "https://a.example").await;
    v.seal(SealMode::KeepScrubber);
    fx.store
        .tamper_version(vid, sc(1), &h("a"), 1, |r| {
            r.as_mut().unwrap().label.push('!')
        })
        .await;
    let r = unseal(&v, PASS).await.unwrap();
    assert_eq!(r.corrupt, 1);
    assert_state(&v, VaultState::Unsealed);
    assert_eq!(
        header(&v, "a", "https://a.example/").await.unwrap_err(),
        TijoriError::Integrity(IntegrityWhat::DekWrap)
    );
    assert_eq!(
        header(&v, "b", "https://a.example/").await.unwrap(),
        "Bearer secret-token-b1"
    );
    assert!(fx.events().iter().any(|e| matches!(
        e,
        VaultEvent::IntegrityAlarm {
            what: IntegrityWhat::DekWrap,
            handle: Some(_),
            ..
        }
    )));
    // A corrupt handle cannot be rotated (its pins are unverifiable) but can be deleted.
    assert_eq!(
        v.rotate(sc(1), &h("a"), bearer("new-token-a2"), None)
            .await
            .unwrap_err(),
        TijoriError::Integrity(IntegrityWhat::DekWrap)
    );
    v.delete(sc(1), &h("a"), None).await.unwrap();
}

#[tokio::test]
async fn sm_entropy_failure_is_reported() {
    let fx = Fx::new();
    let v = fx.open().await;
    fx.entropy.set_failing(true);
    assert_eq!(
        v.init(pass_slot(PASS)).await.unwrap_err(),
        TijoriError::Entropy
    );
    assert_state(&v, VaultState::Uninitialized);
}
