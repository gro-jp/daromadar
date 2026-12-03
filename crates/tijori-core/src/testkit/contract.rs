//! The `VaultStore` contract (spec 04 §14): [`run_case`], the [`cases`] and
//! [`assert_vault_store_contract!`](crate::assert_vault_store_contract).
//!
//! The macro generates one `#[test]` per case in a module `vault_store_contract`, each with a fresh store on a
//! current-thread runtime. The expression is evaluated (and awaited) once per case and yields `Option<S>`; `None`
//! skips the case (an integration database that is not configured):
//!
//! ```text
//! tijori_core::assert_vault_store_contract!(async { Some(tijori_core::MemVaultStore::new()) });
//! ```

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

use crate::error::StoreError;
use crate::ids::{Handle, ScopeId, SlotId, VaultId};
use crate::records::{CheckpointRecord, HeadRecord, SealedPayload, VaultRecord, VersionRecord};
use crate::slots::{KeySlotRecord, SlotKind};
use crate::store::{CommitBatch, RewrapVersion, VaultStore};

/// The future of one case.
pub type CaseFuture = Pin<Box<dyn Future<Output = ()>>>;

/// Runs one case on a fresh current-thread runtime (called by the generated tests).
///
/// # Panics
///
/// If the runtime cannot be built, or the case fails.
pub fn run_case<S, F>(make: F, case: impl FnOnce(Arc<dyn VaultStore>) -> CaseFuture)
where
    S: VaultStore + 'static,
    F: Future<Output = Option<S>>,
{
    let rt = match tokio::runtime::Builder::new_current_thread().build() {
        Ok(rt) => rt,
        Err(e) => panic!("contract runtime: {e}"),
    };
    rt.block_on(async move {
        let Some(store) = make.await else {
            return;
        };
        case(Arc::new(store)).await;
    });
}

#[track_caller]
fn must<T, E: std::fmt::Debug>(r: Result<T, E>, what: &str) -> T {
    match r {
        Ok(v) => v,
        Err(e) => panic!("{what}: {e:?}"),
    }
}

#[track_caller]
fn some<T>(o: Option<T>, what: &str) -> T {
    match o {
        Some(v) => v,
        None => panic!("{what}: missing"),
    }
}

fn id(n: u8) -> uuid::Uuid {
    uuid::Uuid::from_bytes([n; 16])
}

fn vid(n: u8) -> VaultId {
    VaultId(id(n))
}

fn handle(s: &str) -> Handle {
    must(Handle::parse(&format!("vault://contract/{s}")), "handle")
}

fn vault_rec(v: VaultId, counter: u64) -> VaultRecord {
    let c = u8::try_from(counter % 251).unwrap_or(0);
    VaultRecord {
        vault_id: v,
        format_version: 1,
        counter,
        heads_digest: [c; 32],
        slots_digest: [c.wrapping_add(1); 32],
        checkpoint_pubkey: [3; 32],
        checkpoint_prev_pubkey: [0; 32],
        checkpoint_key_since: 1,
        host_root_nonce: [4; 24],
        host_root_ct: vec![5; 48],
        created_at_ms: 1_000,
        updated_at_ms: 1_000 + i64::try_from(counter).unwrap_or(0),
        mac: [c.wrapping_add(2); 32],
    }
}

fn slot(n: u8) -> KeySlotRecord {
    KeySlotRecord {
        slot_id: SlotId(id(n)),
        kind: if n.is_multiple_of(2) {
            SlotKind::Passphrase
        } else {
            SlotKind::Keychain
        },
        label: format!("slot {n}"),
        params: vec![n; 8],
        wrap_nonce: Some([n; 24]),
        wrapped_mk: vec![n; 48],
        created_at_ms: i64::from(n),
    }
}

fn ckpt(counter: u64) -> CheckpointRecord {
    CheckpointRecord {
        counter,
        body: vec![1, 2, 3],
        signature: vec![9; 64],
        written_at_ms: 7,
    }
}

fn head(scope: ScopeId, h: &Handle, current: u32) -> HeadRecord {
    HeadRecord {
        scope,
        handle: h.clone(),
        current_version: current,
        min_version: current,
        tombstoned: false,
        kind_code: 1,
        updated_counter: 2,
        updated_at_ms: 3,
        mac: [current.to_be_bytes()[3]; 32],
    }
}

