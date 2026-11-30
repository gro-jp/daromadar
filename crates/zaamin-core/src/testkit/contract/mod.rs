//! The `JournalStore` contract (spec 01 §13.2): [`ContractEnv`], [`run_case`] and
//! [`assert_journal_contract!`](crate::assert_journal_contract).
//!
//! Every case is an `async fn(&dyn ContractEnv)` in [`cases`]; the macro generates one `#[test]` per case, each
//! with a fresh environment on a current-thread tokio runtime. The same cases run against `MemJournal` in this
//! crate's fast tier and against `PgJournal` in zaamin-pg's integration tier (with `zaamin.now_ms()` replaced by a
//! fake clock), so the two stores agree on every store-level rule of spec 01 §7 and §8.
//!
//! Usage (the expression is evaluated once per case and awaited; `None` skips the case, e.g. when the
//! integration database is not configured):
//!
//! ```text
//! zaamin_core::assert_journal_contract!(async { Some(zaamin_core::testkit::MemEnv::new()) });
//! zaamin_core::assert_journal_contract!(PgEnv::create());   // async fn create() -> Option<PgEnv>
//! ```

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

use crate::store::JournalStore;
use crate::wake::WakeSignal;

mod cancel;
mod children;
mod cron;
mod enqueue;
mod fencing;
mod fixture;
mod lease;
mod locks;
mod maintenance;
mod payloads;
mod promises;
mod steps;
mod timers;
mod versions;
mod worker;

/// Where every contract environment's store clock starts: 2026-01-01T00:00:00Z. The cron cases place ticks
/// relative to it (a clock that starts later fails them).
pub const CONTRACT_START_MS: i64 = 1_767_225_600_000;

/// What a store under contract test provides.
#[async_trait::async_trait]
pub trait ContractEnv: Send + Sync {
    /// The store under test (fresh for every case).
    fn store(&self) -> Arc<dyn JournalStore>;
    /// The store clock, in ms since the Unix epoch; starts at [`CONTRACT_START_MS`].
    async fn now_ms(&self) -> i64;
    /// Moves the store clock forward (PostgreSQL: updates `zaamin_test.fake_clock`).
    async fn advance_ms(&self, ms: u64);
    /// A store of the same environment (its clock and id generator) with the payload limit `max_bytes`. A case that
    /// uses it uses only it: whether it shares its tables with [`ContractEnv::store`] is up to the environment.
    fn store_with_payload_max(&self, max_bytes: u32) -> Arc<dyn JournalStore>;
    /// The wake signal the worker scenarios subscribe to. Its `wait` must block up to `max_wait_ms` (the
    /// worker loop of `graceful_shutdown_releases_leases` waits on it). The default is an unconnected in-memory
    /// signal without a sleeper, whose `wait` returns at once; override it.
    fn wake(&self) -> Arc<dyn WakeSignal> {
        Arc::new(crate::mem::MemWake::new())
    }
}

/// The future of one case.
pub type CaseFuture<'a> = Pin<Box<dyn Future<Output = ()> + 'a>>;

/// Runs one case on a fresh current-thread runtime: awaits `make` (a `None` environment skips the case) and then
/// the case. Called by the code [`assert_journal_contract!`](crate::assert_journal_contract) generates.
///
/// # Panics
///
/// If the runtime cannot be built, or the case fails.
pub fn run_case<E, F>(make: F, case: impl for<'a> FnOnce(&'a dyn ContractEnv) -> CaseFuture<'a>)
where
    E: ContractEnv,
    F: Future<Output = Option<E>>,
{
    let rt = match tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    {
        Ok(rt) => rt,
        Err(e) => panic!("contract runtime: {e}"),
    };
    rt.block_on(async move {
        let Some(env) = make.await else {
            return;
        };
        case(&env).await;
    });
}

