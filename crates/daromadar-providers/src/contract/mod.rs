//! The provider state store contract of spec 05 (Tests "Quota state machine" store half, "Profile rows",
//! "Certification store write", spec 13 `profile_credential_handle_rule`):
//! [`assert_provider_state_store_contract!`](crate::assert_provider_state_store_contract).
//!
//! Compiled under `cfg(test)` and feature `test-util` (spec 00 §3.4). Every case is an
//! `async fn(&dyn ProviderStateContractEnv)`; the macro generates one `#[test]` per case, each with a
//! fresh environment. The same cases run against [`MemProviderStateStore`](crate::state::MemProviderStateStore)
//! in this crate's fast tier and against `daromadar-store-pg` in its integration tier, so both stores
//! agree on spec 05 §10.3, the profile columns of §4.10 and spec 13's `CHECK`s.
//!
//! Usage (`$make_env` is evaluated and awaited once per case; `None` skips the case, e.g. when the
//! integration database is not configured):
//!
//! ```text
//! daromadar_providers::assert_provider_state_store_contract!(async { Some(MyEnv::new()) });
//! // PostgreSQL needs a tokio runtime: name a runner, `fn(CaseFuture<'_>)`.
//! daromadar_providers::assert_provider_state_store_contract!(PgEnv::create(), runner = tokio_runner);
//! ```

use std::fmt;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll, Wake, Waker};

use daromadar_types::{EpochMs, ProviderId};

use crate::facts::ProviderAuditFact;
use crate::harness::{LoginDetail, LoginStatusKind};
use crate::state::{ProviderProfileRow, ProviderStateStore, config_digest};
use crate::types::{AuthMode, ProviderKind};

mod cases;

/// Where the contract cases' clocks start: 2026-01-01T00:00:00Z.
pub const CONTRACT_START_MS: EpochMs = 1_767_225_600_000;

/// The future of one case.
pub type CaseFuture<'a> = Pin<Box<dyn Future<Output = ()> + 'a>>;

/// Runs one case's future to completion (the default is [`block_on`]; PostgreSQL environments pass a
/// function that builds a tokio runtime).
pub type Runner = fn(CaseFuture<'_>);

/// What a provider state store under contract test provides.
#[async_trait::async_trait]
pub trait ProviderStateContractEnv: Send + Sync {
    /// The store under test (fresh, empty tables for every case).
    fn store(&self) -> Arc<dyn ProviderStateStore>;
    /// A second handle on the same tables (PostgreSQL: a new connection), for spec 05's "a new store
    /// reader".
    fn reader(&self) -> Arc<dyn ProviderStateStore>;
    /// Every audit fact the store recorded so far, in order.
    async fn facts(&self) -> Vec<ProviderAuditFact>;
}

/// A valid `claude` profile row as `daromadar init` creates it (§14.5): subscription mode, the profile
/// directory, a config snapshot, login `unknown`, nothing certified or acknowledged.
pub fn claude_profile(updated_at_ms: EpochMs) -> ProviderProfileRow {
    let provider_id = ProviderId::claude();
    let config_snapshot =
        serde_json::json!({"kind": "claude_cli", "enabled": true, "auth": "subscription"});
    ProviderProfileRow {
        config_digest: config_digest(&provider_id, &config_snapshot),
        provider_id,
        kind: ProviderKind::ClaudeCli,
        auth_mode: AuthMode::Subscription,
        profile_dir: Some("/data/providers/claude/".into()),
        binary_path: None,
        credential_handle: None,
        config_snapshot,
        cli_version: None,
        binary_sha256: None,
        certified_version: None,
        certified_binary_sha256: None,
        certified_at_ms: None,
        init_baseline: None,
        login_status: LoginStatusKind::Unknown,
        login_detail: LoginDetail::default(),
        terms_ack_at_ms: None,
        terms_digest: None,
        terms_quote_set_version: None,
        context_window_tokens: None,
        last_selftest_at_ms: None,
        last_selftest_ok: None,
        last_selftest_report: None,
        last_failed_canary_report: None,
        updated_at_ms,
    }
}

struct ThreadWaker(std::thread::Thread);

impl Wake for ThreadWaker {
    fn wake(self: Arc<Self>) {
        self.0.unpark();
    }
}

/// Polls `fut` to completion on the current thread, parking between polls. Enough for futures that are
/// woken by other threads or complete at once (the mem store); it drives no I/O reactor or timer.
pub fn block_on<F: Future>(fut: F) -> F::Output {
    let mut fut = std::pin::pin!(fut);
    let waker = Waker::from(Arc::new(ThreadWaker(std::thread::current())));
    let mut cx = Context::from_waker(&waker);
    loop {
        match fut.as_mut().poll(&mut cx) {
            Poll::Ready(v) => return v,
            Poll::Pending => std::thread::park(),
        }
    }
}

/// The default [`Runner`]: [`block_on`].
pub fn default_runner(fut: CaseFuture<'_>) {
    block_on(fut);
}

/// Runs one case: awaits `make` (a `None` environment skips the case), then the case. Called by the code
/// [`assert_provider_state_store_contract!`](crate::assert_provider_state_store_contract) generates.
pub fn run_case<E, F>(
    runner: Runner,
    make: F,
    case: impl for<'a> FnOnce(&'a dyn ProviderStateContractEnv) -> CaseFuture<'a>,
) where
    E: ProviderStateContractEnv,
    F: Future<Output = Option<E>>,
{
    runner(Box::pin(async move {
        if let Some(env) = make.await {
            case(&env).await;
        }
    }));
}