fn version(scope: ScopeId, h: &Handle, v: u32) -> VersionRecord {
    let b = v.to_be_bytes()[3];
    VersionRecord {
        scope,
        handle: h.clone(),
        version: v,
        kind: 1,
        kind_param: String::new(),
        pins: vec!["https://a.example:443".to_owned()],
        label: format!("v{v}"),
        created_at_ms: 10,
        created_counter: 2,
        sealed: Some(SealedPayload {
            dek_nonce: [b; 24],
            wrapped_dek: vec![b; 48],
            payload_nonce: [b.wrapping_add(1); 24],
            payload_ct: vec![b; 40],
        }),
        destroyed_at_ms: None,
    }
}

fn batch(v: VaultId, counter: u64) -> CommitBatch {
    CommitBatch {
        vault: vault_rec(v, counter),
        upsert_heads: Vec::new(),
        insert_versions: Vec::new(),
        destroy_versions: Vec::new(),
        rewrap_versions: Vec::new(),
        upsert_slots: Vec::new(),
        delete_slots: Vec::new(),
        checkpoint: ckpt(counter),
    }
}

fn scope(n: u8) -> ScopeId {
    ScopeId(id(n))
}

async fn create(s: &dyn VaultStore, v: VaultId) {
    must(
        s.create_vault(&vault_rec(v, 1), &[slot(2), slot(1)], &ckpt(1))
            .await,
        "create",
    );
}

/// One vault with one secret at version 1 (counter 2).
async fn with_secret(s: &dyn VaultStore, v: VaultId) -> Handle {
    create(s, v).await;
    let h = handle("a");
    let mut b = batch(v, 2);
    b.upsert_heads.push(head(scope(1), &h, 1));
    b.insert_versions.push(version(scope(1), &h, 1));
    must(s.commit(v, 1, &b).await, "commit v1");
    h
}

async fn unchanged(s: &dyn VaultStore, v: VaultId, counter: u64, heads: usize, slots: usize) {
    assert_eq!(
        must(s.load_vault(v).await, "load"),
        Some(vault_rec(v, counter))
    );
    assert_eq!(must(s.list_heads(v).await, "heads").len(), heads);
    assert_eq!(must(s.list_slots(v).await, "slots").len(), slots);
}

/// The contract cases (generated tests call them by name).
#[doc(hidden)]
pub mod cases {
    use super::*;

    /// Records come back byte-identical.
    pub async fn create_then_load_roundtrip(s: Arc<dyn VaultStore>) {
        let v = vid(1);
        create(&*s, v).await;
        assert_eq!(must(s.load_vault(v).await, "load"), Some(vault_rec(v, 1)));
        assert_eq!(must(s.list_slots(v).await, "slots"), vec![slot(1), slot(2)]);
        assert_eq!(must(s.list_vaults().await, "vaults"), vec![v]);
        assert_eq!(must(s.load_vault(vid(9)).await, "load other"), None);
        assert_eq!(must(s.counter(vid(9)).await, "counter other"), None);
    }

    /// A second create is `AlreadyExists`.
    pub async fn create_twice_fails(s: Arc<dyn VaultStore>) {
        let v = vid(1);
        create(&*s, v).await;
        assert_eq!(
            s.create_vault(&vault_rec(v, 1), &[], &ckpt(1)).await,
            Err(StoreError::AlreadyExists)
        );
    }

    /// A wrong expected counter is `CounterMismatch{actual}` and applies nothing.
    pub async fn commit_cas_mismatch(s: Arc<dyn VaultStore>) {
        let v = vid(1);
        create(&*s, v).await;
        let mut b = batch(v, 6);
        b.upsert_heads.push(head(scope(1), &handle("a"), 1));
        assert_eq!(
            s.commit(v, 5, &b).await,
            Err(StoreError::CounterMismatch { actual: 1 })
        );
        unchanged(&*s, v, 1, 0, 2).await;
        assert_eq!(
            s.commit(vid(9), 1, &batch(vid(9), 2)).await,
            Err(StoreError::NotFound)
        );
    }

    /// A batch with a duplicate version fails as a whole.
    pub async fn commit_is_atomic(s: Arc<dyn VaultStore>) {
        let v = vid(1);
        let h = with_secret(&*s, v).await;
        let mut b = batch(v, 3);
        b.upsert_heads.push(head(scope(1), &handle("b"), 1));
        b.upsert_slots.push(slot(4));
        b.delete_slots.push(slot(1).slot_id);
        b.insert_versions.push(version(scope(1), &handle("b"), 1));
        b.insert_versions.push(version(scope(1), &h, 1));
        assert_eq!(s.commit(v, 2, &b).await, Err(StoreError::DuplicateVersion));
        unchanged(&*s, v, 2, 1, 2).await;
        // Duplicates inside one batch, and a non-increasing counter, are refused too.
        let mut b = batch(v, 3);
        b.insert_versions.push(version(scope(1), &h, 2));
        b.insert_versions.push(version(scope(1), &h, 2));
        assert_eq!(s.commit(v, 2, &b).await, Err(StoreError::DuplicateVersion));
        assert!(matches!(
            s.commit(v, 2, &batch(v, 2)).await,
            Err(StoreError::Corrupt(_))
        ));
        assert!(matches!(
            s.commit(v, 2, &batch(vid(7), 3)).await,
            Err(StoreError::Corrupt(_))
        ));
        unchanged(&*s, v, 2, 1, 2).await;
    }

