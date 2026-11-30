//! Contract cases: steps, journaled values and at-most-once markers (spec 01 §5.1, §5.4, §7.4).

use serde_json::json;

use super::ContractEnv;
use super::fixture::{Fx, LEASE_MS, Must, amo, assert_err, local, release, step, timer};
use crate::error::{LeaseLostReason, ZaaminError};
use crate::state::{EntryKind, EntryState, RunStatus, WaitKind};
use crate::step::StepFailure;
use crate::store::{NewEntry, RetryOutcome, StartOutcome};

fn failure(code: &str, attempts: u32) -> StepFailure {
    StepFailure {
        code: code.to_owned(),
        message: format!("{code} message"),
        attempts,
    }
}

/// A committed step result is replayed from the journal; re-recording it identically is idempotent and a
/// different result is a `JournalConflict`.
pub async fn step_result_replayed_not_rerun(env: &dyn ContractEnv) {
    let fx = Fx::new(env);
    let (id, lease) = fx.running(json!(1)).await;
    let done = step(0, "s", EntryState::Completed, Some(json!(42)));
    fx.store
        .record_step_result(&lease, &[], done.clone(), None)
        .await
        .must("record");
    let lease2 = fx.reclaim(id, 2).await;
    let j = fx.store.load_journal(&lease2).await.must("load");
    assert_eq!(j.len(), 1);
    assert!(done.matches(&j[0]));
    assert_eq!(j[0].output, Some(json!(42)));
    assert_eq!(j[0].lease_epoch, 1);
    fx.store
        .record_step_result(&lease2, &[], done.clone(), None)
        .await
        .must("identical re-record");
    assert_err(
        fx.store
            .record_step_result(
                &lease2,
                &[],
                step(0, "s", EntryState::Completed, Some(json!(43))),
                None,
            )
            .await,
        &ZaaminError::JournalConflict { seq: 0 },
        "different result",
    );
    assert_eq!(fx.entry(id, 0).await.output, Some(json!(42)));
}

/// A terminal step failure is stored with its failure and replayed.
pub async fn step_terminal_failure_replayed(env: &dyn ContractEnv) {
    let fx = Fx::new(env);
    let (id, lease) = fx.running(json!(1)).await;
    let f = failure("bad_input", 3);
    let e = NewEntry {
        attempt: 3,
        ..step(0, "s", EntryState::Failed, None)
    };
    fx.store
        .record_step_result(&lease, &[], e, Some(f.clone()))
        .await
        .must("record failed");
    let lease2 = fx.reclaim(id, 2).await;
    let j = fx.store.load_journal(&lease2).await.must("load");
    assert_eq!(j[0].state, EntryState::Failed);
    assert_eq!(j[0].failure, Some(f));
    assert_eq!(j[0].attempt, 3);
    assert_eq!(j[0].output, None);
}

/// `record_step_retry(park = true)` parks `waiting/retry` until `retry_at` by the store clock.
pub async fn retry_wait_parks_and_wakes_at_retry_at(env: &dyn ContractEnv) {
    let fx = Fx::new(env);
    let (id, lease) = fx.running(json!(1)).await;
    let retry_at = fx.now().await + 5_000;
    let e = NewEntry {
        attempt: 1,
        ..step(0, "s", EntryState::RetryWait, None)
    };
    let out = fx
        .store
        .record_step_retry(&lease, &[], e, failure("flaky", 1), retry_at, true)
        .await
        .must("retry");
    assert_eq!(out, RetryOutcome::Parked);
    let r = fx.run(id).await;
    assert_eq!(
        (r.status, r.wait_kind, r.next_wake_at_ms),
        (RunStatus::Waiting, Some(WaitKind::Retry), Some(retry_at))
    );
    assert_eq!((r.lease_worker_id, r.lease_expires_at_ms), (None, None));
    assert_err(
        fx.store.renew(&lease, LEASE_MS).await,
        &ZaaminError::LeaseLost {
            reason: LeaseLostReason::NotRunning,
        },
        "parked run has no lease",
    );
    fx.advance(4_999).await;
    assert!(fx.claim_max(1, 5).await.is_empty());
    fx.advance(1).await;
    let c = fx.claim_only(id, 1).await;
    assert_eq!(c.reclaim_count, 0);
    let e = fx.entry(id, 0).await;
    assert_eq!(e.state, EntryState::RetryWait);
    assert_eq!(e.retry_at_ms, Some(retry_at));
    assert_eq!(e.failure, Some(failure("flaky", 1)));
    assert_eq!(fx.run(id).await.wait_kind, None);
}

