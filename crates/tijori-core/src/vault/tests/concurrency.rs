//! Concurrent commits seen across separate store reads (spec 04 §5, §9.3, §14): a commit of another process or of
//! this one that falls between the reads of a load or a use is retried, never mistaken for tampering; a failed
//! reload after a commit leaves the committed values scrubbed and the state marked for reload.

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32};

use super::*;
use crate::error::{QuarantineReason, StoreError};
use crate::events::SealMode;
use crate::ids::SlotId;
use crate::records::{CheckpointRecord, HeadRecord, VaultRecord, VersionRecord};
use crate::slots::{KeySlotRecord, SlotKind};
use crate::store::{CommitBatch, VaultStore};
use crate::vault::RekeyOptions;

type Hook = Box<dyn FnOnce() -> Pin<Box<dyn Future<Output = ()> + Send>> + Send>;

/// Where a hook runs: before `list_heads` and `get_version` read, after `counter` and `list_slots` read.
#[derive(Copy, Clone, PartialEq, Eq)]
enum At {
    ListHeads,
    GetVersion,
    Counter,
    ListSlots,
}

/// A `MemVaultStore` wrapper that runs queued hooks inside a read (another writer committing at that moment) and
/// can fail reads after a commit.
struct HookStore {
    inner: Arc<MemVaultStore>,
    hooks: Mutex<Vec<(At, Hook)>>,
    fail_after_commit: AtomicBool,
    fail_reads: AtomicU32,
}

impl HookStore {
    fn new(inner: Arc<MemVaultStore>) -> Arc<Self> {
        Arc::new(HookStore {
            inner,
            hooks: Mutex::new(Vec::new()),
            fail_after_commit: AtomicBool::new(false),
            fail_reads: AtomicU32::new(0),
        })
    }

    fn hook(&self, at: At, h: Hook) {
        self.hooks.lock().unwrap().push((at, h));
    }

    async fn run(&self, at: At) -> Result<(), StoreError> {
        let next = {
            let mut hooks = self.hooks.lock().unwrap();
            hooks
                .iter()
                .position(|(a, _)| *a == at)
                .map(|i| hooks.remove(i).1)
        };
        if let Some(h) = next {
            h().await;
        }
        let n = self.fail_reads.load(Ordering::SeqCst);
        if at == At::ListHeads && n > 0 {
            self.fail_reads.store(n - 1, Ordering::SeqCst);
            return Err(StoreError::Backend("injected read failure".to_owned()));
        }
        Ok(())
    }
}

#[async_trait::async_trait]
impl VaultStore for HookStore {
    async fn load_vault(&self, v: VaultId) -> Result<Option<VaultRecord>, StoreError> {
        self.inner.load_vault(v).await
    }
    async fn counter(&self, v: VaultId) -> Result<Option<u64>, StoreError> {
        let c = self.inner.counter(v).await;
        self.run(At::Counter).await?;
        c
    }
    async fn create_vault(
        &self,
        r: &VaultRecord,
        s: &[KeySlotRecord],
        c: &CheckpointRecord,
    ) -> Result<(), StoreError> {
        self.inner.create_vault(r, s, c).await
    }
    async fn list_vaults(&self) -> Result<Vec<VaultId>, StoreError> {
        self.inner.list_vaults().await
    }
    async fn list_slots(&self, v: VaultId) -> Result<Vec<KeySlotRecord>, StoreError> {
        let s = self.inner.list_slots(v).await;
        self.run(At::ListSlots).await?;
        s
    }
    async fn list_heads(&self, v: VaultId) -> Result<Vec<HeadRecord>, StoreError> {
        self.run(At::ListHeads).await?;
        self.inner.list_heads(v).await
    }
    async fn get_version(
        &self,
        v: VaultId,
        s: ScopeId,
        h: &Handle,
        n: u32,
    ) -> Result<Option<VersionRecord>, StoreError> {
        self.run(At::GetVersion).await?;
        self.inner.get_version(v, s, h, n).await
    }
    async fn list_versions(
        &self,
        v: VaultId,
        s: ScopeId,
        h: &Handle,
    ) -> Result<Vec<VersionRecord>, StoreError> {
        self.inner.list_versions(v, s, h).await
    }
    async fn commit(&self, v: VaultId, expected: u64, b: &CommitBatch) -> Result<(), StoreError> {
        self.inner.commit(v, expected, b).await?;
        if self.fail_after_commit.swap(false, Ordering::SeqCst) {
            self.fail_reads.store(1, Ordering::SeqCst);
        }
        Ok(())
    }
}

