//! The audit log contract of spec 08 §10: [`assert_audit_log_contract!`](crate::assert_audit_log_contract).
//!
//! Compiled under `cfg(test)` and feature `test-util` (spec 00 §3.4). Every case is an `async fn(&dyn
//! AuditLogContractEnv)`; the macro generates one `#[test]` per case, each with a fresh environment. The same cases
//! run against `MemAuditLog` in this crate's fast tier and against `PgAuditLog` in `daromadar-store-pg`'s
//! integration tier, so both stores agree on every rule of spec 08 §5, §6, §7.1 and §9.1.
//!
//! Cases 1 to 10 of spec 08 §10 are here. Case 9 checks a purge on both sides: the store's (the five purge
//! columns, the redacted payload, `PayloadAlreadyTampered`, `prior_purge_seq`, the `(target_seq, scan_id)` repeat)
//! and the verifier's (`purged_payloads`, `PURGED_PAYLOAD_MISMATCH`, through [`crate::verify_workspace`]). Case 11
//! (the JSONB round trip of every catalogue variant) joins with the catalogue fixtures. Where a case says the chain
//! "verifies", it recomputes the genesis, every link, entry hash and unpurged payload hash with this crate's chain
//! functions.
//!
//! Spec 08 §10 has the factory return the log and a clock controller; here one environment provides both, plus
//! what a PostgreSQL store needs for its foreign keys (a workspace row) and the one direct row edit case 9 needs.
//!
//! Usage (`$make_env` is evaluated and awaited once per case; `None` skips the case, e.g. when the integration
//! database is not configured):
//!
//! ```text
//! daromadar_audit::assert_audit_log_contract!(async { Some(MyEnv::new()) });
//! // PostgreSQL needs a tokio runtime: name a runner, `fn(CaseFuture<'_>)`.
//! daromadar_audit::assert_audit_log_contract!(PgEnv::create(), runner = tokio_runner);
//! ```
//!
//! The default runner, [`block_on`], is a minimal executor for logs whose futures complete without an I/O reactor
//! (`MemAuditLog`). The concurrency case uses `futures::future::join_all`, so a PostgreSQL log sees real
//! interleaving across its pool connections.

use std::fmt;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll, Wake, Waker};

use daromadar_types::WorkspaceId;

use crate::{AuditLog, ChainInfo, StoredEntry, chain};

mod cases;

/// The future of one case.
pub type CaseFuture<'a> = Pin<Box<dyn Future<Output = ()> + 'a>>;

/// Runs one case's future to completion (the default is [`block_on`]; PostgreSQL environments pass a function that
/// builds a tokio runtime).
pub type Runner = fn(CaseFuture<'_>);

/// What an audit log under contract test provides (spec 08 §10: the log and its clock controller).
#[async_trait::async_trait]
pub trait AuditLogContractEnv: Send + Sync {
    /// The log under test, fresh for every case. It sees only the chains its own case creates: give each case its
    /// own database or schema, or run the cases one at a time. Case 4 appends to every chain the log sees, and
    /// cases 2, 3 and 10 assert exact seqs, so two cases sharing one database (nextest runs them in parallel)
    /// would write into each other's chains and fail at random.
    fn log(&self) -> Arc<dyn AuditLog>;
    /// A fresh workspace the log may create a chain for (a PostgreSQL environment inserts its `workspaces` row).
    async fn workspace(&self) -> WorkspaceId;
    /// Makes the next appends to `ws` read a clock `by_ms` earlier than the chain head's `recorded_at_ms` (case 5,
    /// a clock that goes backwards): by moving the clock back, or, where the log reads the database clock, by moving
    /// the stored `head_recorded_at_ms` forward (spec 13's `audit_chains` guard allows that column to change).
    async fn clock_behind_head(&self, ws: WorkspaceId, by_ms: u64);
    /// Replaces the stored payload of entry `seq` of `ws` directly, keeping every hash and purge column, as a
    /// database writer would (case 9; spec 14 ADV-04a). A PostgreSQL environment makes the edit as
    /// `daromadar_owner` with the `audit_payloads` guard trigger disabled for the edit.
    async fn tamper_payload(&self, ws: WorkspaceId, seq: u64, payload: serde_json::Value);
}

struct ThreadWaker(std::thread::Thread);

impl Wake for ThreadWaker {
    fn wake(self: Arc<Self>) {
        self.0.unpark();
    }
}

/// Polls `fut` to completion on the current thread, parking between polls. Enough for futures that are woken by
/// other threads or complete at once (`MemAuditLog`); it drives no I/O reactor or timer.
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
/// [`assert_audit_log_contract!`](crate::assert_audit_log_contract) generates.
pub fn run_case<E, F>(
    runner: Runner,
    make: F,
    case: impl for<'a> FnOnce(&'a dyn AuditLogContractEnv) -> CaseFuture<'a>,
) where
    E: AuditLogContractEnv,
    F: Future<Output = Option<E>>,
{
    runner(Box::pin(async move {
        if let Some(env) = make.await {
            case(&env).await;
        }
    }));
}