/// The attempt counter of `retry_wait` survives reclaims; a later result replaces the `retry_wait` row.
pub async fn retry_attempt_counter_persists(env: &dyn ContractEnv) {
    let fx = Fx::new(env);
    let (id, lease) = fx.running(json!(1)).await;
    let now = fx.now().await;
    for attempt in 1..=2 {
        let e = NewEntry {
            attempt,
            ..step(0, "s", EntryState::RetryWait, None)
        };
        let out = fx
            .store
            .record_step_retry(&lease, &[], e, failure("flaky", attempt), now + 10, false)
            .await
            .must("inline retry");
        assert_eq!(out, RetryOutcome::Recorded);
        assert_eq!(
            fx.status(id).await,
            RunStatus::Running,
            "inline retry keeps the lease"
        );
    }
    let lease2 = fx.reclaim(id, 2).await;
    let j = fx.store.load_journal(&lease2).await.must("load");
    assert_eq!((j[0].state, j[0].attempt), (EntryState::RetryWait, 2));
    assert_eq!(j[0].failure, Some(failure("flaky", 2)));
    let done = NewEntry {
        attempt: 3,
        ..step(0, "s", EntryState::Completed, Some(json!("ok")))
    };
    fx.store
        .record_step_result(&lease2, &[], done, None)
        .await
        .must("result after retries");
    let e = fx.entry(id, 0).await;
    assert_eq!((e.state, e.attempt), (EntryState::Completed, 3));
    assert_eq!((e.retry_at_ms, e.failure), (None, None));
    // retry_wait after a completed result is a conflict.
    assert_err(
        fx.store
            .record_step_retry(
                &lease2,
                &[],
                step(0, "s", EntryState::RetryWait, None),
                failure("late", 4),
                now,
                false,
            )
            .await,
        &ZaaminError::JournalConflict { seq: 0 },
        "retry after result",
    );
}

/// Locals are committed in the same transaction as the write; a failing write commits none of them.
pub async fn locals_flushed_atomically_with_write(env: &dyn ContractEnv) {
    let fx = Fx::new(env);
    let (id, lease) = fx.running(json!(1)).await;
    let locals = [
        local(0, EntryKind::Now, json!(123)),
        local(1, EntryKind::Random, json!(7)),
    ];
    fx.store
        .record_step_result(
            &lease,
            &locals,
            step(2, "s", EntryState::Completed, Some(json!(1))),
            None,
        )
        .await
        .must("write with locals");
    let j = fx.journal(id).await;
    assert_eq!(j.len(), 3);
    assert!(locals[0].matches(&j[0]) && locals[1].matches(&j[1]));
    // A conflicting local aborts the whole write.
    assert_err(
        fx.store
            .record_step_result(
                &lease,
                &[local(0, EntryKind::Now, json!(999))],
                step(3, "s2", EntryState::Completed, Some(json!(2))),
                None,
            )
            .await,
        &ZaaminError::JournalConflict { seq: 0 },
        "conflicting local",
    );
    assert!(!fx.has_entry(id, 3).await);
    // A write that fails its own check commits no locals.
    assert_err(
        fx.store
            .lock_release(
                &lease,
                &[local(4, EntryKind::NewId, json!("x"))],
                release(5, "never"),
                "never",
            )
            .await,
        &ZaaminError::LockNotHeld,
        "release of a key not held",
    );
    assert!(!fx.has_entry(id, 4).await && !fx.has_entry(id, 5).await);
    // A local at the seq of the operation's own entry is a conflict.
    assert_err(
        fx.store
            .park_timer(
                &lease,
                &[local(6, EntryKind::Now, json!(1))],
                timer(6, "t"),
                i64::MAX,
            )
            .await,
        &ZaaminError::JournalConflict { seq: 6 },
        "local at the entry's seq",
    );
    assert!(!fx.has_entry(id, 6).await);
}

/// A different operation at a recorded seq is a `JournalConflict` for every kind of write.
pub async fn journal_conflict_on_different_entry(env: &dyn ContractEnv) {
    let fx = Fx::new(env);
    let (id, lease) = fx.running(json!(1)).await;
    fx.store
        .record_step_result(
            &lease,
            &[],
            step(0, "a", EntryState::Completed, Some(json!(1))),
            None,
        )
        .await
        .must("step a");
    let conflict = ZaaminError::JournalConflict { seq: 0 };
    assert_err(
        fx.store
            .record_step_result(
                &lease,
                &[],
                step(0, "b", EntryState::Completed, Some(json!(1))),
                None,
            )
            .await,
        &conflict,
        "other step name",
    );
    assert_err(
        fx.store.park_timer(&lease, &[], timer(0, "t"), 0).await,
        &conflict,
        "timer over a step",
    );
    assert_err(
        fx.store
            .commit_entries(&lease, &[local(0, EntryKind::Now, json!(1))])
            .await,
        &conflict,
        "local over a step",
    );
    assert_err(
        fx.store
            .record_step_started(&lease, &[], amo(0, "a", EntryState::Started, None))
            .await,
        &conflict,
        "amo marker over a step",
    );
    assert_eq!(fx.journal(id).await.len(), 1);
}