/// A vault on `store` with the fixture's other dependencies.
async fn on(fx: &Fx, store: Arc<HookStore>) -> Arc<Vault> {
    let mut deps = fx.deps();
    deps.store = store;
    Arc::new(Vault::open(Fx::cfg(), deps).await.unwrap())
}

/// A hook in which another process (vault `b`) stores a new secret.
fn put_in(b: &Arc<Vault>, name: &'static str, token: &'static str) -> Hook {
    let b = b.clone();
    Box::new(move || {
        Box::pin(async move {
            put_bearer(&b, name, token, "https://a.example").await;
        })
    })
}

fn alarms(fx: &Fx) -> usize {
    fx.events()
        .iter()
        .filter(|e| matches!(e, VaultEvent::IntegrityAlarm { .. }))
        .count()
}

#[tokio::test]
async fn torn_read_during_refresh_is_retried() {
    let fx = Fx::new();
    let store = HookStore::new(fx.store.clone());
    let a = on(&fx, store.clone()).await;
    a.init(pass_slot(PASS)).await.unwrap();
    put_bearer(&a, "a", "secret-token-a1", "https://a.example").await;
    let b = Arc::new(fx.reopen().await);
    put_bearer(&b, "x", "secret-token-x1", "https://a.example").await;
    // B commits again while A's refresh is between the vault row and the heads.
    store.hook(At::ListHeads, put_in(&b, "y", "secret-token-y1"));
    fx.obs.clear();
    let r = a.refresh().await.unwrap();
    assert_eq!(
        r.counter,
        fx.store.counter(Fx::vid(&a)).await.unwrap().unwrap()
    );
    assert_state(&a, VaultState::Unsealed);
    assert_eq!(alarms(&fx), 0);
    assert_eq!(
        header(&a, "y", "https://a.example/").await.unwrap(),
        "Bearer secret-token-y1"
    );
}

#[tokio::test]
async fn torn_read_during_unseal_is_retried() {
    let fx = Fx::new();
    let b = Arc::new(fx.init().await);
    put_bearer(&b, "a", "secret-token-a1", "https://a.example").await;
    let store = HookStore::new(fx.store.clone());
    let a = on(&fx, store.clone()).await;
    store.hook(At::ListHeads, put_in(&b, "y", "secret-token-y1"));
    let r = unseal(&a, PASS).await.unwrap();
    assert!(!r.rebaselined);
    assert_state(&a, VaultState::Unsealed);
    assert_eq!(
        header(&a, "y", "https://a.example/").await.unwrap(),
        "Bearer secret-token-y1"
    );
}

/// A hook in which another process (vault `b`) rekeys, keeping its passphrase slots.
fn rekey_in(b: &Arc<Vault>) -> Hook {
    let b = b.clone();
    Box::new(move || {
        Box::pin(async move {
            let passphrases = keep(&b);
            b.rekey(RekeyOptions {
                passphrases,
                ..RekeyOptions::default()
            })
            .await
            .unwrap();
        })
    })
}

/// A sealed vault `a` on a hook store, beside `b`, an unsealed second process on the same rows and checkpoint
/// files that holds secret "a".
async fn sealed_beside(fx: &Fx) -> (Arc<HookStore>, Arc<Vault>, Arc<Vault>) {
    let b = Arc::new(fx.init().await);
    put_bearer(&b, "a", "secret-token-a1", "https://a.example").await;
    let store = HookStore::new(fx.store.clone());
    let a = on(fx, store.clone()).await;
    (store, a, b)
}

/// `a` unsealed at the store's counter with no alarm and no rollback event, and "a" delivers.
async fn assert_unsealed_cleanly(fx: &Fx, a: &Vault, r: &crate::vault::UnsealReport) {
    assert!(!r.rebaselined);
    assert_eq!(
        r.counter,
        fx.store.counter(Fx::vid(a)).await.unwrap().unwrap()
    );
    assert_state(a, VaultState::Unsealed);
    assert!(
        !fx.events().iter().any(|e| matches!(
            e,
            VaultEvent::IntegrityAlarm { .. } | VaultEvent::RollbackDetected { .. }
        )),
        "{:?}",
        fx.events()
    );
    assert_eq!(
        header(a, "a", "https://a.example/").await.unwrap(),
        "Bearer secret-token-a1"
    );
}