/// The contract cases, one `async fn(&dyn ContractEnv)` each (generated tests call them by name).
#[doc(hidden)]
pub mod cases {
    pub use super::cancel::*;
    pub use super::children::*;
    pub use super::cron::*;
    pub use super::enqueue::*;
    pub use super::fencing::{
        expired_lease_block_rejected, expired_lease_commit_entries_rejected,
        expired_lease_complete_rejected, expired_lease_enqueue_child_rejected,
        expired_lease_fail_rejected, expired_lease_finish_cancelled_rejected,
        expired_lease_load_journal_rejected, expired_lease_lock_acquire_rejected,
        expired_lease_lock_release_rejected, expired_lease_mark_indeterminate_rejected,
        expired_lease_park_rejected_without_locks, expired_lease_park_timer_rejected,
        expired_lease_promise_await_rejected, expired_lease_promise_create_rejected,
        expired_lease_promise_peek_rejected, expired_lease_record_step_result_rejected,
        expired_lease_record_step_retry_rejected, expired_lease_record_step_started_rejected,
        expired_lease_release_lease_rejected, expired_lease_renew_rejected,
        fenced_calls_succeed_under_a_valid_lease, invalid_arguments_rejected_identically,
        lease_token_not_reused_after_retention, same_worker_id_old_epoch_rejected,
        stale_lease_fenced_before_argument_checks, zombie_block_rejected_after_reclaim,
        zombie_commit_entries_rejected_after_reclaim, zombie_complete_rejected_after_reclaim,
        zombie_enqueue_child_rejected_after_reclaim, zombie_fail_rejected_after_reclaim,
        zombie_finish_cancelled_rejected_after_reclaim, zombie_load_journal_rejected_after_reclaim,
        zombie_lock_acquire_rejected_after_reclaim, zombie_lock_release_rejected_after_reclaim,
        zombie_mark_indeterminate_rejected_after_reclaim, zombie_park_rejected_without_locks,
        zombie_park_timer_rejected_after_reclaim, zombie_promise_await_rejected_after_reclaim,
        zombie_promise_create_rejected_after_reclaim, zombie_promise_peek_rejected_after_reclaim,
        zombie_record_step_result_rejected_after_reclaim,
        zombie_record_step_retry_rejected_after_reclaim,
        zombie_record_step_started_rejected_after_reclaim,
        zombie_release_lease_rejected_after_reclaim, zombie_renew_rejected_after_reclaim,
    };
    pub use super::lease::*;
    pub use super::locks::*;
    pub use super::maintenance::*;
    pub use super::payloads::*;
    pub use super::promises::*;
    pub use super::steps::*;
    pub use super::timers::*;
    pub use super::versions::*;
    pub use super::worker::*;
}

/// Generates one `#[test]` per listed case inside a module `journal_contract`.
#[doc(hidden)]
#[macro_export]
macro_rules! __journal_contract_cases {
    ($make_env:expr; $($case:ident),+ $(,)?) => {
        #[allow(unused_imports)]
        mod journal_contract {
            use super::*;
            $(
                #[test]
                fn $case() {
                    $crate::testkit::contract::run_case($make_env, |env| {
                        ::std::boxed::Box::pin($crate::testkit::contract::cases::$case(env))
                    });
                }
            )+
        }
    };
}