    /// Destroy nulls the sealed fields and keeps the metadata.
    pub async fn destroy_nulls_sealed_fields(s: Arc<dyn VaultStore>) {
        let v = vid(1);
        let h = with_secret(&*s, v).await;
        let mut b = batch(v, 3);
        b.destroy_versions.push((scope(1), h.clone(), 1));
        must(s.commit(v, 2, &b).await, "destroy");
        let r = some(must(s.get_version(v, scope(1), &h, 1).await, "get"), "row");
        assert_eq!(r.sealed, None);
        assert_eq!(r.destroyed_at_ms, Some(vault_rec(v, 3).updated_at_ms));
        let mut want = version(scope(1), &h, 1);
        want.sealed = None;
        want.destroyed_at_ms = r.destroyed_at_ms;
        assert_eq!(r, want);
    }

    /// Rewraps replace only the DEK wrap, and only when every precondition holds.
    pub async fn rewrap_versions_conditional(s: Arc<dyn VaultStore>) {
        let v = vid(1);
        let h = with_secret(&*s, v).await;
        let h2 = handle("b");
        let mut b = batch(v, 3);
        b.upsert_heads.push(head(scope(1), &h2, 1));
        b.insert_versions.push(version(scope(1), &h2, 1));
        b.insert_versions.push(version(scope(1), &h2, 2));
        b.destroy_versions.push((scope(1), h2.clone(), 1));
        must(s.commit(v, 2, &b).await, "second secret");
        let rw = |hh: &Handle, n: u32, expected: Vec<u8>| RewrapVersion {
            scope: scope(1),
            handle: hh.clone(),
            version: n,
            expected_wrapped_dek: expected,
            dek_nonce: [0xee; 24],
            wrapped_dek: vec![0xee; 48],
        };
        let failing = [
            rw(&h, 1, vec![0; 48]),            // wrong expected bytes
            rw(&h2, 1, vec![1; 48]),           // destroyed row
            rw(&handle("zz"), 1, vec![1; 48]), // missing row
        ];
        for bad in failing {
            let mut b = batch(v, 4);
            b.upsert_heads.push(head(scope(1), &handle("c"), 1));
            b.upsert_slots.push(slot(6));
            b.rewrap_versions.push(rw(&h2, 2, vec![2; 48]));
            b.rewrap_versions.push(bad);
            assert!(matches!(
                s.commit(v, 3, &b).await,
                Err(StoreError::Corrupt(_))
            ));
            unchanged(&*s, v, 3, 2, 2).await;
            let r = some(must(s.get_version(v, scope(1), &h2, 2).await, "get"), "row");
            assert_eq!(r, version(scope(1), &h2, 2));
        }
        // Rewrap and insert of the same (scope, handle, version) in one batch.
        let mut b = batch(v, 4);
        b.insert_versions.push(version(scope(1), &h, 5));
        b.rewrap_versions.push(rw(&h, 5, vec![5; 48]));
        assert!(matches!(
            s.commit(v, 3, &b).await,
            Err(StoreError::Corrupt(_))
        ));
        // The good case: only dek_nonce and wrapped_dek change.
        let mut b = batch(v, 4);
        b.rewrap_versions.push(rw(&h, 1, vec![1; 48]));
        must(s.commit(v, 3, &b).await, "rewrap");
        let r = some(must(s.get_version(v, scope(1), &h, 1).await, "get"), "row");
        let mut want = version(scope(1), &h, 1);
        if let Some(sp) = want.sealed.as_mut() {
            sp.dek_nonce = [0xee; 24];
            sp.wrapped_dek = vec![0xee; 48];
        }
        assert_eq!(r, want);
    }

