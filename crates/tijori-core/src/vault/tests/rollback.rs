//! Rollback and checkpoint tests (spec 04 §9.4–§9.6).

use super::*;
use crate::crypto;
use crate::error::{IntegrityWhat, QuarantineReason};
use crate::events::{CommitOp, SealMode};
use crate::records::{checkpoint_body, checkpoint_file, decode_checkpoint};
use crate::store::{CheckpointStore, VaultStore};
use crate::vault::unseal::{CkptOk, compare_checkpoint};

fn accept() -> UnsealOptions {
    UnsealOptions {
        accept_rollback: true,
        accept_missing_checkpoint: false,
    }
}

#[tokio::test]
async fn rollback_old_version_row() {
    let fx = Fx::new();
    let v = fx.init().await;
    let vid = Fx::vid(&v);
    put_bearer(&v, "a", "secret-token-v1", "https://a.example").await;
    let old = fx
        .store
        .get_version(vid, sc(1), &h("a"), 1)
        .await
        .unwrap()
        .unwrap();
    v.rotate(sc(1), &h("a"), bearer("secret-token-v2"), Some(1))
        .await
        .unwrap();
    // Restore the v1 row with its original wrapped DEK: the head still names v2.
    fx.store
        .tamper_version(vid, sc(1), &h("a"), 1, |r| *r = Some(old))
        .await;
    assert_eq!(
        header(&v, "a", "https://a.example/").await.unwrap(),
        "Bearer secret-token-v2"
    );
    // Forcing head.current = 1 without a valid MAC: the next refresh (after another writer's commit) quarantines.
    let other = fx.reopen().await;
    put_bearer(&other, "z", "secret-token-z1", "https://a.example").await;
    fx.store
        .tamper_head(vid, sc(1), &h("a"), |hd| {
            let hd = hd.as_mut().unwrap();
            hd.current_version = 1;
            hd.min_version = 1;
        })
        .await;
    assert_eq!(
        v.refresh().await.unwrap_err(),
        TijoriError::Quarantined(QuarantineReason::HeadMacInvalid)
    );
    // Lowering min_version is caught the same way at unseal.
    let fx = Fx::new();
    let v = fx.init().await;
    put_bearer(&v, "a", "secret-token-v1", "https://a.example").await;
    v.rotate(sc(1), &h("a"), bearer("secret-token-v2"), None)
        .await
        .unwrap();
    v.seal(SealMode::KeepScrubber);
    fx.store
        .tamper_head(Fx::vid(&v), sc(1), &h("a"), |hd| {
            hd.as_mut().unwrap().min_version = 1
        })
        .await;
    assert_eq!(
        unseal(&v, PASS).await.unwrap_err(),
        TijoriError::Quarantined(QuarantineReason::HeadMacInvalid)
    );
    // A vault row whose counter was bumped without its MAC.
    let fx = Fx::new();
    let v = fx.init().await;
    fx.store.tamper_vault(Fx::vid(&v), |r| r.counter += 1).await;
    assert_eq!(
        v.refresh().await.unwrap_err(),
        TijoriError::Quarantined(QuarantineReason::VaultMacInvalid)
    );
}

#[tokio::test]
async fn rollback_old_head_row() {
    let fx = Fx::new();
    let v = fx.init().await;
    let vid = Fx::vid(&v);
    put_bearer(&v, "a", "secret-token-v1", "https://a.example").await;
    let old_head = fx.store.list_heads(vid).await.unwrap()[0].clone();
    v.rotate(sc(1), &h("a"), bearer("secret-token-v2"), None)
        .await
        .unwrap();
    v.seal(SealMode::KeepScrubber);
    // A previously valid head (its MAC verifies) no longer matches the MAC'd heads digest.
    fx.store
        .tamper_head(vid, sc(1), &h("a"), |hd| *hd = Some(old_head))
        .await;
    assert_eq!(
        unseal(&v, PASS).await.unwrap_err(),
        TijoriError::Quarantined(QuarantineReason::VaultMacInvalid)
    );
}