/// The contract cases, one `async fn(&dyn ProviderStateContractEnv)` each (generated tests call them by
/// name).
#[doc(hidden)]
pub mod all_cases {
    pub use super::cases::*;
}

/// Unwraps a result or option inside a contract case, panicking with `what` and the error (the cases are
/// test code compiled outside `cfg(test)`, where `unwrap` is denied).
pub(crate) trait Must<T> {
    /// The value, or a panic naming `what`.
    fn must(self, what: &str) -> T;
}

impl<T, E: fmt::Display> Must<T> for Result<T, E> {
    #[track_caller]
    fn must(self, what: &str) -> T {
        match self {
            Ok(v) => v,
            Err(e) => panic!("{what}: {e}"),
        }
    }
}

impl<T> Must<T> for Option<T> {
    #[track_caller]
    fn must(self, what: &str) -> T {
        match self {
            Some(v) => v,
            None => panic!("{what}: missing"),
        }
    }
}

#[doc(hidden)]
#[macro_export]
macro_rules! __provider_state_store_contract_cases {
    ($make_env:expr, $runner:path; $($case:ident),+ $(,)?) => {
        #[allow(unused_imports)]
        mod provider_state_store_contract {
            use super::*;
            $(
                #[test]
                fn $case() {
                    $crate::contract::run_case($runner, $make_env, |env| {
                        ::std::boxed::Box::pin($crate::contract::all_cases::$case(env))
                    });
                }
            )+
        }
    };
}

/// Generates spec 05's provider state store cases as one `#[test]` per case, in a module
/// `provider_state_store_contract`. `$make_env` is an expression of type `impl Future<Output =
/// Option<E: ProviderStateContractEnv>>`; `runner = <path>` names a [`Runner`] (default [`block_on`]).
#[macro_export]
macro_rules! assert_provider_state_store_contract {
    ($make_env:expr) => {
        $crate::assert_provider_state_store_contract!($make_env, runner = $crate::contract::default_runner);
    };
    ($make_env:expr, runner = $runner:path) => {
        $crate::__provider_state_store_contract_cases!($make_env, $runner;
            profile_round_trip_replaces_the_whole_row,
            profile_credential_handle_rule,
            profile_checks_refuse_and_write_nothing,
            terms_acknowledged_once_per_change,
            login_changed_on_state_or_auth_mode_change,
            status_needs_a_profile_row,
            gate_failure_decertifies_with_one_fact,
            uncertified_survives_auth_failure_and_login,
            unknown_reset_cooldown_doubles_and_resets_after_success,
            turn_ok_settles_every_row_of_the_provider,
            invalid_utilization_writes_nothing,
            invalid_quota_window_writes_nothing,
            disabled_ignores_events_until_config_on,
            certify_is_one_transaction,
        );
    };
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::MemProviderStateStore;

    struct MemEnv {
        store: Arc<MemProviderStateStore>,
    }

    #[async_trait::async_trait]
    impl ProviderStateContractEnv for MemEnv {
        fn store(&self) -> Arc<dyn ProviderStateStore> {
            self.store.clone()
        }
        fn reader(&self) -> Arc<dyn ProviderStateStore> {
            self.store.clone()
        }
        async fn facts(&self) -> Vec<ProviderAuditFact> {
            self.store.facts()
        }
    }

    crate::assert_provider_state_store_contract!(async {
        Some(MemEnv {
            store: Arc::new(MemProviderStateStore::new()),
        })
    });

    #[test]
    fn a_none_environment_skips_the_case() {
        run_case::<MemEnv, _>(default_runner, async { None }, |_| {
            Box::pin(async { panic!("must not run") })
        });
    }

    #[test]
    fn the_fixture_profile_is_valid() {
        assert_eq!(
            claude_profile(CONTRACT_START_MS).constraint_violation(),
            None
        );
    }
}