#[tokio::test]
async fn commit_between_unseal_read_and_checkpoint_is_retried() {
    let fx = Fx::new();
    let (store, a, b) = sealed_beside(&fx).await;
    // B commits, then writes the newer checkpoint, after A's row read settled and before A reads the file.
    store.hook(At::Counter, put_in(&b, "y", "secret-token-y1"));
    let kdf_runs = fx.kdf.0.load(Ordering::SeqCst);
    fx.obs.clear();
    let r = unseal(&a, PASS).await.unwrap();
    assert_unsealed_cleanly(&fx, &a, &r).await;
    // The slot A opened is unchanged in the second read, so its key is used again: one KDF run.
    assert_eq!(fx.kdf.0.load(Ordering::SeqCst), kdf_runs + 1);
    assert_eq!(
        header(&a, "y", "https://a.example/").await.unwrap(),
        "Bearer secret-token-y1"
    );
}

#[tokio::test]
async fn rekey_between_unseal_read_and_checkpoint_is_retried() {
    let fx = Fx::new();
    let (store, a, b) = sealed_beside(&fx).await;
    // B's rekey writes a checkpoint signed with a key A's read does not know yet.
    store.hook(At::Counter, rekey_in(&b));
    fx.obs.clear();
    let r = unseal(&a, PASS).await.unwrap();
    assert_unsealed_cleanly(&fx, &a, &r).await;
}

#[tokio::test]
async fn rekey_during_unseal_kdf_opens_the_new_slot() {
    let fx = Fx::new();
    let (store, a, b) = sealed_beside(&fx).await;
    // B rekeys after A listed the slots: A's first key opens the old slot, the rows are the new state's.
    store.hook(At::ListSlots, rekey_in(&b));
    fx.obs.clear();
    let r = unseal(&a, PASS).await.unwrap();
    assert_unsealed_cleanly(&fx, &a, &r).await;
}

#[tokio::test]
async fn unseal_that_never_settles_fails_without_quarantine() {
    let fx = Fx::new();
    let (store, a, b) = sealed_beside(&fx).await;
    // Every counter read A makes lets B commit once more, so no checkpoint comparison settles.
    for (name, token) in [
        ("y1", "secret-token-y1"),
        ("y2", "secret-token-y2"),
        ("y3", "secret-token-y3"),
        ("y4", "secret-token-y4"),
        ("y5", "secret-token-y5"),
        ("y6", "secret-token-y6"),
    ] {
        store.hook(At::Counter, put_in(&b, name, token));
    }
    fx.obs.clear();
    let r = unseal(&a, PASS).await;
    assert!(
        matches!(r, Err(TijoriError::Store(StoreError::Backend(_)))),
        "{r:?}"
    );
    assert_state(&a, VaultState::Sealed);
    assert_eq!(alarms(&fx), 0);
    // Once the store settles, the next unseal succeeds.
    let r = unseal(&a, PASS).await.unwrap();
    assert_unsealed_cleanly(&fx, &a, &r).await;
}

#[tokio::test]
async fn version_destroyed_during_use_is_retried() {
    let fx = Fx::new();
    let store = HookStore::new(fx.store.clone());
    let a = on(&fx, store.clone()).await;
    a.init(pass_slot(PASS)).await.unwrap();
    put_bearer(&a, "a", "secret-token-a1", "https://a.example").await;
    let b = Arc::new(fx.reopen().await);
    // B rotates "a" (destroying v1) after A's use synced and before it read v1 at step 4.
    let b2 = b.clone();
    store.hook(
        At::GetVersion,
        Box::new(move || {
            Box::pin(async move {
                b2.rotate(sc(1), &h("a"), bearer("secret-token-a2"), None)
                    .await
                    .unwrap();
            })
        }),
    );
    fx.obs.clear();
    assert_eq!(
        header(&a, "a", "https://a.example/").await.unwrap(),
        "Bearer secret-token-a2"
    );
    assert_eq!(alarms(&fx), 0);
    assert!(
        !fx.events()
            .iter()
            .any(|e| matches!(e, VaultEvent::UseDenied { .. }))
    );
    assert_eq!(fx.gate.seen.lock().unwrap().last().unwrap().0, 2);
}