#[tokio::test]
async fn rollback_whole_db() {
    let fx = Fx::new();
    let v = fx.init().await;
    put_bearer(&v, "a", "secret-token-v1", "https://a.example").await;
    let snap = fx.store.snapshot().await;
    v.rotate(sc(1), &h("a"), bearer("secret-token-v2"), None)
        .await
        .unwrap();
    v.rotate(sc(1), &h("a"), bearer("secret-token-v3"), None)
        .await
        .unwrap();
    v.seal(SealMode::Full);
    fx.store.restore_snapshot(snap).await;
    let v = fx.open().await;
    assert_eq!(
        unseal(&v, PASS).await.unwrap_err(),
        TijoriError::Quarantined(QuarantineReason::RollbackDetected)
    );
    assert!(fx.events().iter().any(|e| matches!(
        e,
        VaultEvent::RollbackDetected {
            db_counter: 2,
            checkpoint_counter: 4
        }
    )));
    // Accepted with the passphrase: re-baseline above the checkpoint, new checkpoint written.
    let r = v.unseal(pass_input(PASS), accept()).await.unwrap();
    assert!(r.rebaselined);
    assert_eq!(r.counter, 5);
    assert_state(&v, VaultState::Unsealed);
    assert_eq!(
        header(&v, "a", "https://a.example/").await.unwrap(),
        "Bearer secret-token-v1"
    );
    let c = decode_checkpoint(&fx.ckpt.read(Fx::vid(&v)).unwrap().unwrap()).unwrap();
    assert_eq!(c.counter, 5);
    assert!(
        fx.events()
            .contains(&VaultEvent::RollbackAccepted { counter: 5 })
    );
    assert!(fx.events().iter().any(|e| matches!(
        e,
        VaultEvent::Committed {
            op: CommitOp::Rebaseline,
            ..
        }
    )));
    // Re-open: clean.
    assert_state(&fx.reopen().await, VaultState::Unsealed);
}

#[tokio::test]
async fn rollback_accept_refused_for_keychain() {
    let fx = Fx::new();
    let v = fx.init().await;
    v.add_slot(NewSlot::Keychain {
        label: "kc".to_owned(),
    })
    .await
    .unwrap();
    let snap = fx.store.snapshot().await;
    put_bearer(&v, "a", "secret-token-v1", "https://a.example").await;
    v.seal(SealMode::Full);
    fx.store.restore_snapshot(snap).await;
    let v = fx.open().await;
    let r = v
        .unseal(UnsealInput::Keychain { slot: None }, accept())
        .await;
    assert_eq!(
        r.unwrap_err(),
        TijoriError::Quarantined(QuarantineReason::RollbackDetected)
    );
    let r = v
        .unseal(UnsealInput::Keychain { slot: None }, accept())
        .await;
    assert_eq!(
        r.unwrap_err(),
        TijoriError::Quarantined(QuarantineReason::RollbackDetected)
    );
    assert!(
        v.unseal(pass_input(PASS), accept())
            .await
            .unwrap()
            .rebaselined
    );
}

#[tokio::test]
async fn rollback_live_process() {
    let fx = Fx::new();
    let v = fx.init().await;
    put_bearer(&v, "a", "secret-token-v1", "https://a.example").await;
    let snap = fx.store.snapshot().await;
    v.rotate(sc(1), &h("a"), bearer("secret-token-v2"), None)
        .await
        .unwrap();
    fx.store.restore_snapshot(snap).await;
    assert_eq!(
        header(&v, "a", "https://a.example/").await.unwrap_err(),
        TijoriError::Quarantined(QuarantineReason::RollbackDetected)
    );
    assert_state(
        &v,
        VaultState::Quarantined(QuarantineReason::RollbackDetected),
    );
}

#[tokio::test]
async fn tombstone_undo_detected() {
    let fx = Fx::new();
    let v = fx.init().await;
    put_bearer(&v, "a", "secret-token-v1", "https://a.example").await;
    let snap = fx.store.snapshot().await;
    v.delete(sc(1), &h("a"), Some(1)).await.unwrap();
    assert_eq!(
        header(&v, "a", "https://a.example/").await.unwrap_err(),
        TijoriError::Tombstoned
    );
    v.seal(SealMode::KeepScrubber);
    fx.store.restore_snapshot(snap).await;
    assert_eq!(
        unseal(&v, PASS).await.unwrap_err(),
        TijoriError::Quarantined(QuarantineReason::RollbackDetected)
    );
}