    /// Heads come back in (scope, handle) order, slots in slot id order.
    pub async fn heads_and_slots_ordering(s: Arc<dyn VaultStore>) {
        let v = vid(1);
        create(&*s, v).await;
        let mut b = batch(v, 2);
        for (sc, name) in [(2, "b"), (1, "z"), (2, "a"), (1, "a")] {
            b.upsert_heads.push(head(scope(sc), &handle(name), 1));
        }
        b.upsert_slots.push(slot(9));
        b.upsert_slots.push(slot(0));
        must(s.commit(v, 1, &b).await, "commit");
        let got: Vec<(ScopeId, String)> = must(s.list_heads(v).await, "heads")
            .into_iter()
            .map(|h| (h.scope, h.handle.key().to_owned()))
            .collect();
        let want: Vec<(ScopeId, String)> = [(1, "a"), (1, "z"), (2, "a"), (2, "b")]
            .into_iter()
            .map(|(sc, n)| (scope(sc), n.to_owned()))
            .collect();
        assert_eq!(got, want);
        let ids: Vec<SlotId> = must(s.list_slots(v).await, "slots")
            .into_iter()
            .map(|x| x.slot_id)
            .collect();
        let mut sorted = ids.clone();
        sorted.sort();
        assert_eq!(ids, sorted);
        assert_eq!(ids.len(), 4);
    }

    /// Versions come back ascending.
    pub async fn versions_ascending(s: Arc<dyn VaultStore>) {
        let v = vid(1);
        create(&*s, v).await;
        let h = handle("a");
        let mut b = batch(v, 2);
        for n in [3, 1, 2] {
            b.insert_versions.push(version(scope(1), &h, n));
        }
        b.insert_versions.push(version(scope(1), &handle("b"), 1));
        must(s.commit(v, 1, &b).await, "commit");
        let got: Vec<u32> = must(s.list_versions(v, scope(1), &h).await, "versions")
            .into_iter()
            .map(|r| r.version)
            .collect();
        assert_eq!(got, vec![1, 2, 3]);
        assert!(must(s.list_versions(vid(9), scope(1), &h).await, "none").is_empty());
    }

    /// The same handle in two scopes is two independent rows.
    pub async fn scope_isolation(s: Arc<dyn VaultStore>) {
        let v = vid(1);
        create(&*s, v).await;
        let h = handle("a");
        let mut b = batch(v, 2);
        b.upsert_heads.push(head(scope(1), &h, 1));
        b.upsert_heads.push(head(scope(2), &h, 2));
        b.insert_versions.push(version(scope(1), &h, 1));
        b.insert_versions.push(version(scope(2), &h, 1));
        must(s.commit(v, 1, &b).await, "commit");
        let mut b = batch(v, 3);
        b.destroy_versions.push((scope(2), h.clone(), 1));
        must(s.commit(v, 2, &b).await, "destroy");
        assert!(
            some(must(s.get_version(v, scope(1), &h, 1).await, "get"), "s1")
                .sealed
                .is_some()
        );
        assert!(
            some(must(s.get_version(v, scope(2), &h, 1).await, "get"), "s2")
                .sealed
                .is_none()
        );
        assert_eq!(must(s.list_heads(v).await, "heads").len(), 2);
        assert_eq!(must(s.list_versions(v, scope(1), &h).await, "v").len(), 1);
    }

    /// Two vaults in one store never see each other's rows.
    pub async fn vault_isolation(s: Arc<dyn VaultStore>) {
        let (v1, v2) = (vid(1), vid(2));
        let h = with_secret(&*s, v1).await;
        create(&*s, v2).await;
        assert!(must(s.list_heads(v2).await, "heads").is_empty());
        assert_eq!(must(s.get_version(v2, scope(1), &h, 1).await, "get"), None);
        assert!(must(s.list_versions(v2, scope(1), &h).await, "versions").is_empty());
        assert_eq!(must(s.counter(v1).await, "c1"), Some(2));
        assert_eq!(must(s.counter(v2).await, "c2"), Some(1));
        let mut vaults = must(s.list_vaults().await, "vaults");
        vaults.sort();
        assert_eq!(vaults, vec![v1, v2]);
        let mut b = batch(v2, 2);
        b.upsert_slots.push(slot(8));
        must(s.commit(v2, 1, &b).await, "v2 commit");
        assert_eq!(must(s.list_slots(v1).await, "slots").len(), 2);
        assert!(must(s.list_slots(vid(9)).await, "none").is_empty());
        assert!(must(s.list_heads(vid(9)).await, "none").is_empty());
    }

    /// Slot upserts replace by id; deletes remove.
    pub async fn slot_upsert_delete(s: Arc<dyn VaultStore>) {
        let v = vid(1);
        create(&*s, v).await;
        let mut changed = slot(2);
        changed.label = "renamed".to_owned();
        changed.wrapped_mk = vec![0xaa; 48];
        let mut b = batch(v, 2);
        b.upsert_slots.push(changed.clone());
        b.upsert_slots.push(slot(3));
        b.delete_slots.push(slot(1).slot_id);
        must(s.commit(v, 1, &b).await, "commit");
        assert_eq!(must(s.list_slots(v).await, "slots"), vec![changed, slot(3)]);
    }