/// The contract cases, one `async fn(&dyn AuditLogContractEnv)` each (generated tests call them by name).
#[doc(hidden)]
pub mod all_cases {
    pub use super::cases::*;
}

/// Generates one `#[test]` per case inside a module `audit_log_contract`; the cases after `slow:` go into its
/// submodule `slow`, so their names contain `::slow::` (spec 11 §5.1).
#[doc(hidden)]
#[macro_export]
macro_rules! __audit_log_contract_cases {
    ($make_env:expr, $runner:path; $($case:ident),+ ; slow: $($slow_case:ident),+ $(,)?) => {
        #[allow(unused_imports)]
        mod audit_log_contract {
            use super::*;
            $(
                #[test]
                fn $case() {
                    $crate::contract::run_case($runner, $make_env, |env| {
                        ::std::boxed::Box::pin($crate::contract::all_cases::$case(env))
                    });
                }
            )+

            mod slow {
                use super::*;
                $(
                    #[test]
                    fn $slow_case() {
                        $crate::contract::run_case($runner, $make_env, |env| {
                            ::std::boxed::Box::pin($crate::contract::all_cases::$slow_case(env))
                        });
                    }
                )+
            }
        }
    };
}

/// Generates spec 08 §10's audit log contract, cases 1 to 10, as one `#[test]` per case in a module
/// `audit_log_contract`. `$make_env` is evaluated and awaited once per case; its output is
/// `Option<E: AuditLogContractEnv>` and `None` skips the case. `runner = path` names a
/// [`Runner`](crate::contract::Runner) (default [`default_runner`](crate::contract::default_runner)).
///
/// Case 3 (32 appenders × 50 events, then a full chain check) takes longer than the fast tier's 100 ms per test on
/// the dev machine, so it is generated in the submodule `slow`: the slow tier runs it on `MemAuditLog`, and the
/// integration tier, which runs every non-live test, runs it on PostgreSQL.
#[macro_export]
macro_rules! assert_audit_log_contract {
    ($make_env:expr) => {
        $crate::assert_audit_log_contract!($make_env, runner = $crate::contract::default_runner);
    };
    ($make_env:expr, runner = $runner:path) => {
        $crate::__audit_log_contract_cases!($make_env, $runner;
            case01_ensure_chain_idempotent_genesis_recomputes,
            case02_batch_append_consecutive_receipts_match_read_range,
            case04_all_workspaces_one_copy_per_chain,
            case05_recorded_at_monotonic_when_clock_goes_back,
            case06_float_rejected_key_order_irrelevant,
            case07_put_checkpoint_idempotent_conflict_unsigned_stored,
            case08_set_checkpoint_signature_once,
            case09_purge_payload_store_rules,
            case10_read_range_paginates;
            slow: case03_concurrent_appenders_gapless_valid_chain,
        );
    };
}

/// Unwraps a result or option inside a contract case, panicking with `what` and the error (the cases are test code
/// compiled outside `cfg(test)`, where `unwrap` is denied).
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

/// Asserts that `entries` (the whole chain, in seq order) form the valid chain `info` describes: genesis
/// recomputes, seqs are gapless from 1, each `prev_hash` is the previous entry hash (the genesis for seq 1), each
/// entry hash and each unpurged payload hash recomputes, and the head is the last entry.
#[track_caller]
pub(crate) fn assert_valid_chain(info: &ChainInfo, entries: &[StoredEntry]) {
    assert_eq!(
        chain::genesis_hash(info.chain_id, info.workspace_id, info.created_at_ms),
        info.genesis_hash,
        "genesis recomputes"
    );
    let mut prev = info.genesis_hash;
    let mut last_t = i64::MIN;
    for (i, e) in entries.iter().enumerate() {
        let h = &e.header;
        let expect = u64::try_from(i).must("index") + 1;
        assert_eq!(h.seq, expect, "gapless seq");
        assert_eq!(h.chain_id, info.chain_id, "chain id at seq {expect}");
        assert_eq!(h.prev_hash, prev, "prev_hash at seq {expect}");
        assert!(
            h.recorded_at_ms >= last_t,
            "time regression at seq {expect}"
        );
        assert_eq!(
            chain::entry_hash(&h.entry_header()),
            h.entry_hash,
            "entry_hash at seq {expect}"
        );
        if e.purge_seq.is_none() {
            assert_eq!(
                chain::payload_hash(&h.event_type, e.payload_version, &e.payload)
                    .must("payload hash"),
                h.payload_hash,
                "payload_hash at seq {expect}"
            );
        }
        prev = h.entry_hash;
        last_t = h.recorded_at_ms;
    }
    assert_eq!(
        info.head.seq,
        u64::try_from(entries.len()).must("len"),
        "head seq"
    );
    assert_eq!(info.head.hash, prev, "head hash");
}

#[cfg(test)]
mod tests;