/// Generates the store contract of spec 01 §13.2 as one `#[test]` per case, in a module `journal_contract`.
///
/// `$make_env` is an expression evaluated (and awaited) once per case whose output is
/// `Option<E: ContractEnv>`; `None` skips the case. See [`testkit::contract`](crate::testkit::contract).
#[macro_export]
macro_rules! assert_journal_contract {
    ($make_env:expr) => {
        $crate::__journal_contract_cases!($make_env;
            // enqueue
            enqueue_creates_queued, enqueue_idempotent_same_input, enqueue_conflict_different_input,
            enqueue_with_caller_run_id_idempotent, enqueue_caller_run_id_conflict,
            enqueue_caller_run_id_and_key_name_different_runs_conflict,
            enqueue_caller_run_id_with_key_already_used_conflict, enqueue_caller_run_id_concurrent_one_row,
            enqueue_nil_run_id_rejected, generated_run_id_collision_draws_fresh_id,
            enqueue_not_before_not_claimable_early, payload_too_large_rejected,
            nul_in_payload_handled_identically, deep_payloads_rejected_identically,
            numbers_normalized_identically, failure_codes_sanitized_identically,
            payload_limit_applied_identically, reserved_tick_keys_rejected,
            // claim / lease
            claim_increments_epoch, claim_respects_registered_keys, concurrent_claims_disjoint,
            claim_order_priority_then_due, expired_lease_reclaimed_counts_reclaim, renew_extends_lease,
            renew_reports_cancel, huge_lease_ms_saturates, release_lease_requeues, expire_worker_leases_makes_claimable,
            starvation_old_due_run_claimed_within_n_passes,
            // fencing / zombie
            zombie_renew_rejected_after_reclaim, expired_lease_renew_rejected,
            zombie_load_journal_rejected_after_reclaim, expired_lease_load_journal_rejected,
            zombie_release_lease_rejected_after_reclaim, expired_lease_release_lease_rejected,
            zombie_commit_entries_rejected_after_reclaim, expired_lease_commit_entries_rejected,
            zombie_record_step_started_rejected_after_reclaim, expired_lease_record_step_started_rejected,
            zombie_record_step_result_rejected_after_reclaim, expired_lease_record_step_result_rejected,
            zombie_record_step_retry_rejected_after_reclaim, expired_lease_record_step_retry_rejected,
            zombie_mark_indeterminate_rejected_after_reclaim, expired_lease_mark_indeterminate_rejected,
            zombie_park_timer_rejected_after_reclaim, expired_lease_park_timer_rejected,
            zombie_promise_create_rejected_after_reclaim, expired_lease_promise_create_rejected,
            zombie_promise_await_rejected_after_reclaim, expired_lease_promise_await_rejected,
            zombie_promise_peek_rejected_after_reclaim, expired_lease_promise_peek_rejected,
            zombie_lock_acquire_rejected_after_reclaim, expired_lease_lock_acquire_rejected,
            zombie_lock_release_rejected_after_reclaim, expired_lease_lock_release_rejected,
            zombie_enqueue_child_rejected_after_reclaim, expired_lease_enqueue_child_rejected,
            zombie_complete_rejected_after_reclaim, expired_lease_complete_rejected,
            zombie_fail_rejected_after_reclaim, expired_lease_fail_rejected,
            zombie_finish_cancelled_rejected_after_reclaim, expired_lease_finish_cancelled_rejected,
            zombie_block_rejected_after_reclaim, expired_lease_block_rejected,
            same_worker_id_old_epoch_rejected, lease_token_not_reused_after_retention,
            stale_lease_fenced_before_argument_checks, invalid_arguments_rejected_identically,
            zombie_park_rejected_without_locks, expired_lease_park_rejected_without_locks,
            fenced_calls_succeed_under_a_valid_lease,
            // steps and journaled values
            step_result_replayed_not_rerun, step_terminal_failure_replayed,
            retry_wait_parks_and_wakes_at_retry_at, retry_attempt_counter_persists,
            locals_flushed_atomically_with_write, journal_conflict_on_different_entry,
            identical_reinsert_idempotent, journaled_values_replay_identically, step_failure_retry_must_match,
            // at-most-once
            amo_marker_then_result, amo_marker_without_result_becomes_indeterminate,
            amo_marker_requires_valid_lease, amo_started_marked_indeterminate_on_cancel,
            amo_second_start_never_invokes,
            // promises
            resolve_before_create, resolve_before_await, resolve_while_parked_wakes,
            resolve_while_running_does_not_requeue, reject_wins_over_later_resolve, identical_resolve_duplicate,
            different_resolve_conflict, await_returns_settled_immediately, deadline_shrinks_only,
            promise_create_reports_effective_deadline, promise_create_retry_returns_recorded,
            await_after_deadline_times_out, resolve_after_deadline_unswept_gets_timed_out,
            sweep_times_out_and_wakes, deadline_race_resolve_first, deadline_race_sweep_first,
            resolve_unknown_run_not_found, resolve_terminal_run_rejected, pending_promises_cancelled_on_terminal,
            peek_never_parks,
            // timers
            timer_parks_until_wake_at, timer_due_by_store_clock, timer_wake_at_journaled_once,
            sleep_with_lock_rejected,
            // locks
            lock_free_granted, lock_contended_parks, lock_fifo_three_waiters, release_hands_off_and_wakes,
            release_on_complete, release_on_fail, release_on_cancel, waiter_cancel_removed, reentry_rejected,
            release_not_held_rejected, await_with_lock_rejected, lock_survives_reclaim,
            lock_wait_while_holding_lower_key,
            // cancellation
            cancel_queued_finalizes, cancel_waiting_finalizes_cancels_promises, cancel_running_sets_flag,
            cancel_terminal_noop, cancel_cascades_to_children, cancel_then_promise_park_no_deadline_returns_cancelled,
            cancel_then_timer_park_returns_cancelled, cancel_then_lock_contended_returns_cancelled_no_waiter,
            cancel_then_retry_park_returns_cancelled, park_then_cancel_finalizes_directly,
            cancel_then_amo_start_not_started, complete_after_cancel_request_completes,
            parent_terminal_child_lock_waiter_removed, cancel_then_block_finalizes_cancelled,
            cancel_requested_run_claimed_whatever_its_version,
            // versions
            unregistered_due_run_marked_version_missing, version_missing_not_replayed,
            requeue_version_missing_on_register, requeue_blocked_nondeterministic,
            version_served_by_live_worker_not_marked_missing, workflow_version_above_i32_max_rejected,
            // children
            enqueue_child_idempotent_on_replay, child_completion_settles_parent_promise,
            child_failure_rejects_parent_promise, enqueue_child_retry_returns_recorded_child,
            enqueue_child_records_the_child_it_returns, external_child_links_rejected,
            child_links_name_the_leased_run,
            // cron
            upsert_same_name_returns_same_id, set_enabled_false_stops_ticks, tick_materialized_once,
            concurrent_materializers_one_run_per_tick, misfire_skip_within_grace, misfire_skip_beyond_grace,
            misfire_skip_beyond_grace_keeps_last_tick_ms, misfire_run_once, misfire_run_all_capped,
            disabled_schedule_not_fired, unregistered_workflow_tick_left_due,
            left_due_schedules_do_not_starve_registered, dst_gap_and_overlap,
            schedule_input_payload_limit, schedule_changes_publish_a_hint,
            // maintenance
            retention_deletes_only_old_terminal, retention_detaches_children, next_due_at_reports_min,
            next_due_at_includes_schedules,
            // worker scenarios
            replay_after_crash_between_steps, determinism_violation_by_name, determinism_violation_by_input_hash,
            determinism_violation_by_kind, trailing_entries_violation, at_most_once_crash_after_effect_indeterminate,
            at_most_once_crash_before_marker_reexecutes_once, approval_flow_resolve_after_restart,
            quota_sleep_until_survives_restart, lock_held_across_await_fails_run, reclaim_limit_fails_run,
            panic_in_body_fails_run, panic_in_step_retried, cancel_signal_reaches_step_closure,
            amo_cancel_during_closure_records_result, amo_cancel_then_crash_finalizes_indeterminate,
            cancel_between_renewal_and_park_finalizes, graceful_shutdown_releases_leases,
            nul_outputs_fail_cleanly, store_refused_output_fails_run,
            cancel_of_unregistered_version_finalized_by_worker, version_missing_requeued_by_running_worker,
            step_numbers_replay_identically, undecodable_step_output_is_a_step_failure,
            journal_hole_blocks_before_running_code, determinism_checked_before_lock_misuse,
        );
    };
}

#[cfg(test)]
mod tests {
    use super::super::MemEnv;

    crate::assert_journal_contract!(async { Some(MemEnv::new()) });

    #[test]
    fn a_none_environment_skips() {
        super::run_case(async { None::<MemEnv> }, |_| {
            Box::pin(async { panic!("must not run") })
        });
    }
}