#[tokio::test]
async fn checkpoint_missing() {
    let fx = Fx::new();
    let v = fx.init().await;
    v.seal(SealMode::KeepScrubber);
    fx.ckpt.put_raw(Fx::vid(&v), None);
    assert_eq!(
        unseal(&v, PASS).await.unwrap_err(),
        TijoriError::Quarantined(QuarantineReason::CheckpointMissing)
    );
    assert!(fx.events().iter().any(|e| matches!(
        e,
        VaultEvent::IntegrityAlarm {
            what: IntegrityWhat::Checkpoint,
            ..
        }
    )));
    // accept_rollback alone does not cover a missing checkpoint.
    assert!(v.unseal(pass_input(PASS), accept()).await.is_err());
    let r = v
        .unseal(
            pass_input(PASS),
            UnsealOptions {
                accept_rollback: false,
                accept_missing_checkpoint: true,
            },
        )
        .await
        .unwrap();
    assert!(r.rebaselined);
    assert_eq!(r.counter, 2);
    assert!(fx.ckpt.read(Fx::vid(&v)).unwrap().is_some());
}

#[tokio::test]
async fn checkpoint_bad_signature() {
    let fx = Fx::new();
    let v = fx.init().await;
    let vid = Fx::vid(&v);
    v.seal(SealMode::KeepScrubber);
    let mut file = fx.ckpt.read(vid).unwrap().unwrap();
    let n = file.len();
    file[n - 1] ^= 1;
    fx.ckpt.put_raw(vid, Some(file));
    assert_eq!(
        unseal(&v, PASS).await.unwrap_err(),
        TijoriError::Quarantined(QuarantineReason::CheckpointInvalid)
    );
    // Garbage and another vault's checkpoint are invalid too.
    fx.ckpt.put_raw(vid, Some(b"garbage".to_vec()));
    assert_eq!(
        v.unseal(pass_input(PASS), UnsealOptions::default())
            .await
            .unwrap_err(),
        TijoriError::Quarantined(QuarantineReason::CheckpointInvalid)
    );
    // The owner may accept it (the database itself verified).
    assert!(
        v.unseal(pass_input(PASS), accept())
            .await
            .unwrap()
            .rebaselined
    );
}

#[tokio::test]
async fn checkpoint_lagging_blocks_writes() {
    let fx = Fx::new();
    let v = fx.init().await;
    fx.ckpt.fail_next_writes(u32::MAX);
    put_bearer(&v, "a", "secret-token-v1", "https://a.example").await;
    assert!(
        fx.events()
            .contains(&VaultEvent::CheckpointWriteFailed { counter: 2 })
    );
    // Uses continue.
    assert_eq!(
        header(&v, "a", "https://a.example/").await.unwrap(),
        "Bearer secret-token-v1"
    );
    // Mutations fail until a write succeeds.
    assert_eq!(
        v.rotate(sc(1), &h("a"), bearer("secret-token-v2"), None)
            .await
            .unwrap_err(),
        TijoriError::CheckpointLagging
    );
    assert_eq!(
        v.write_checkpoint().await.unwrap_err(),
        TijoriError::CheckpointLagging
    );
    fx.ckpt.fail_next_writes(0);
    assert_eq!(v.write_checkpoint().await.unwrap(), 2);
    assert_eq!(
        v.rotate(sc(1), &h("a"), bearer("secret-token-v2"), None)
            .await
            .unwrap(),
        2
    );
    // Without require_checkpoint, writes go on.
    let fx = Fx::new();
    let v = fx
        .open_with(VaultConfig {
            require_checkpoint: false,
            ..Fx::cfg()
        })
        .await;
    v.init(pass_slot(PASS)).await.unwrap();
    fx.ckpt.fail_next_writes(u32::MAX);
    put_bearer(&v, "a", "secret-token-v1", "https://a.example").await;
    assert_eq!(
        v.rotate(sc(1), &h("a"), bearer("secret-token-v2"), None)
            .await
            .unwrap(),
        2
    );
}