#[tokio::test]
async fn version_destroyed_during_load_is_not_corrupt() {
    let fx = Fx::new();
    let store = HookStore::new(fx.store.clone());
    let a = on(&fx, store.clone()).await;
    a.init(pass_slot(PASS)).await.unwrap();
    put_bearer(&a, "a", "secret-token-a1", "https://a.example").await;
    let b = Arc::new(fx.reopen().await);
    put_bearer(&b, "x", "secret-token-x1", "https://a.example").await;
    // B rotates "a" (destroying v1) after A read the heads and before it read v1.
    let b2 = b.clone();
    store.hook(
        At::GetVersion,
        Box::new(move || {
            Box::pin(async move {
                b2.rotate(sc(1), &h("a"), bearer("secret-token-a2"), None)
                    .await
                    .unwrap();
            })
        }),
    );
    fx.obs.clear();
    a.refresh().await.unwrap();
    assert_eq!(alarms(&fx), 0);
    assert_eq!(
        header(&a, "a", "https://a.example/").await.unwrap(),
        "Bearer secret-token-a2"
    );
}

#[tokio::test]
async fn a_store_that_never_settles_fails_the_load_without_quarantine() {
    let fx = Fx::new();
    let store = HookStore::new(fx.store.clone());
    let a = on(&fx, store.clone()).await;
    a.init(pass_slot(PASS)).await.unwrap();
    let b = Arc::new(fx.reopen().await);
    put_bearer(&b, "x", "secret-token-x1", "https://a.example").await;
    for (name, token) in [
        ("y1", "secret-token-y1"),
        ("y2", "secret-token-y2"),
        ("y3", "secret-token-y3"),
    ] {
        store.hook(At::ListHeads, put_in(&b, name, token));
    }
    let r = a.refresh().await;
    assert!(
        matches!(r, Err(TijoriError::Store(StoreError::Backend(_)))),
        "{r:?}"
    );
    assert_state(&a, VaultState::Unsealed);
    // Once the store settles, the next refresh catches up.
    a.refresh().await.unwrap();
    assert_eq!(
        header(&a, "y3", "https://a.example/").await.unwrap(),
        "Bearer secret-token-y3"
    );
}

#[tokio::test]
async fn reload_failure_after_commit_keeps_new_values_scrubbed() {
    let fx = Fx::new();
    let store = HookStore::new(fx.store.clone());
    let a = on(&fx, store.clone()).await;
    a.init(pass_slot(PASS)).await.unwrap();
    store.fail_after_commit.store(true, Ordering::SeqCst);
    // The commit is durable even though the reload after it fails.
    assert_eq!(
        put_bearer(&a, "a", "token-for-a-123", "https://a.example").await,
        1
    );
    assert!(a.with_live(|l| l.stale).unwrap());
    let (out, hits) = a.scrubber().scrub_str("echo token-for-a-123");
    assert_eq!(out, "echo [REDACTED:vault://test/a]");
    assert_eq!(hits.len(), 1);
    // The next write reloads first, so it sees the verified current version.
    assert_eq!(
        a.rotate(sc(1), &h("a"), bearer("token-for-a-456"), None)
            .await
            .unwrap(),
        2
    );
    assert!(!a.with_live(|l| l.stale).unwrap());
    assert_eq!(
        header(&a, "a", "https://a.example/").await.unwrap(),
        "Bearer token-for-a-456"
    );
    // A delete whose reload fails keeps the deleted value scrubbed as superseded.
    store.fail_after_commit.store(true, Ordering::SeqCst);
    a.delete(sc(1), &h("a"), None).await.unwrap();
    assert!(a.with_live(|l| l.stale).unwrap());
    let (out, _) = a.scrubber().scrub_str("token-for-a-456");
    assert_eq!(out, "[REDACTED:vault://test/a]");
    // A use syncs first: the reload clears the mark and the handle is tombstoned.
    assert_eq!(
        header(&a, "a", "https://a.example/").await,
        Err(TijoriError::Tombstoned)
    );
    assert!(!a.with_live(|l| l.stale).unwrap());
}

/// The passphrase slots of `v`, kept by a rekey.
fn keep(v: &Vault) -> Vec<(SlotId, SecretString)> {
    let slots = v.with_live(|l| l.slots.clone()).unwrap();
    slots
        .iter()
        .filter(|s| s.kind == SlotKind::Passphrase)
        .map(|s| (s.slot_id, secret(PASS)))
        .collect()
}