/// Re-inserting byte-identical rows (retry after an ambiguous commit) is not a conflict.
pub async fn identical_reinsert_idempotent(env: &dyn ContractEnv) {
    let fx = Fx::new(env);
    let (id, lease) = fx.running(json!(1)).await;
    let l = [local(0, EntryKind::Now, json!(5))];
    fx.store.commit_entries(&lease, &l).await.must("first");
    fx.store.commit_entries(&lease, &l).await.must("again");
    let s = step(1, "s", EntryState::Completed, Some(json!(1)));
    fx.store
        .record_step_result(&lease, &l, s.clone(), None)
        .await
        .must("result with an already-committed local");
    fx.store
        .record_step_result(&lease, &l, s, None)
        .await
        .must("identical result again");
    assert_eq!(fx.journal(id).await.len(), 2);
}

/// Journaled `now` / `random` / `new_id` values come back byte-identical after a reclaim.
pub async fn journaled_values_replay_identically(env: &dyn ContractEnv) {
    let fx = Fx::new(env);
    let (id, lease) = fx.running(json!(1)).await;
    let l = [
        local(0, EntryKind::Now, json!(1_767_225_600_123_i64)),
        local(1, EntryKind::Random, json!(u64::MAX)),
        local(
            2,
            EntryKind::NewId,
            json!("0190a8f0-0000-7000-8000-000000000001"),
        ),
    ];
    fx.store.commit_entries(&lease, &l).await.must("commit");
    let lease2 = fx.reclaim(id, 2).await;
    let j = fx.store.load_journal(&lease2).await.must("load");
    assert_eq!(j.len(), 3);
    for (want, got) in l.iter().zip(&j) {
        assert!(want.matches(got), "{want:?} vs {got:?}");
    }
}

/// The at-most-once marker is committed with `started_at_ms`, then the result replaces it.
pub async fn amo_marker_then_result(env: &dyn ContractEnv) {
    let fx = Fx::new(env);
    let (id, lease) = fx.running(json!(1)).await;
    let now = fx.now().await;
    let out = fx
        .store
        .record_step_started(
            &lease,
            &[local(0, EntryKind::Now, json!(now))],
            amo(1, "send", EntryState::Started, None),
        )
        .await
        .must("marker");
    assert_eq!(out, StartOutcome::Started);
    let e = fx.entry(id, 1).await;
    assert_eq!((e.state, e.started_at_ms), (EntryState::Started, Some(now)));
    assert!(fx.has_entry(id, 0).await, "locals flushed with the marker");
    fx.advance(10).await;
    fx.store
        .record_step_result(
            &lease,
            &[],
            amo(1, "send", EntryState::Completed, Some(json!("sent"))),
            None,
        )
        .await
        .must("result");
    let e = fx.entry(id, 1).await;
    assert_eq!(e.state, EntryState::Completed);
    assert_eq!(e.output, Some(json!("sent")));
    assert_eq!(e.started_at_ms, Some(now));
    // No marker → no at-most-once result.
    assert_err(
        fx.store
            .record_step_result(
                &lease,
                &[],
                amo(2, "other", EntryState::Completed, Some(json!(1))),
                None,
            )
            .await,
        &ZaaminError::JournalConflict { seq: 2 },
        "result without marker",
    );
}

/// A marker without result survives a reclaim and becomes `indeterminate` (never `started` twice).
pub async fn amo_marker_without_result_becomes_indeterminate(env: &dyn ContractEnv) {
    let fx = Fx::new(env);
    let (id, lease) = fx.running(json!(1)).await;
    let marker = amo(0, "pay", EntryState::Started, None);
    fx.store
        .record_step_started(&lease, &[], marker.clone())
        .await
        .must("marker");
    let lease2 = fx.reclaim(id, 2).await;
    let j = fx.store.load_journal(&lease2).await.must("load");
    assert_eq!(j[0].state, EntryState::Started);
    fx.store
        .mark_indeterminate(&lease2, &[], 0)
        .await
        .must("indeterminate");
    assert_eq!(fx.entry(id, 0).await.state, EntryState::Indeterminate);
    assert_err(
        fx.store.record_step_started(&lease2, &[], marker).await,
        &ZaaminError::JournalConflict { seq: 0 },
        "second marker",
    );
    assert_err(
        fx.store.mark_indeterminate(&lease2, &[], 0).await,
        &ZaaminError::JournalConflict { seq: 0 },
        "indeterminate twice",
    );
    assert_err(
        fx.store.mark_indeterminate(&lease2, &[], 5).await,
        &ZaaminError::JournalConflict { seq: 5 },
        "no marker at seq",
    );
    assert_err(
        fx.store
            .record_step_result(
                &lease2,
                &[],
                amo(0, "pay", EntryState::Completed, Some(json!(1))),
                None,
            )
            .await,
        &ZaaminError::JournalConflict { seq: 0 },
        "result after indeterminate",
    );
}