#[tokio::test]
async fn checkpoint_lagged_db_ahead_writes_catch_up() {
    let fx = Fx::new();
    let v = fx.init().await;
    let vid = Fx::vid(&v);
    let first = fx.ckpt.read(vid).unwrap().unwrap();
    put_bearer(&v, "a", "secret-token-v1", "https://a.example").await;
    v.seal(SealMode::KeepScrubber);
    fx.ckpt.put_raw(vid, Some(first));
    let r = unseal(&v, PASS).await.unwrap();
    assert!(r.catch_up_checkpoint);
    assert_eq!(
        decode_checkpoint(&fx.ckpt.read(vid).unwrap().unwrap())
            .unwrap()
            .counter,
        2
    );
}

#[tokio::test]
async fn checkpoint_never_lowered() {
    let fx = Fx::new();
    let v = fx.init().await;
    let vid = Fx::vid(&v);
    let first = fx.ckpt.read(vid).unwrap().unwrap();
    put_bearer(&v, "a", "secret-token-v1", "https://a.example").await;
    let second = fx.ckpt.read(vid).unwrap().unwrap();
    fx.ckpt.write(vid, &first).unwrap();
    assert_eq!(fx.ckpt.read(vid).unwrap().unwrap(), second);
}

#[test]
fn compare_checkpoint_table() {
    let seed = [1u8; 32];
    let prev_seed = [2u8; 32];
    let old_seed = [3u8; 32];
    let mut d = crate::records::VaultRecord {
        vault_id: VaultId(uuid::Uuid::from_bytes([5; 16])),
        format_version: 1,
        counter: 10,
        heads_digest: [7; 32],
        slots_digest: [8; 32],
        checkpoint_pubkey: crypto::ed25519_public(&seed),
        checkpoint_prev_pubkey: crypto::ed25519_public(&prev_seed),
        checkpoint_key_since: 8,
        host_root_nonce: [0; 24],
        host_root_ct: Vec::new(),
        created_at_ms: 0,
        updated_at_ms: 0,
        mac: [0; 32],
    };
    let file = |rec: &crate::records::VaultRecord, key: &[u8; 32]| {
        let body = checkpoint_body(rec, 1);
        checkpoint_file(&body, &crypto::ed25519_sign(key, &body))
    };
    let at = |d: &crate::records::VaultRecord, counter: u64| {
        let mut r = d.clone();
        r.counter = counter;
        r
    };
    assert_eq!(
        compare_checkpoint(&d, Some(&file(&d, &seed))),
        Ok((CkptOk::Current, 10))
    );
    assert_eq!(
        compare_checkpoint(&d, Some(&file(&at(&d, 9), &seed))),
        Ok((CkptOk::CatchUp, 9))
    );
    assert_eq!(
        compare_checkpoint(&d, Some(&file(&at(&d, 11), &seed))),
        Err((QuarantineReason::RollbackDetected, 11))
    );
    let mut other = d.clone();
    other.heads_digest = [0; 32];
    assert_eq!(
        compare_checkpoint(&d, Some(&file(&other, &seed))),
        Err((QuarantineReason::RollbackDetected, 10))
    );
    // Lagging across a rekey: the previous key below checkpoint_key_since is accepted.
    assert_eq!(
        compare_checkpoint(&d, Some(&file(&at(&d, 7), &prev_seed))),
        Ok((CkptOk::CatchUp, 7))
    );
    assert_eq!(
        compare_checkpoint(&d, Some(&file(&at(&d, 8), &prev_seed))),
        Err((QuarantineReason::CheckpointInvalid, 8))
    );
    // A key two rekeys old.
    assert_eq!(
        compare_checkpoint(&d, Some(&file(&at(&d, 7), &old_seed))),
        Err((QuarantineReason::CheckpointInvalid, 7))
    );
    let mut foreign = d.clone();
    foreign.vault_id = VaultId(uuid::Uuid::from_bytes([6; 16]));
    assert_eq!(
        compare_checkpoint(&d, Some(&file(&foreign, &seed))),
        Err((QuarantineReason::CheckpointInvalid, 10))
    );
    assert_eq!(
        compare_checkpoint(&d, None),
        Err((QuarantineReason::CheckpointMissing, 0))
    );
    // No previous key yet: only the current key counts.
    d.checkpoint_prev_pubkey = [0; 32];
    assert_eq!(
        compare_checkpoint(&d, Some(&file(&at(&d, 7), &prev_seed))),
        Err((QuarantineReason::CheckpointInvalid, 7))
    );
}