#[tokio::test]
async fn rekey_during_use_is_retried() {
    let fx = Fx::new();
    let store = HookStore::new(fx.store.clone());
    let a = on(&fx, store.clone()).await;
    a.init(pass_slot(PASS)).await.unwrap();
    put_bearer(&a, "a", "secret-token-a1", "https://a.example").await;
    // A plain rekey of this process commits while the use is between its key snapshot and the DEK unwrap.
    let a2 = a.clone();
    let passphrases = keep(&a);
    store.hook(
        At::GetVersion,
        Box::new(move || {
            Box::pin(async move {
                a2.rekey(RekeyOptions {
                    passphrases,
                    ..RekeyOptions::default()
                })
                .await
                .unwrap();
            })
        }),
    );
    fx.obs.clear();
    assert_eq!(
        header(&a, "a", "https://a.example/").await.unwrap(),
        "Bearer secret-token-a1"
    );
    assert_eq!(alarms(&fx), 0);
    assert!(a.with_live(|l| l.corrupt.is_empty()).unwrap());
}

#[tokio::test]
async fn rolled_back_unseal_decrypts_no_payload() {
    let fx = Fx::new();
    let v = fx.init().await;
    put_bearer(&v, "a", "secret-token-a1", "https://a.example").await;
    let snap = fx.store.snapshot().await;
    put_bearer(&v, "b", "secret-token-b1", "https://a.example").await;
    v.seal(SealMode::Full);
    fx.store.restore_snapshot(snap).await;
    let v2 = fx.open().await;
    assert_eq!(
        unseal(&v2, PASS).await.unwrap_err(),
        TijoriError::Quarantined(QuarantineReason::RollbackDetected)
    );
    // The checkpoint comparison ran before any DEK was unwrapped or payload decrypted.
    assert_eq!(v2.aead_counts(), (0, 0));
}

#[tokio::test]
async fn listing_while_quarantining_returns_unverified_descriptors() {
    let fx = Fx::new();
    let v = fx.init().await;
    put_bearer(&v, "a", "secret-token-a1", "https://a.example").await;
    let snap = fx.store.snapshot().await;
    put_bearer(&v, "b", "secret-token-b1", "https://a.example").await;
    // A live rollback: the sync inside `list` quarantines the vault, and `list` still answers (spec 04 §8.2).
    fx.store.restore_snapshot(snap).await;
    let listed = v.list(None).await.unwrap();
    assert_eq!(listed.len(), 1);
    assert!(listed.iter().all(|d| !d.verified));
    assert_state(
        &v,
        VaultState::Quarantined(QuarantineReason::RollbackDetected),
    );
    assert!(!v.describe(sc(1), &h("a")).await.unwrap().verified);
    assert!(
        !v.pin_check(sc(1), &h("a"), "https://a.example/")
            .await
            .unwrap()
            .verified
    );
}

#[cfg(feature = "age")]
#[tokio::test]
async fn export_detects_a_rollback_between_its_reads() {
    let fx = Fx::new();
    let store = HookStore::new(fx.store.clone());
    let a = on(&fx, store.clone()).await;
    a.init(pass_slot(PASS)).await.unwrap();
    let snap = fx.store.snapshot().await;
    put_bearer(&a, "a", "secret-token-a1", "https://a.example").await;
    // The refresh inside export sees the current counter; then a T3 writer restores the older database.
    let mem = fx.store.clone();
    store.hook(
        At::ListHeads,
        Box::new(move || {
            Box::pin(async move {
                mem.restore_snapshot(snap).await;
            })
        }),
    );
    let recipient = crate::age_crypt::tests::public_comment(crate::age_crypt::tests::ID1);
    assert_eq!(
        a.export(crate::vault::ExportTarget::Recipient(recipient.to_owned()))
            .await
            .unwrap_err(),
        TijoriError::Quarantined(QuarantineReason::RollbackDetected)
    );
    assert_state(
        &a,
        VaultState::Quarantined(QuarantineReason::RollbackDetected),
    );
}

#[cfg(feature = "age")]
#[tokio::test]
async fn export_reports_a_store_error() {
    let fx = Fx::new();
    let store = HookStore::new(fx.store.clone());
    let a = on(&fx, store.clone()).await;
    a.init(pass_slot(PASS)).await.unwrap();
    store.fail_reads.store(1, Ordering::SeqCst);
    let recipient = crate::age_crypt::tests::public_comment(crate::age_crypt::tests::ID1);
    assert!(matches!(
        a.export(crate::vault::ExportTarget::Recipient(recipient.to_owned()))
            .await,
        Err(TijoriError::Store(StoreError::Backend(_)))
    ));
    assert_state(&a, VaultState::Unsealed);
}
