//! `assert_control_store_contract!` (spec 13 Tests, spec 12 §18): one set of cases that runs against
//! `MemControlStore` in the fast tier and against `PgControlStore` in `daromadar-store-pg`'s integration tier, so the
//! two stores agree on every rule of spec 13.
//!
//! Compiled under `cfg(test)` and feature `test-util` (spec 00 §3.4). Usage, with an
//! `async fn(Arc<dyn ControlMacKey>) -> Arc<dyn ControlStore>` that returns an empty store built with the given key:
//!
//! ```text
//! daromadar_runtime::assert_control_store_contract!(MemControlStore::new_for_tests);
//! ```
//!
//! The macro expands one module `control_store_contract` with one submodule per group and one `#[tokio::test]` per
//! case (the calling crate needs `tokio` with `macros` and `rt`), so its names never clash with the caller's. Each case gets a fresh [`ContractEnv`]: the store and the [`FakeControlMacKey`] it was built
//! with, which a case can switch to sealed. Cases live in the group files (`tenancy`, `runs`, …); a case is a
//! `pub async fn <case>(env: &ContractEnv)` there and one line in that group's macro. Cases of later sub-traits,
//! methods and approval kinds join with the worktree that builds them (spec 13 §12 "By milestone").

use std::future::Future;
use std::sync::Arc;

use daromadar_types::control_mac::{ControlMacKey, FakeControlMacKey};

use crate::store::ControlStore;

pub mod abandon;
pub mod approvals;
pub mod artifacts;
pub mod cancel;
pub mod cross;
pub mod ledger;
pub mod maintenance;
pub mod notifications;
pub mod orphans;
pub mod policy;
pub mod questions;
pub mod runs;
pub mod tenancy;
pub mod transcript;
pub mod turns;

/// The fixed control-MAC key of the contract runs.
pub const CONTRACT_MAC_KEY: [u8; 32] = [0x5a; 32];

/// Where a store's clock starts in the contract runs: 2026-01-01T00:00:00Z (the same instant as spec 07's
/// contract cases).
pub const CONTRACT_START_MS: i64 = 1_767_225_600_000;

/// What one case gets: a fresh, empty store and the key it was built with.
pub struct ContractEnv {
    /// The store under test.
    pub store: Arc<dyn ControlStore>,
    /// The store's control-MAC key; `key.set_sealed(true)` makes it behave like a sealed vault.
    pub key: Arc<FakeControlMacKey>,
}

impl std::fmt::Debug for ContractEnv {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ContractEnv").finish_non_exhaustive()
    }
}

impl ContractEnv {
    /// Builds the store with a fresh [`CONTRACT_MAC_KEY`] key.
    pub async fn new<F, Fut>(ctor: F) -> Self
    where
        F: FnOnce(Arc<dyn ControlMacKey>) -> Fut,
        Fut: Future<Output = Arc<dyn ControlStore>>,
    {
        let key = Arc::new(FakeControlMacKey::new(CONTRACT_MAC_KEY));
        let dyn_key: Arc<dyn ControlMacKey> = key.clone();
        let store = ctor(dyn_key).await;
        Self { store, key }
    }
}

/// Runs every case of spec 13's `ControlStore` contract against the stores built by `$ctor`.
#[macro_export]
macro_rules! assert_control_store_contract {
    ($ctor:expr) => {
        mod control_store_contract {
            #[allow(unused_imports)]
            use super::*;
            $crate::__control_store_group!($ctor, tenancy);
            $crate::__control_store_group!($ctor, runs);
            $crate::__control_store_group!($ctor, transcript);
            $crate::__control_store_group!($ctor, maintenance);
            $crate::__control_store_group!($ctor, turns);
            $crate::__control_store_group!($ctor, notifications);
            $crate::__control_store_group!($ctor, questions);
            $crate::__control_store_group!($ctor, artifacts);
            $crate::__control_store_group!($ctor, ledger);
            $crate::__control_store_group!($ctor, orphans);
            $crate::__control_store_group!($ctor, policy);
            $crate::__control_store_group!($ctor, approvals);
            $crate::__control_store_group!($ctor, cancel);
            $crate::__control_store_group!($ctor, abandon);
            $crate::__control_store_group!($ctor, cross);
        }
    };
}

/// One module of tests per group, so case names may repeat across groups.
#[doc(hidden)]
#[macro_export]
macro_rules! __control_store_group {
    (@mod $ctor:expr, $group:ident, $cases:ident) => {
        mod $group {
            #[allow(unused_imports)]
            use super::*;
            $crate::$cases!($ctor);
        }
    };
    ($ctor:expr, tenancy) => { $crate::__control_store_group!(@mod $ctor, tenancy, __control_store_contract_tenancy); };
    ($ctor:expr, runs) => { $crate::__control_store_group!(@mod $ctor, runs, __control_store_contract_runs); };
    ($ctor:expr, transcript) => { $crate::__control_store_group!(@mod $ctor, transcript, __control_store_contract_transcript); };
    ($ctor:expr, maintenance) => { $crate::__control_store_group!(@mod $ctor, maintenance, __control_store_contract_maintenance); };
    ($ctor:expr, turns) => { $crate::__control_store_group!(@mod $ctor, turns, __control_store_contract_turns); };
    ($ctor:expr, notifications) => { $crate::__control_store_group!(@mod $ctor, notifications, __control_store_contract_notifications); };
    ($ctor:expr, questions) => { $crate::__control_store_group!(@mod $ctor, questions, __control_store_contract_questions); };
    ($ctor:expr, artifacts) => { $crate::__control_store_group!(@mod $ctor, artifacts, __control_store_contract_artifacts); };
    ($ctor:expr, ledger) => { $crate::__control_store_group!(@mod $ctor, ledger, __control_store_contract_ledger); };
    ($ctor:expr, orphans) => { $crate::__control_store_group!(@mod $ctor, orphans, __control_store_contract_orphans); };
    ($ctor:expr, policy) => { $crate::__control_store_group!(@mod $ctor, policy, __control_store_contract_policy); };
    ($ctor:expr, approvals) => { $crate::__control_store_group!(@mod $ctor, approvals, __control_store_contract_approvals); };
    ($ctor:expr, cancel) => { $crate::__control_store_group!(@mod $ctor, cancel, __control_store_contract_cancel); };
    ($ctor:expr, abandon) => { $crate::__control_store_group!(@mod $ctor, abandon, __control_store_contract_abandon); };
    ($ctor:expr, cross) => { $crate::__control_store_group!(@mod $ctor, cross, __control_store_contract_cross); };
}

/// One case: a fresh environment from `$ctor`, then the case function of `$group`.
#[doc(hidden)]
#[macro_export]
macro_rules! __control_store_case {
    ($ctor:expr, $group:ident :: $case:ident) => {
        #[::tokio::test]
        async fn $case() {
            let env = $crate::store::contract::ContractEnv::new($ctor).await;
            $crate::store::contract::$group::$case(&env).await;
        }
    };
}