    /// Two commits with the same expected counter: exactly one succeeds.
    pub async fn concurrent_commits_one_wins(s: Arc<dyn VaultStore>) {
        let v = vid(1);
        create(&*s, v).await;
        let mut a = batch(v, 2);
        a.upsert_heads.push(head(scope(1), &handle("a"), 1));
        let mut b = batch(v, 2);
        b.upsert_heads.push(head(scope(1), &handle("b"), 1));
        let (ra, rb) = futures_join(s.commit(v, 1, &a), s.commit(v, 1, &b)).await;
        assert!(ra.is_ok() != rb.is_ok(), "{ra:?} {rb:?}");
        let loser = if ra.is_ok() { rb } else { ra };
        assert_eq!(loser, Err(StoreError::CounterMismatch { actual: 2 }));
        assert_eq!(must(s.list_heads(v).await, "heads").len(), 1);
    }

    /// `counter()` equals the committed vault counter.
    pub async fn counter_matches_vault_row(s: Arc<dyn VaultStore>) {
        let v = vid(1);
        create(&*s, v).await;
        for c in 2..5 {
            must(s.commit(v, c - 1, &batch(v, c)).await, "commit");
            assert_eq!(must(s.counter(v).await, "counter"), Some(c));
            assert_eq!(some(must(s.load_vault(v).await, "load"), "row").counter, c);
        }
        // A jump (the re-baseline commit) is allowed.
        must(s.commit(v, 4, &batch(v, 10)).await, "jump");
        assert_eq!(must(s.counter(v).await, "counter"), Some(10));
    }

    /// 64 KiB payload, 16 pins and a 200-byte label round-trip.
    pub async fn large_values(s: Arc<dyn VaultStore>) {
        let v = vid(1);
        create(&*s, v).await;
        let h = handle("big");
        let mut r = version(scope(1), &h, 1);
        r.pins = (0..16)
            .map(|i| format!("https://h{i:02}.example:443/p"))
            .collect();
        r.label = "l".repeat(200);
        if let Some(sp) = r.sealed.as_mut() {
            sp.payload_ct = (0..65_536u32).map(|i| i.to_be_bytes()[3]).collect();
        }
        let mut b = batch(v, 2);
        b.upsert_heads.push(head(scope(1), &h, 1));
        b.insert_versions.push(r.clone());
        must(s.commit(v, 1, &b).await, "commit");
        assert_eq!(
            must(s.get_version(v, scope(1), &h, 1).await, "get"),
            Some(r)
        );
    }
}

/// Polls two futures concurrently on the current task (no extra dependency).
async fn futures_join<A: Future, B: Future>(a: A, b: B) -> (A::Output, B::Output) {
    tokio::join!(a, b)
}

/// Generates one `#[test]` per listed case inside a module `vault_store_contract`.
#[doc(hidden)]
#[macro_export]
macro_rules! __vault_store_contract_cases {
    ($make:expr; $($case:ident),+ $(,)?) => {
        #[allow(unused_imports)]
        mod vault_store_contract {
            use super::*;
            $(
                #[test]
                fn $case() {
                    $crate::testkit::contract::run_case($make, |s| {
                        ::std::boxed::Box::pin($crate::testkit::contract::cases::$case(s))
                    });
                }
            )+
        }
    };
}

/// Generates the `VaultStore` contract of spec 04 §14 as one `#[test]` per case, in a module
/// `vault_store_contract`. `$make` is evaluated and awaited once per case and yields `Option<S: VaultStore>`;
/// `None` skips the case.
#[macro_export]
macro_rules! assert_vault_store_contract {
    ($make:expr) => {
        $crate::__vault_store_contract_cases!($make;
            create_then_load_roundtrip, create_twice_fails, commit_cas_mismatch, commit_is_atomic,
            destroy_nulls_sealed_fields, rewrap_versions_conditional, heads_and_slots_ordering,
            versions_ascending, scope_isolation, vault_isolation, slot_upsert_delete,
            concurrent_commits_one_wins, counter_matches_vault_row, large_values,
        );
    };
}

#[cfg(test)]
mod tests {
    use crate::MemVaultStore;

    crate::assert_vault_store_contract!(async { Some(MemVaultStore::new()) });

    #[test]
    fn none_skips_the_case() {
        super::run_case(async { None::<MemVaultStore> }, |_| {
            Box::pin(async { panic!("not run") })
        });
    }
}
