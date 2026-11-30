//! `PgJournal` over a real database: every `JournalStore` method, the fence, the cancellation fence, locks,
//! promises, children and maintenance (spec 01 §8, §10). The full `assert_journal_contract!` suite runs from
//! `contract.rs`; these tests pin the PostgreSQL-specific behaviour and keep the adapter covered on their own.

use serde_json::json;
use zaamin_core::{
    AwaitOutcome, BlockReason, CancelOutcome, DeterminismViolation, EnqueueOutcome, EnqueueRequest,
    EntryKind, EntryState, JournalStore, LeaseLostReason, LockOutcome, ParentLink,
    PromiseSettlement, PromiseState, Rejection, ResolveOutcome, RetryOutcome, RunFailure,
    RunFilter, RunId, RunStatus, StartOutcome, StepFailure, TimerOutcome, WaitKind, WorkerInfo,
    WorkflowKey, ZaaminError, child_idempotency_key,
};

use super::env::{
    LEASE_MS, PgEnv, START_MS, acquire, amo, entry, local, promise, registered, release, req, step,
    timer, wf, worker,
};

/// Runs `$body` with a fresh [`PgEnv`] named `$env`, then drops the database.
macro_rules! pg_test {
    ($(#[$m:meta])* $name:ident, |$env:ident| $body:block) => {
        $(#[$m])*
        #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
        async fn $name() {
            let Some($env) = PgEnv::new().await else { return };
            $body
            $env.teardown().await;
        }
    };
}
pub(crate) use pg_test;

fn failure(code: &str, attempts: u32) -> StepFailure {
    StepFailure {
        code: code.to_owned(),
        message: format!("{code} message"),
        attempts,
    }
}

fn lost(r: LeaseLostReason) -> ZaaminError {
    ZaaminError::LeaseLost { reason: r }
}

pg_test!(enqueue_identity_rules, |env| {
    let s = env.store.as_ref();
    let a = env.start(json!({"x": 1})).await;
    let r = env.run(a).await;
    assert_eq!(
        (r.status, r.next_wake_at_ms, r.created_at_ms),
        (RunStatus::Queued, Some(START_MS), START_MS)
    );
    // Idempotency key: same input → Existing, different → conflict.
    let mut k = req(json!(1));
    k.idempotency_key = Some("key-1".into());
    let first = s.enqueue(k.clone()).await.unwrap();
    assert!(matches!(first, EnqueueOutcome::Created(_)));
    assert_eq!(
        s.enqueue(k.clone()).await.unwrap(),
        EnqueueOutcome::Existing {
            run_id: first.run_id(),
            status: RunStatus::Queued
        }
    );
    let mut k2 = k.clone();
    k2.input = json!(2);
    assert_eq!(
        s.enqueue(k2).await,
        Err(ZaaminError::IdempotencyConflict {
            existing: first.run_id()
        })
    );
    // Caller-chosen id.
    let id = RunId(uuid::Uuid::from_u128(0xC0FFEE));
    let mut c = req(json!("c"));
    c.run_id = Some(id);
    assert_eq!(
        s.enqueue(c.clone()).await.unwrap(),
        EnqueueOutcome::Created(id)
    );
    assert!(matches!(
        s.enqueue(c.clone()).await.unwrap(),
        EnqueueOutcome::Existing { run_id, .. } if run_id == id
    ));
    let mut other_name = c.clone();
    other_name.workflow = WorkflowKey::new("it.other", 1).unwrap();
    assert_eq!(
        s.enqueue(other_name).await,
        Err(ZaaminError::IdempotencyConflict { existing: id })
    );
    // Caller id plus a key naming another run.
    let mut both = c.clone();
    both.idempotency_key = Some("key-1".into());
    assert_eq!(
        s.enqueue(both).await,
        Err(ZaaminError::IdempotencyConflict { existing: id })
    );
    // A new caller id with a key already used by another run.
    let mut used = k.clone();
    used.run_id = Some(RunId(uuid::Uuid::from_u128(0xBEEF)));
    assert_eq!(
        s.enqueue(used).await,
        Err(ZaaminError::IdempotencyConflict {
            existing: first.run_id()
        })
    );
    // Nil id, oversize payload, not_before.
    let mut nil = req(json!(1));
    nil.run_id = Some(RunId(uuid::Uuid::nil()));
    assert_eq!(s.enqueue(nil).await, Err(ZaaminError::InvalidRunId));
    let big = req(json!("x".repeat(1_048_577)));
    assert!(matches!(
        s.enqueue(big).await,
        Err(ZaaminError::PayloadTooLarge { .. })
    ));
    let mut later = req(json!("later"));
    later.not_before_ms = Some(START_MS + 10_000);
    let later = s.enqueue(later).await.unwrap().run_id();
    assert_eq!(
        env.run(later).await.next_wake_at_ms,
        Some(START_MS + 10_000)
    );
    let claimed = s
        .claim(&worker(1), &registered(), 100, LEASE_MS)
        .await
        .unwrap();
    assert!(claimed.iter().all(|c| c.lease.run_id != later));
    assert_eq!(claimed.len(), 3);
    // list_runs filters and order.
    let all = s.list_runs(&RunFilter::default()).await.unwrap();
    assert_eq!(all.len(), 4);
    let queued = s
        .list_runs(&RunFilter {
            statuses: vec![RunStatus::Queued],
            ..RunFilter::default()
        })
        .await
        .unwrap();
    assert_eq!(queued.iter().map(|r| r.run_id).collect::<Vec<_>>(), [later]);
    let limited = s
        .list_runs(&RunFilter {
            workflow_name: Some("it.w".into()),
            limit: Some(2),
            ..RunFilter::default()
        })
        .await
        .unwrap();
    assert_eq!(limited.len(), 2);
    assert!(
        s.get_run(&RunId(uuid::Uuid::from_u128(7)))
            .await
            .unwrap()
            .is_none()
    );
});

pg_test!(enqueue_caller_run_id_concurrent_one_row, |env| {
    let id = RunId(uuid::Uuid::from_u128(0xABCD));
    let mut tasks = Vec::new();
    for _ in 0..8 {
        let s = env.store.clone();
        let mut r = req(json!({"same": true}));
        r.run_id = Some(id);
        tasks.push(tokio::spawn(async move { s.enqueue(r).await }));
    }
    let mut created = 0;
    for t in tasks {
        match t.await.unwrap().unwrap() {
            EnqueueOutcome::Created(c) => {
                assert_eq!(c, id);
                created += 1;
            }
            EnqueueOutcome::Existing { run_id, .. } => assert_eq!(run_id, id),
        }
    }
    assert_eq!(created, 1);
    assert_eq!(
        env.store
            .list_runs(&RunFilter::default())
            .await
            .unwrap()
            .len(),
        1
    );
});

pg_test!(claim_lease_and_fence, |env| {
    let s = env.store.as_ref();
    let id = env.start(json!(1)).await;
    // Unregistered keys are not claimed.
    let other = [WorkflowKey::new("it.other", 1).unwrap()];
    assert!(
        s.claim(&worker(1), &other, 5, LEASE_MS)
            .await
            .unwrap()
            .is_empty()
    );
    assert!(
        s.claim(&worker(1), &registered(), 0, LEASE_MS)
            .await
            .unwrap()
            .is_empty()
    );
    let c = env.claim(id, 1).await;
    assert_eq!((c.lease.epoch, c.claim_count, c.reclaim_count), (1, 1, 0));
    assert_eq!(
        (c.db_now_ms, c.lease_expires_at_ms),
        (START_MS, START_MS + 30_000)
    );
    assert!(!c.cancel_requested);
    assert_eq!(c.labels, json!({}));
    let r = env.run(id).await;
    assert_eq!(
        (r.status, r.next_wake_at_ms, r.started_at_ms),
        (RunStatus::Running, Some(START_MS + 30_000), Some(START_MS))
    );
    // Not due again while the lease is valid.
    assert!(
        s.claim(&worker(2), &registered(), 5, LEASE_MS)
            .await
            .unwrap()
            .is_empty()
    );
    env.advance(1_000).await;
    let rn = s.renew(&c.lease, 5_000).await.unwrap();
    assert_eq!(
        (rn.lease_expires_at_ms, rn.cancel_requested),
        (START_MS + 6_000, false)
    );
    // Expired lease → reclaim by another worker; the old lease is fenced off.
    env.advance(5_001).await;
    assert_eq!(
        s.renew(&c.lease, 5_000).await,
        Err(lost(LeaseLostReason::Expired))
    );
    assert_eq!(
        s.commit_entries(&c.lease, &[local(0, 1)]).await,
        Err(lost(LeaseLostReason::Expired))
    );
    let c2 = env.claim(id, 2).await;
    assert_eq!(
        (c2.lease.epoch, c2.claim_count, c2.reclaim_count),
        (2, 2, 1)
    );
    assert_eq!(
        s.commit_entries(&c.lease, &[local(0, 1)]).await,
        Err(lost(LeaseLostReason::EpochMismatch))
    );
    assert_eq!(
        s.load_journal(&c.lease).await,
        Err(lost(LeaseLostReason::EpochMismatch))
    );
    assert_eq!(
        s.renew(&c.lease, 5_000).await,
        Err(lost(LeaseLostReason::EpochMismatch))
    );
    // Same worker id with an old epoch.
    let mut old = c2.lease.clone();
    old.epoch = 1;
    assert_eq!(
        s.release_lease(&old).await,
        Err(lost(LeaseLostReason::EpochMismatch))
    );
    assert!(s.load_journal_unfenced(&id).await.unwrap().is_empty());
    // Graceful release → queued, due now.
    s.release_lease(&c2.lease).await.unwrap();
    let r = env.run(id).await;
    assert_eq!((r.status, r.lease_worker_id), (RunStatus::Queued, None));
    assert_eq!(
        s.renew(&c2.lease, 5_000).await,
        Err(lost(LeaseLostReason::NotRunning))
    );
    // expire_worker_leases makes a running run claimable without an epoch change.
    let c3 = env.claim(id, 3).await;
    assert_eq!(s.expire_worker_leases(&[worker(3)]).await.unwrap(), 1);
    assert_eq!(s.expire_worker_leases(&[]).await.unwrap(), 0);
    assert_eq!(env.run(id).await.lease_epoch, c3.lease.epoch);
    let c4 = env.claim(id, 4).await;
    assert_eq!(c4.lease.epoch, c3.lease.epoch + 1);
    assert_eq!(
        s.renew(&c4.lease, u64::MAX).await,
        Err(ZaaminError::InvalidConfig { field: "lease_ms" })
    );
    assert_eq!(
        s.renew(
            &zaamin_core::LeaseToken {
                run_id: RunId(uuid::Uuid::from_u128(99)),
                worker_id: worker(1),
                epoch: 1,
                incarnation: 1,
            },
            1
        )
        .await,
        Err(lost(LeaseLostReason::NotRunning))
    );
});

pg_test!(claim_order_and_disjoint_concurrent_claims, |env| {
    let s = env.store.clone();
    let mut low = req(json!("low"));
    low.priority = 0;
    let low = s.enqueue(low).await.unwrap().run_id();
    env.advance(10).await;
    let mut ids = Vec::new();
    for i in 0..20 {
        let mut r = req(json!(i));
        r.priority = 5;
        ids.push(s.enqueue(r).await.unwrap().run_id());
    }
    let first = s
        .claim(&worker(1), &registered(), 3, LEASE_MS)
        .await
        .unwrap();
    assert_eq!(
        first.iter().map(|c| c.lease.run_id).collect::<Vec<_>>(),
        ids[..3]
    );
    // Concurrent claimers never get the same run.
    let mut tasks = Vec::new();
    for w in 0..6 {
        let s = s.clone();
        tasks.push(tokio::spawn(async move {
            s.claim(&worker(10 + w), &registered(), 4, LEASE_MS)
                .await
                .unwrap()
        }));
    }
    let mut seen = std::collections::BTreeSet::new();
    for t in tasks {
        for c in t.await.unwrap() {
            assert!(seen.insert(c.lease.run_id), "claimed twice");
        }
    }
    assert_eq!(seen.len(), 18);
    assert!(seen.contains(&low));
});

pg_test!(steps_results_retries_and_conflicts, |env| {
    let s = env.store.as_ref();
    let (id, lease) = env.running(json!(1)).await;
    // Locals flushed with the step result.
    let l = [local(0, 7)];
    let done = step(1, "s", EntryState::Completed, Some(json!(42)));
    s.record_step_result(&lease, &l, done.clone(), None)
        .await
        .unwrap();
    s.record_step_result(&lease, &l, done.clone(), None)
        .await
        .unwrap();
    assert_eq!(
        s.record_step_result(
            &lease,
            &[],
            step(1, "s", EntryState::Completed, Some(json!(43))),
            None
        )
        .await,
        Err(ZaaminError::JournalConflict { seq: 1 })
    );
    // A failing write rolls back its locals.
    assert_eq!(
        s.record_step_result(
            &lease,
            &[local(2, 9)],
            step(1, "x", EntryState::Completed, None),
            None
        )
        .await,
        Err(ZaaminError::JournalConflict { seq: 1 })
    );
    let j = s.load_journal(&lease).await.unwrap();
    assert_eq!(j.len(), 2);
    assert_eq!(
        (j[0].kind, j[0].output.clone()),
        (EntryKind::Now, Some(json!(7)))
    );
    assert_eq!(
        (j[1].output.clone(), j[1].lease_epoch),
        (Some(json!(42)), 1)
    );
    // Terminal failure with its failure stored.
    let f = failure("bad", 3);
    let failed = zaamin_core::NewEntry {
        attempt: 3,
        ..step(2, "f", EntryState::Failed, None)
    };
    s.record_step_result(&lease, &[], failed, Some(f.clone()))
        .await
        .unwrap();
    // Retry without park keeps the lease; with park the run waits until retry_at.
    let rw = zaamin_core::NewEntry {
        attempt: 1,
        ..step(3, "r", EntryState::RetryWait, None)
    };
    let at = START_MS + 5_000;
    assert_eq!(
        s.record_step_retry(&lease, &[], rw.clone(), failure("flaky", 1), at, false)
            .await
            .unwrap(),
        RetryOutcome::Recorded
    );
    let rw2 = zaamin_core::NewEntry {
        attempt: 2,
        ..step(3, "r", EntryState::RetryWait, None)
    };
    assert_eq!(
        s.record_step_retry(&lease, &[], rw2, failure("flaky", 2), at, true)
            .await
            .unwrap(),
        RetryOutcome::Parked
    );
    let r = env.run(id).await;
    assert_eq!(
        (r.status, r.wait_kind, r.next_wake_at_ms),
        (RunStatus::Waiting, Some(WaitKind::Retry), Some(at))
    );
    assert!(
        s.claim(&worker(2), &registered(), 5, LEASE_MS)
            .await
            .unwrap()
            .is_empty()
    );
    env.advance(5_000).await;
    let lease2 = env.claim(id, 2).await.lease;
    let j = s.load_journal(&lease2).await.unwrap();
    assert_eq!(
        (j[2].state, j[2].failure.clone()),
        (EntryState::Failed, Some(f))
    );
    assert_eq!(
        (j[3].state, j[3].attempt, j[3].retry_at_ms),
        (EntryState::RetryWait, 2, Some(at))
    );
    // retry_wait → completed clears retry fields.
    s.record_step_result(
        &lease2,
        &[],
        step(3, "r", EntryState::Completed, Some(json!("ok"))),
        None,
    )
    .await
    .unwrap();
    let e = &s.load_journal(&lease2).await.unwrap()[3];
    assert_eq!(
        (e.state, e.retry_at_ms, e.failure.clone()),
        (EntryState::Completed, None, None)
    );
    // Another operation at a recorded seq is a conflict; an entry the method cannot write is
    // `InvalidEntryTransition`, as in `MemJournal`.
    assert_eq!(
        s.park_timer(&lease2, &[], timer(1, "t"), 0).await,
        Err(ZaaminError::JournalConflict { seq: 1 })
    );
    assert_eq!(
        s.commit_entries(&lease2, &[local(1, 1)]).await,
        Err(ZaaminError::JournalConflict { seq: 1 })
    );
    assert_eq!(
        s.record_step_result(
            &lease2,
            &[],
            step(9, "s", EntryState::RetryWait, None),
            None
        )
        .await,
        Err(ZaaminError::InvalidEntryTransition)
    );
});

pg_test!(at_most_once_markers, |env| {
    let s = env.store.as_ref();
    let (id, lease) = env.running(json!(1)).await;
    let marker = amo(0, "pay", EntryState::Started, None);
    assert_eq!(
        s.record_step_started(&lease, &[], marker.clone())
            .await
            .unwrap(),
        StartOutcome::Started
    );
    let e = &s.load_journal(&lease).await.unwrap()[0];
    assert_eq!(
        (e.state, e.started_at_ms),
        (EntryState::Started, Some(START_MS))
    );
    s.record_step_result(
        &lease,
        &[],
        amo(0, "pay", EntryState::Completed, Some(json!("sent"))),
        None,
    )
    .await
    .unwrap();
    assert_eq!(
        s.mark_indeterminate(&lease, &[], 0).await,
        Err(ZaaminError::JournalConflict { seq: 0 })
    );
    // A second marker that is never completed becomes indeterminate on replay.
    s.record_step_started(&lease, &[], amo(1, "pay2", EntryState::Started, None))
        .await
        .unwrap();
    let lease2 = env.reclaim(id, 2).await;
    s.mark_indeterminate(&lease2, &[], 1).await.unwrap();
    assert_eq!(
        s.mark_indeterminate(&lease2, &[], 1).await,
        Err(ZaaminError::JournalConflict { seq: 1 })
    );
    assert_eq!(
        s.mark_indeterminate(&lease2, &[], 7).await,
        Err(ZaaminError::JournalConflict { seq: 7 })
    );
    assert_eq!(
        s.record_step_result(
            &lease2,
            &[],
            amo(1, "pay2", EntryState::Completed, None),
            None
        )
        .await,
        Err(ZaaminError::JournalConflict { seq: 1 })
    );
    assert_eq!(
        s.record_step_result(
            &lease2,
            &[],
            amo(5, "never", EntryState::Completed, None),
            None
        )
        .await,
        Err(ZaaminError::JournalConflict { seq: 5 })
    );
    // A third marker left open is marked indeterminate by finalize.
    s.record_step_started(&lease2, &[], amo(2, "pay3", EntryState::Started, None))
        .await
        .unwrap();
    // Cancel request: no marker, only the locals.
    assert_eq!(
        s.cancel_run(&id, "stop").await.unwrap(),
        CancelOutcome::Requested
    );
    assert_eq!(
        s.record_step_started(
            &lease2,
            &[local(3, 1)],
            amo(4, "x", EntryState::Started, None)
        )
        .await
        .unwrap(),
        StartOutcome::Cancelled
    );
    let j = s.load_journal(&lease2).await.unwrap();
    assert_eq!(j.len(), 4);
    assert_eq!(j[3].kind, EntryKind::Now);
    s.finish_cancelled(&lease2, &[]).await.unwrap();
    let j = s.load_journal_unfenced(&id).await.unwrap();
    assert_eq!(j[2].state, EntryState::Indeterminate);
    assert_eq!(env.status(id).await, RunStatus::Cancelled);
});

pg_test!(promises_resolve_await_and_deadlines, |env| {
    let s = env.store.as_ref();
    // Resolve before create.
    let a = env.start(json!("a")).await;
    assert_eq!(
        s.resolve_promise(&a, "p", json!({"ok": true}), "tester")
            .await
            .unwrap(),
        ResolveOutcome::Settled
    );
    let p = s.get_promise(&a, "p").await.unwrap().unwrap();
    assert_eq!(
        (
            p.state,
            p.created_by_run,
            p.settled_by.as_deref(),
            p.settled_at_ms
        ),
        (
            PromiseState::Resolved,
            false,
            Some("tester"),
            Some(START_MS)
        )
    );
    assert_eq!(env.status(a).await, RunStatus::Queued);
    let la = env.claim(a, 1).await.lease;
    let want = PromiseSettlement::Resolved(json!({"ok": true}));
    assert_eq!(
        s.promise_create(&la, &[], promise(0, EntryKind::PromiseCreate, "p"), None)
            .await
            .unwrap()
            .settlement,
        Some(want.clone())
    );
    assert!(
        s.get_promise(&a, "p")
            .await
            .unwrap()
            .unwrap()
            .created_by_run
    );
    assert_eq!(
        s.promise_create(&la, &[], promise(0, EntryKind::PromiseCreate, "p"), None)
            .await
            .unwrap()
            .settlement,
        Some(want.clone()),
        "replayed create returns the journaled value"
    );
    assert_eq!(
        s.promise_await(&la, &[], promise(1, EntryKind::PromiseAwait, "p"), None)
            .await
            .unwrap(),
        AwaitOutcome::Settled(want.clone())
    );
    let e = &s.load_journal(&la).await.unwrap()[1];
    assert_eq!(
        (e.state, e.output.clone()),
        (
            EntryState::Completed,
            Some(serde_json::to_value(&want).unwrap())
        )
    );
    // Duplicate / conflict.
    assert_eq!(
        s.resolve_promise(&a, "p", json!({"ok": true}), "x")
            .await
            .unwrap(),
        ResolveOutcome::Duplicate
    );
    assert_eq!(
        s.resolve_promise(&a, "p", json!({"ok": false}), "x")
            .await
            .unwrap(),
        ResolveOutcome::Conflict(want.clone())
    );
    let rej = Rejection {
        code: "denied".into(),
        message: "no".into(),
    };
    assert_eq!(
        s.reject_promise(&a, "p", rej.clone(), "x").await.unwrap(),
        ResolveOutcome::Conflict(want)
    );
    // Await parks with the shrunk deadline; resolve while parked wakes.
    s.promise_create(
        &la,
        &[],
        promise(2, EntryKind::PromiseCreate, "q"),
        Some(START_MS + 9_000),
    )
    .await
    .unwrap();
    assert_eq!(
        s.promise_await(
            &la,
            &[local(3, 5)],
            promise(4, EntryKind::PromiseAwait, "q"),
            Some(START_MS + 20_000)
        )
        .await
        .unwrap(),
        AwaitOutcome::Parked
    );
    let r = env.run(a).await;
    assert_eq!(
        (
            r.status,
            r.wait_kind,
            r.wait_ref.as_deref(),
            r.next_wake_at_ms
        ),
        (
            RunStatus::Waiting,
            Some(WaitKind::Promise),
            Some("q"),
            Some(START_MS + 9_000)
        )
    );
    assert_eq!(
        s.reject_promise(&a, "q", rej.clone(), "owner")
            .await
            .unwrap(),
        ResolveOutcome::Settled
    );
    let r = env.run(a).await;
    assert_eq!(
        (r.status, r.next_wake_at_ms),
        (RunStatus::Queued, Some(START_MS))
    );
    let la2 = env.claim(a, 2).await.lease;
    assert_eq!(
        s.promise_await(
            &la2,
            &[],
            promise(4, EntryKind::PromiseAwait, "q"),
            Some(START_MS + 20_000)
        )
        .await
        .unwrap(),
        AwaitOutcome::Settled(PromiseSettlement::Rejected(rej.clone()))
    );
    assert_eq!(
        s.reject_promise(&a, "q", rej, "again").await.unwrap(),
        ResolveOutcome::Duplicate
    );
    // Resolve while running does not requeue.
    s.resolve_promise(&a, "early", json!(1), "t").await.unwrap();
    assert_eq!(env.status(a).await, RunStatus::Running);
    // Peek never parks and never creates.
    assert_eq!(
        s.promise_peek(&la2, &[], promise(5, EntryKind::PromisePeek, "none"))
            .await
            .unwrap(),
        None
    );
    assert!(s.get_promise(&a, "none").await.unwrap().is_none());
    assert_eq!(
        s.promise_peek(&la2, &[], promise(6, EntryKind::PromisePeek, "early"))
            .await
            .unwrap(),
        Some(PromiseSettlement::Resolved(json!(1)))
    );
    // Deadline passed at await → timed out; resolver then gets Conflict(TimedOut).
    s.promise_create(
        &la2,
        &[],
        promise(7, EntryKind::PromiseCreate, "d"),
        Some(START_MS + 100),
    )
    .await
    .unwrap();
    env.advance(100).await;
    assert_eq!(
        s.resolve_promise(&a, "d", json!(1), "late").await.unwrap(),
        ResolveOutcome::Conflict(PromiseSettlement::TimedOut)
    );
    let d = s.get_promise(&a, "d").await.unwrap().unwrap();
    assert_eq!(
        (d.state, d.settled_by.as_deref()),
        (PromiseState::TimedOut, Some("zaamin:deadline"))
    );
    assert_eq!(
        s.promise_await(
            &la2,
            &[],
            promise(8, EntryKind::PromiseAwait, "e"),
            Some(START_MS)
        )
        .await
        .unwrap(),
        AwaitOutcome::Settled(PromiseSettlement::TimedOut)
    );
    // Validation and missing runs.
    let ghost = RunId(uuid::Uuid::from_u128(404));
    assert_eq!(
        s.resolve_promise(&ghost, "p", json!(1), "t").await,
        Err(ZaaminError::RunNotFound { run_id: ghost })
    );
    assert!(s.resolve_promise(&a, "", json!(1), "t").await.is_err());
    assert!(
        s.reject_promise(
            &a,
            "p",
            Rejection {
                code: "Bad".into(),
                message: String::new()
            },
            "t"
        )
        .await
        .is_err()
    );
    // Terminal run: pending promises cancelled, resolves refused.
    s.promise_create(
        &la2,
        &[],
        promise(9, EntryKind::PromiseCreate, "pending"),
        None,
    )
    .await
    .unwrap();
    s.complete(&la2, &[], json!("done")).await.unwrap();
    let pend = s.get_promise(&a, "pending").await.unwrap().unwrap();
    assert_eq!(
        (pend.state, pend.settled_by.as_deref()),
        (PromiseState::Cancelled, Some("zaamin:terminal"))
    );
    assert_eq!(
        s.resolve_promise(&a, "fresh", json!(1), "t").await,
        Err(ZaaminError::RunTerminal { run_id: a })
    );
    assert_eq!(
        s.resolve_promise(&a, "pending", json!(1), "t")
            .await
            .unwrap(),
        ResolveOutcome::Conflict(PromiseSettlement::Cancelled)
    );
});

pg_test!(deadline_sweep_times_out_and_wakes, |env| {
    let s = env.store.as_ref();
    let (id, lease) = env.running(json!(1)).await;
    assert_eq!(
        s.promise_await(
            &lease,
            &[],
            promise(0, EntryKind::PromiseAwait, "p"),
            Some(START_MS + 50)
        )
        .await
        .unwrap(),
        AwaitOutcome::Parked
    );
    assert_eq!(s.sweep_expired_promises(10).await.unwrap(), 0);
    assert_eq!(s.next_due_at(None).await.unwrap(), Some(START_MS + 50));
    env.advance(50).await;
    assert_eq!(s.sweep_expired_promises(10).await.unwrap(), 1);
    assert_eq!(s.sweep_expired_promises(10).await.unwrap(), 0);
    let r = env.run(id).await;
    assert_eq!(
        (r.status, r.next_wake_at_ms),
        (RunStatus::Queued, Some(START_MS + 50))
    );
    let lease2 = env.claim(id, 2).await.lease;
    assert_eq!(
        s.promise_await(
            &lease2,
            &[],
            promise(0, EntryKind::PromiseAwait, "p"),
            Some(START_MS + 50)
        )
        .await
        .unwrap(),
        AwaitOutcome::Settled(PromiseSettlement::TimedOut)
    );
    assert_eq!(s.store_now_ms().await.unwrap(), START_MS + 50);
});

pg_test!(timers_journaled_once, |env| {
    let s = env.store.as_ref();
    let (id, lease) = env.running(json!(1)).await;
    let wake = START_MS + 1_000;
    assert_eq!(
        s.park_timer(&lease, &[local(0, 1)], timer(1, "t"), wake)
            .await
            .unwrap(),
        TimerOutcome::Parked
    );
    let r = env.run(id).await;
    assert_eq!(
        (r.status, r.wait_kind, r.next_wake_at_ms, r.lease_worker_id),
        (RunStatus::Waiting, Some(WaitKind::Timer), Some(wake), None)
    );
    env.advance(999).await;
    assert!(
        s.claim(&worker(2), &registered(), 5, LEASE_MS)
            .await
            .unwrap()
            .is_empty()
    );
    env.advance(1).await;
    let lease2 = env.claim(id, 2).await.lease;
    // Replay passes another wake time; the journaled one wins (G7).
    assert_eq!(
        s.park_timer(&lease2, &[], timer(1, "t"), wake + 50_000)
            .await
            .unwrap(),
        TimerOutcome::Elapsed
    );
    let e = &s.load_journal(&lease2).await.unwrap()[1];
    assert_eq!((e.state, e.wake_at_ms), (EntryState::Fired, Some(wake)));
    assert_eq!(
        s.park_timer(&lease2, &[], timer(1, "t"), 0).await.unwrap(),
        TimerOutcome::Elapsed
    );
    assert_eq!(
        s.park_timer(&lease2, &[], timer(2, "now"), START_MS)
            .await
            .unwrap(),
        TimerOutcome::Elapsed
    );
    // Sleeping with a lock held.
    assert_eq!(
        s.lock_acquire(&lease2, &[], acquire(3, "k"), "k")
            .await
            .unwrap(),
        LockOutcome::Granted
    );
    assert_eq!(
        s.park_timer(&lease2, &[], timer(4, "t2"), wake + 1).await,
        Err(ZaaminError::LockHeldAcrossSuspend)
    );
    assert_eq!(
        s.promise_await(&lease2, &[], promise(4, EntryKind::PromiseAwait, "p"), None)
            .await,
        Err(ZaaminError::LockHeldAcrossSuspend)
    );
    assert_eq!(s.load_journal(&lease2).await.unwrap().len(), 4);
});

pg_test!(locks_fifo_handoff_and_release_on_terminal, |env| {
    let s = env.store.as_ref();
    let (a, la) = env.running(json!("a")).await;
    let (b, lb) = env.running(json!("b")).await;
    let (c, lc) = env.running(json!("c")).await;
    let (d, ld) = env.running(json!("d")).await;
    assert_eq!(
        s.lock_acquire(&la, &[], acquire(0, "k"), "k")
            .await
            .unwrap(),
        LockOutcome::Granted
    );
    assert_eq!(
        s.lock_acquire(&la, &[], acquire(1, "k"), "k").await,
        Err(ZaaminError::LockReentry)
    );
    for (l, _) in [(&lb, b), (&lc, c), (&ld, d)] {
        assert_eq!(
            s.lock_acquire(l, &[], acquire(0, "k"), "k").await.unwrap(),
            LockOutcome::Parked
        );
    }
    let r = env.run(b).await;
    assert_eq!(
        (
            r.status,
            r.wait_kind,
            r.wait_ref.as_deref(),
            r.next_wake_at_ms
        ),
        (RunStatus::Waiting, Some(WaitKind::Lock), Some("k"), None)
    );
    assert_eq!(
        s.lock_release(&lb, &[], release(1, "k"), "k").await,
        Err(lost(LeaseLostReason::NotRunning))
    );
    // Release by A hands off to B (requeued, due now).
    s.lock_release(&la, &[], release(1, "k"), "k")
        .await
        .unwrap();
    s.lock_release(&la, &[], release(1, "k"), "k")
        .await
        .unwrap();
    assert_eq!(
        s.lock_release(&la, &[], release(2, "k"), "k").await,
        Err(ZaaminError::LockNotHeld)
    );
    assert_eq!(env.status(b).await, RunStatus::Queued);
    assert_eq!(env.status(c).await, RunStatus::Waiting);
    let lb2 = env.claim(b, 2).await.lease;
    assert_eq!(
        s.lock_acquire(&lb2, &[], acquire(0, "k"), "k")
            .await
            .unwrap(),
        LockOutcome::Granted
    );
    assert_eq!(
        s.load_journal(&lb2).await.unwrap()[0].state,
        EntryState::Completed
    );
    // Cancel the waiting C: its waiter row goes; B's completion hands off to D.
    assert_eq!(
        s.cancel_run(&c, "drop").await.unwrap(),
        CancelOutcome::Finalized
    );
    s.complete(&lb2, &[], json!("b")).await.unwrap();
    assert_eq!(env.status(d).await, RunStatus::Queued);
    let ld2 = env.claim(d, 3).await.lease;
    assert_eq!(
        s.lock_acquire(&ld2, &[], acquire(0, "k"), "k")
            .await
            .unwrap(),
        LockOutcome::Granted
    );
    s.complete(&la, &[], json!("a")).await.unwrap();
    // Lock survives a reclaim; a contended acquire while holding another key parks the run, which keeps that key.
    let ld3 = env.reclaim(d, 4).await;
    assert_eq!(
        s.lock_acquire(&ld3, &[], acquire(1, "m"), "m")
            .await
            .unwrap(),
        LockOutcome::Granted
    );
    let (e, le) = env.running(json!("e")).await;
    assert_eq!(
        s.lock_acquire(&le, &[], acquire(0, "z"), "z")
            .await
            .unwrap(),
        LockOutcome::Granted
    );
    assert_eq!(
        s.lock_acquire(&le, &[], acquire(1, "k"), "k")
            .await
            .unwrap(),
        LockOutcome::Parked
    );
    let holder: uuid::Uuid =
        sqlx::query_scalar("SELECT holder_run_id FROM zaamin.locks WHERE lock_key = 'z'")
            .fetch_one(&env.owner)
            .await
            .unwrap();
    assert_eq!(holder, e.0, "the parked waiter keeps z");
    // Fail releases both of d's keys and hands k to e.
    s.fail(&ld3, &[], RunFailure::new("boom", "x").unwrap())
        .await
        .unwrap();
    let r = env.run(d).await;
    assert_eq!(r.status, RunStatus::Failed);
    assert_eq!(r.failure.map(|f| f.code), Some("boom".into()));
    assert_eq!(env.status(e).await, RunStatus::Queued);
    let le = env.claim(e, 5).await.lease;
    assert_eq!(
        s.lock_acquire(&le, &[], acquire(1, "k"), "k")
            .await
            .unwrap(),
        LockOutcome::Granted
    );
    assert_eq!(env.status(a).await, RunStatus::Completed);
});

pg_test!(cancellation_fence_and_finalize, |env| {
    let s = env.store.as_ref();
    // Queued → finalized directly.
    let q = env.start(json!("q")).await;
    assert_eq!(
        s.cancel_run(&q, "user").await.unwrap(),
        CancelOutcome::Finalized
    );
    let r = env.run(q).await;
    assert_eq!(
        (r.status, r.cancel_reason.as_deref(), r.finished_at_ms),
        (RunStatus::Cancelled, Some("user"), Some(START_MS))
    );
    assert_eq!(
        s.cancel_run(&q, "again").await.unwrap(),
        CancelOutcome::AlreadyTerminal(RunStatus::Cancelled)
    );
    let ghost = RunId(uuid::Uuid::from_u128(5));
    assert_eq!(
        s.cancel_run(&ghost, "x").await,
        Err(ZaaminError::RunNotFound { run_id: ghost })
    );
    // Running → flag; every parking transition then returns Cancelled without parking.
    let (id, lease) = env.running(json!("r")).await;
    let (_h, lh) = env.running(json!("holder")).await;
    s.lock_acquire(&lh, &[], acquire(0, "k"), "k")
        .await
        .unwrap();
    assert_eq!(
        s.cancel_run(&id, "stop").await.unwrap(),
        CancelOutcome::Requested
    );
    assert_eq!(
        s.cancel_run(&id, "other").await.unwrap(),
        CancelOutcome::Requested
    );
    assert_eq!(env.run(id).await.cancel_reason.as_deref(), Some("stop"));
    assert!(s.renew(&lease, LEASE_MS).await.unwrap().cancel_requested);
    assert_eq!(
        s.promise_await(&lease, &[], promise(0, EntryKind::PromiseAwait, "p"), None)
            .await
            .unwrap(),
        AwaitOutcome::Cancelled
    );
    assert_eq!(
        s.park_timer(&lease, &[], timer(1, "t"), START_MS + 10)
            .await
            .unwrap(),
        TimerOutcome::Cancelled
    );
    assert_eq!(
        s.lock_acquire(&lease, &[], acquire(2, "k"), "k")
            .await
            .unwrap(),
        LockOutcome::Cancelled
    );
    let rw = zaamin_core::NewEntry {
        attempt: 1,
        ..step(3, "s", EntryState::RetryWait, None)
    };
    assert_eq!(
        s.record_step_retry(&lease, &[], rw, failure("x", 1), START_MS + 10, true)
            .await
            .unwrap(),
        RetryOutcome::Cancelled
    );
    let r = env.run(id).await;
    assert_eq!((r.status, r.lease_epoch), (RunStatus::Running, lease.epoch));
    let waiters: i64 = sqlx::query_scalar("SELECT count(*) FROM zaamin.lock_waiters")
        .fetch_one(&env.owner)
        .await
        .unwrap();
    assert_eq!(waiters, 0);
    let j = s.load_journal(&lease).await.unwrap();
    assert_eq!(
        j.iter().map(|e| e.state).collect::<Vec<_>>(),
        [
            EntryState::Waiting,
            EntryState::Waiting,
            EntryState::Waiting,
            EntryState::RetryWait
        ]
    );
    // complete still wins after a cancel request.
    s.complete(&lease, &[], json!("finished anyway"))
        .await
        .unwrap();
    assert_eq!(env.status(id).await, RunStatus::Completed);
    // Park then cancel → finalized directly, pending promise cancelled.
    let (w, lw) = env.running(json!("w")).await;
    s.promise_await(&lw, &[], promise(0, EntryKind::PromiseAwait, "p"), None)
        .await
        .unwrap();
    assert_eq!(
        s.cancel_run(&w, "late").await.unwrap(),
        CancelOutcome::Finalized
    );
    assert_eq!(
        s.get_promise(&w, "p").await.unwrap().unwrap().state,
        PromiseState::Cancelled
    );
});

pg_test!(children_settle_parent_and_cascade, |env| {
    let s = env.store.as_ref();
    let (p, lp) = env.running(json!("parent")).await;
    let child = |name: &str, id: u128| EnqueueRequest {
        run_id: Some(RunId(uuid::Uuid::from_u128(id))),
        idempotency_key: Some(child_idempotency_key(&p, name)),
        parent: Some(ParentLink {
            parent_run_id: p,
            promise_name: format!("child:{name}"),
            cancel_with_parent: true,
        }),
        ..req(json!({"child": name}))
    };
    let centry = |seq: u32, name: &str, id: u128| zaamin_core::NewEntry {
        output: Some(json!(RunId(uuid::Uuid::from_u128(id)).to_string())),
        ..entry(
            seq,
            EntryKind::Child,
            name,
            &json!({"child": name}),
            EntryState::Completed,
        )
    };
    let c1 = s
        .enqueue_child(&lp, &[], centry(0, "a", 0xA1), child("a", 0xA1))
        .await
        .unwrap();
    assert_eq!(
        s.enqueue_child(&lp, &[], centry(0, "a", 0xA1), child("a", 0xA1))
            .await
            .unwrap(),
        c1,
        "replay is idempotent"
    );
    let c2 = s
        .enqueue_child(&lp, &[], centry(1, "b", 0xB2), child("b", 0xB2))
        .await
        .unwrap();
    let c3 = s
        .enqueue_child(&lp, &[], centry(2, "c", 0xC3), child("c", 0xC3))
        .await
        .unwrap();
    assert_eq!(
        s.list_runs(&RunFilter {
            parent_run_id: Some(p),
            ..RunFilter::default()
        })
        .await
        .unwrap()
        .len(),
        3
    );
    // Parent parks on child:a; the child's completion settles it and wakes the parent.
    assert_eq!(
        s.promise_await(
            &lp,
            &[],
            promise(3, EntryKind::PromiseAwait, "child:a"),
            None
        )
        .await
        .unwrap(),
        AwaitOutcome::Parked
    );
    let claimed = s
        .claim(&worker(5), &registered(), 10, LEASE_MS)
        .await
        .unwrap();
    assert_eq!(claimed.len(), 3);
    let lease_of = |id: RunId| {
        claimed
            .iter()
            .find(|c| c.lease.run_id == id)
            .unwrap()
            .lease
            .clone()
    };
    s.complete(&lease_of(c1), &[], json!("out-a"))
        .await
        .unwrap();
    assert_eq!(env.status(p).await, RunStatus::Queued);
    let pa = s.get_promise(&p, "child:a").await.unwrap().unwrap();
    assert_eq!(
        (pa.settlement, pa.settled_by.as_deref()),
        (
            Some(PromiseSettlement::Resolved(json!("out-a"))),
            Some("zaamin:child")
        )
    );
    s.fail(
        &lease_of(c2),
        &[],
        RunFailure::new("broke", "it broke").unwrap(),
    )
    .await
    .unwrap();
    match s
        .get_promise(&p, "child:b")
        .await
        .unwrap()
        .unwrap()
        .settlement
    {
        Some(PromiseSettlement::Rejected(r)) => assert_eq!(r.code, "child_failed"),
        other => panic!("expected child_failed, got {other:?}"),
    }
    // c3 is blocked (nondeterministic); the parent's terminal transition finalizes it.
    let v = BlockReason::DeterminismViolation(Box::new(DeterminismViolation {
        run_id: c3,
        seq: 0,
        recorded: None,
        requested: None,
    }));
    s.block(&lease_of(c3), &v).await.unwrap();
    let blocked = env.run(c3).await;
    assert_eq!(blocked.status, RunStatus::Nondeterministic);
    assert_eq!(blocked.block_reason(), Some(v));
    let c4_req = child("d", 0xD4);
    let lp2 = env.claim(p, 6).await.lease;
    let c4 = s
        .enqueue_child(&lp2, &[], centry(4, "d", 0xD4), c4_req)
        .await
        .unwrap();
    s.finish_cancelled(&lp2, &[]).await.unwrap();
    assert_eq!(env.status(c3).await, RunStatus::Cancelled);
    // The queued child is finalized in the parent's transaction too (spec 01 §10.7).
    let r4 = env.run(c4).await;
    assert_eq!(
        (r4.status, r4.cancel_reason.as_deref(), r4.next_wake_at_ms),
        (RunStatus::Cancelled, Some("parent_terminal"), None)
    );
    // The parent was already terminal and never created `child:d`: nothing to settle.
    assert!(s.get_promise(&p, "child:d").await.unwrap().is_none());
    // Retention: deletes only old terminal runs and detaches children.
    let (live, _) = env.running(json!("live")).await;
    env.advance(1_000).await;
    let n = s.delete_terminal_before(START_MS + 1, 100).await.unwrap();
    assert_eq!(n, 5);
    assert!(s.get_run(&p).await.unwrap().is_none());
    assert!(s.get_run(&live).await.unwrap().is_some());
    assert_eq!(
        s.delete_terminal_before(START_MS + 1, 100).await.unwrap(),
        0
    );
});

pg_test!(versions_and_maintenance, |env| {
    let s = env.store.as_ref();
    let mut v9 = req(json!("v9"));
    v9.workflow = WorkflowKey::new("it.w", 9).unwrap();
    let id = s.enqueue(v9).await.unwrap().run_id();
    assert_eq!(
        s.mark_version_missing(&registered(), 30_000, 10)
            .await
            .unwrap(),
        1
    );
    let r = env.run(id).await;
    assert_eq!(
        (r.status, r.next_wake_at_ms, r.block_detail.clone()),
        (
            RunStatus::VersionMissing,
            None,
            Some(json!({"reason": "version_missing"}))
        )
    );
    assert_eq!(s.requeue_version_missing(&registered()).await.unwrap(), 0);
    let with_v9 = [wf(), WorkflowKey::new("it.w", 9).unwrap()];
    assert_eq!(s.requeue_version_missing(&with_v9).await.unwrap(), 1);
    let r = env.run(id).await;
    assert_eq!((r.status, r.block_detail), (RunStatus::Queued, None));
    assert_eq!(
        s.requeue_blocked(&id).await,
        Err(ZaaminError::InvalidTransition {
            from: RunStatus::Queued,
            event: "requeue"
        })
    );
    let ghost = RunId(uuid::Uuid::from_u128(77));
    assert_eq!(
        s.requeue_blocked(&ghost).await,
        Err(ZaaminError::RunNotFound { run_id: ghost })
    );
    s.mark_version_missing(&registered(), 30_000, 10)
        .await
        .unwrap();
    s.requeue_blocked(&id).await.unwrap();
    assert_eq!(env.status(id).await, RunStatus::Queued);
    // Workers.
    let info = WorkerInfo {
        worker_id: worker(1),
        host: "h".into(),
        pid: 42,
        registered: registered(),
    };
    s.heartbeat_worker(&info).await.unwrap();
    s.stop_worker(&worker(1)).await.unwrap();
    s.heartbeat_worker(&info).await.unwrap();
    let stopped: Option<i64> =
        sqlx::query_scalar("SELECT stopped_at_ms FROM zaamin.workers WHERE worker_id = $1")
            .bind(worker(1).as_str())
            .fetch_one(&env.owner)
            .await
            .unwrap();
    assert_eq!(stopped, None);
    s.stop_worker(&worker(9)).await.unwrap();
    assert_eq!(s.next_due_at(None).await.unwrap(), Some(START_MS));
});

pg_test!(configured_payload_limit, |env| {
    let ids = std::sync::Arc::new(zaamin_core::testkit::SeqIdGen::new());
    // Below the default: inputs, promise values and outputs are measured against the configured limit.
    let small = zaamin_pg::PgJournal::new(env.app.clone(), ids.clone()).with_payload_max(64);
    assert!(format!("{small:?}").contains("payload_max_bytes: 64"));
    let too_large = |what| ZaaminError::PayloadTooLarge {
        what,
        size: 102,
        max: 64,
    };
    let v = json!("z".repeat(100));
    assert_eq!(small.enqueue(req(v.clone())).await, Err(too_large("input")));
    let (id, lease) = env.running(json!(1)).await;
    assert_eq!(
        small.resolve_promise(&id, "p", v.clone(), "t").await,
        Err(too_large("promise_value"))
    );
    assert_eq!(
        small.complete(&lease, &[], v).await,
        Err(too_large("output"))
    );
    assert_eq!(env.status(id).await, RunStatus::Running);
    // Above the default: a 2 MiB input and output are accepted.
    let large = zaamin_pg::PgJournal::new(env.app.clone(), ids).with_payload_max(4 << 20);
    let big = json!("y".repeat(2 << 20));
    let mut r = req(big.clone());
    // A caller-chosen id: this store's `SeqIdGen` would repeat the ids `env.store` already handed out.
    let chosen = RunId(uuid::Uuid::from_u128(0xB16));
    r.run_id = Some(chosen);
    assert_eq!(large.enqueue(r).await, Ok(EnqueueOutcome::Created(chosen)));
    large.complete(&lease, &[], big.clone()).await.unwrap();
    assert_eq!(env.run(id).await.output, Some(big));
});

pg_test!(
    generated_schedule_id_collision_keeps_both_schedules,
    |env| {
        let spec = |name: &str| {
            zaamin_core::ScheduleSpec::new(name, "0 * * * *", "UTC", "it.w", json!({ "of": name }))
        };
        let a = env.store.upsert_schedule(spec("a")).await.unwrap();
        // Another store whose generator hands out the id of schedule `a` first.
        let other = zaamin_pg::PgJournal::new(
            env.app.clone(),
            std::sync::Arc::new(zaamin_core::testkit::SeqIdGen::new()),
        );
        let b = other.upsert_schedule(spec("b")).await.unwrap();
        assert_ne!(a, b);
        let all = env.store.list_schedules().await.unwrap();
        assert_eq!(
            all.iter()
                .map(|s| (s.schedule_id, s.spec.input.clone()))
                .collect::<Vec<_>>(),
            vec![(a, json!({"of": "a"})), (b, json!({"of": "b"}))]
        );
        // Updating by name still keeps the id.
        assert_eq!(other.upsert_schedule(spec("a")).await.unwrap(), a);
    }
);

pg_test!(expire_worker_leases_reads_the_clock_once, |env| {
    let (id, _) = env.running(json!(1)).await;
    // A clock that moves on at every read: the lease expiry and the due time must come from one read, else the
    // run is due later than its lease ends and a claim at the expiry misses it.
    for stmt in [
        "CREATE SEQUENCE zaamin_test.ticks",
        "GRANT USAGE ON SEQUENCE zaamin_test.ticks TO daromadar_app",
        "CREATE OR REPLACE FUNCTION zaamin.now_ms() RETURNS BIGINT LANGUAGE sql VOLATILE \
         AS $$ SELECT ms + nextval('zaamin_test.ticks') FROM zaamin_test.fake_clock $$",
    ] {
        sqlx::query(stmt).execute(&env.owner).await.unwrap();
    }
    assert_eq!(
        env.store.expire_worker_leases(&[worker(1)]).await.unwrap(),
        1
    );
    let r = env.run(id).await;
    assert_eq!(r.next_wake_at_ms, r.lease_expires_at_ms);
    assert_eq!(Some(r.updated_at_ms), r.lease_expires_at_ms);
});

pg_test!(unreadable_input_does_not_block_siblings, |env| {
    // A stored input (or labels) beyond serde_json's nesting limit used to fail the decode of the whole claim
    // batch, forever (codex M1 review Part 1 #8). Such a row cannot be written through the store any more, so the
    // test writes it directly.
    let s = env.dyn_store();
    let deep = format!("{}{}", "[".repeat(130), "]".repeat(130));
    let bad_input = env.start(json!("a")).await;
    let bad_labels = env.start(json!("b")).await;
    let healthy = env.start(json!("c")).await;
    for (col, id) in [("input", bad_input), ("labels", bad_labels)] {
        let sql = format!(
            "UPDATE zaamin.runs SET {col} = $2::text::jsonb, priority = 5 WHERE run_id = $1"
        );
        sqlx::query(sqlx::AssertSqlSafe(sql))
            .bind(id.0)
            .bind(&deep)
            .execute(&env.owner)
            .await
            .unwrap();
    }
    let claimed = s
        .claim(&worker(1), &registered(), 10, LEASE_MS)
        .await
        .unwrap();
    let seen: Vec<_> = claimed
        .iter()
        .map(|c| (c.lease.run_id, c.unreadable, c.input.clone()))
        .collect();
    assert_eq!(
        seen,
        vec![
            (bad_input, true, json!(null)),
            (bad_labels, true, json!("b")),
            (healthy, false, json!("c")),
        ]
    );
    // Nothing else is needed to finish any of them (the worker fails the unreadable ones).
    for c in &claimed {
        s.fail(&c.lease, &[], RunFailure::new("input_decode", "").unwrap())
            .await
            .unwrap();
    }
    for id in [bad_input, bad_labels, healthy] {
        let status: String = sqlx::query_scalar("SELECT status FROM zaamin.runs WHERE run_id = $1")
            .bind(id.0)
            .fetch_one(&env.owner)
            .await
            .unwrap();
        assert_eq!(status, "failed");
    }
});

pg_test!(normalized_numbers_are_what_jsonb_gives_back, |env| {
    // `limits::normalize_json` predicts JSONB: for every float, the value the server gives back is the normalized
    // one, whether or not it was normalized before it was stored.
    let mut floats = vec![
        0.0,
        -0.0,
        f64::MAX,
        f64::MIN,
        f64::MIN_POSITIVE,
        5e-324,
        0.1 + 0.2,
    ];
    for e in -320..=308_i32 {
        for m in ["1", "-9.99", "1.2345678901234567"] {
            floats.push(format!("{m}e{e}").parse::<f64>().unwrap());
        }
    }
    let mut bits = 0x2545_F491_4F6C_DD1D_u64;
    for _ in 0..4_000 {
        bits ^= bits << 13;
        bits ^= bits >> 7;
        bits ^= bits << 17;
        let x = f64::from_bits(bits);
        if x.is_finite() {
            floats.push(x);
        }
    }
    floats.extend((0..200).map(|i| f64::from(i).mul_add(1.0e14, 0.5).floor()));
    floats.extend((50..64).map(|b| 2_f64.powi(b)));
    let raw = json!(floats);
    let want = zaamin_core::limits::normalized_json(raw.clone());
    for stored in [&raw, &want] {
        let back: serde_json::Value = sqlx::query_scalar("SELECT $1::jsonb")
            .bind(stored)
            .fetch_one(&env.app)
            .await
            .unwrap();
        for ((x, b), w) in floats
            .iter()
            .zip(back.as_array().unwrap())
            .zip(want.as_array().unwrap())
        {
            assert_eq!(b.to_string(), w.to_string(), "{x:e}");
            assert_eq!(b, w, "{x:e}");
        }
    }
});