/// Only the call that inserts the start marker may invoke the closure: a second identical start, by the same
/// lease or after a reclaim with the marker still `started`, answers `AlreadyStarted`, changes nothing, and the
/// entry is reconciled to `indeterminate` (codex M1 review Part 1 #3, G3).
pub async fn amo_second_start_never_invokes(env: &dyn ContractEnv) {
    let fx = Fx::new(env);
    let (id, lease) = fx.running(json!(1)).await;
    let marker = amo(1, "pay", EntryState::Started, None);
    let l = [local(0, EntryKind::Now, json!(7))];
    let start = |lease| fx.store.record_step_started(lease, &l, marker.clone());
    assert_eq!(start(&lease).await.must("marker"), StartOutcome::Started);
    let written = fx.journal(id).await;
    fx.advance(10).await;
    assert_eq!(
        start(&lease).await.must("again"),
        StartOutcome::AlreadyStarted
    );
    assert_eq!(fx.journal(id).await, written);
    let lease2 = fx.reclaim(id, 2).await;
    assert_eq!(
        start(&lease2).await.must("reclaimed"),
        StartOutcome::AlreadyStarted
    );
    assert_eq!(fx.journal(id).await, written, "the marker is unchanged");
    fx.store
        .mark_indeterminate(&lease2, &[], 1)
        .await
        .must("reconcile");
    assert_eq!(fx.entry(id, 1).await.state, EntryState::Indeterminate);
}

/// Repeating a `failed` result with another failure is a conflict, not an idempotent retry (agy M1 review Part 1
/// #5b).
pub async fn step_failure_retry_must_match(env: &dyn ContractEnv) {
    let fx = Fx::new(env);
    let (id, lease) = fx.running(json!(1)).await;
    let failure = |code: &str| {
        Some(StepFailure {
            code: code.to_owned(),
            message: "m".to_owned(),
            attempts: 1,
        })
    };
    let failed = || step(0, "s", EntryState::Failed, None);
    let record = |f| fx.store.record_step_result(&lease, &[], failed(), f);
    record(failure("first")).await.must("failed");
    record(failure("first")).await.must("identical retry");
    assert_err(
        record(failure("second")).await,
        &ZaaminError::JournalConflict { seq: 0 },
        "another failure",
    );
    assert_eq!(fx.entry(id, 0).await.failure, failure("first"));
}

/// The marker is written only under a valid lease.
pub async fn amo_marker_requires_valid_lease(env: &dyn ContractEnv) {
    let fx = Fx::new(env);
    let (id, old) = fx.running(json!(1)).await;
    let marker = amo(0, "pay", EntryState::Started, None);
    let current = fx.reclaim(id, 2).await;
    assert_err(
        fx.store
            .record_step_started(&old, &[], marker.clone())
            .await,
        &ZaaminError::LeaseLost {
            reason: LeaseLostReason::EpochMismatch,
        },
        "stale epoch",
    );
    assert!(!fx.has_entry(id, 0).await);
    fx.advance(LEASE_MS).await;
    assert_err(
        fx.store.record_step_started(&current, &[], marker).await,
        &ZaaminError::LeaseLost {
            reason: LeaseLostReason::Expired,
        },
        "expired lease",
    );
    assert!(!fx.has_entry(id, 0).await);
}

/// A `started` marker becomes `indeterminate` when the run is finalized (cancel, fail or complete).
pub async fn amo_started_marked_indeterminate_on_cancel(env: &dyn ContractEnv) {
    let fx = Fx::new(env);
    let (id, lease) = fx.running(json!(1)).await;
    fx.store
        .record_step_started(&lease, &[], amo(0, "pay", EntryState::Started, None))
        .await
        .must("marker");
    fx.store.cancel_run(&id, "stop").await.must("cancel");
    fx.store
        .finish_cancelled(&lease, &[])
        .await
        .must("finish cancelled");
    assert_eq!(fx.status(id).await, RunStatus::Cancelled);
    assert_eq!(fx.entry(id, 0).await.state, EntryState::Indeterminate);
    // Same on fail.
    let (id2, lease2) = fx.running(json!(2)).await;
    fx.store
        .record_step_started(&lease2, &[], amo(0, "pay", EntryState::Started, None))
        .await
        .must("marker 2");
    fx.store
        .fail(
            &lease2,
            &[],
            crate::workflow::RunFailure {
                code: "reclaim_limit".to_owned(),
                message: String::new(),
            },
        )
        .await
        .must("fail");
    assert_eq!(fx.entry(id2, 0).await.state, EntryState::Indeterminate);
}
