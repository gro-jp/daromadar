//! Contract cases: named promises (G4, G5, spec 01 §5.2, §7.2, §10.5, §10.6).

use serde_json::json;

use super::ContractEnv;
use super::fixture::{Fx, Must, assert_err, local, promise};
use crate::error::ZaaminError;
use crate::ids::RunId;
use crate::promise::{PromiseSettlement, Rejection};
use crate::state::{EntryKind, EntryState, PromiseState, RunStatus, WaitKind};
use crate::store::{AwaitOutcome, NewEntry, PromiseCreated};

fn create(seq: u32, name: &str) -> NewEntry {
    promise(seq, EntryKind::PromiseCreate, name)
}

fn await_(seq: u32, name: &str) -> NewEntry {
    promise(seq, EntryKind::PromiseAwait, name)
}

fn peek(seq: u32, name: &str) -> NewEntry {
    promise(seq, EntryKind::PromisePeek, name)
}

fn rejection(code: &str) -> Rejection {
    Rejection {
        code: code.to_owned(),
        message: "no".to_owned(),
    }
}

/// A resolve before the workflow creates the promise is stored (`created_by_run = false`) and returned by the
/// later `promise_create`.
pub async fn resolve_before_create(env: &dyn ContractEnv) {
    let fx = Fx::new(env);
    let id = fx.start(json!(1)).await;
    let now = fx.now().await;
    let out = fx
        .store
        .resolve_promise(&id, "p", json!({"ok": true}), "tester")
        .await
        .must("resolve");
    assert_eq!(out, crate::store::ResolveOutcome::Settled);
    let p = fx.promise(id, "p").await;
    assert_eq!(p.state, PromiseState::Resolved);
    assert!(!p.created_by_run);
    assert_eq!(p.settled_by.as_deref(), Some("tester"));
    assert_eq!((p.created_at_ms, p.settled_at_ms), (now, Some(now)));
    assert_eq!(fx.status(id).await, RunStatus::Queued, "no requeue needed");
    let lease = fx.claim_only(id, 1).await.lease;
    let s = fx
        .store
        .promise_create(&lease, &[], create(0, "p"), None)
        .await
        .must("create")
        .settlement;
    let want = PromiseSettlement::Resolved(json!({"ok": true}));
    assert_eq!(s, Some(want.clone()));
    let e = fx.entry(id, 0).await;
    assert_eq!(e.state, EntryState::Completed);
    assert_eq!(e.output, Some(json!(Some(want))));
}

/// A resolve before the await: the await returns the settlement without parking (spec 14 SEC-APR-02).
pub async fn resolve_before_await(env: &dyn ContractEnv) {
    let fx = Fx::new(env);
    let (id, lease) = fx.running(json!(1)).await;
    fx.store
        .resolve_promise(&id, "p", json!("v"), "t")
        .await
        .must("resolve");
    let out = fx
        .store
        .promise_await(&lease, &[], await_(0, "p"), None)
        .await
        .must("await");
    let want = PromiseSettlement::Resolved(json!("v"));
    assert_eq!(out, AwaitOutcome::Settled(want.clone()));
    assert_eq!(fx.status(id).await, RunStatus::Running);
    let e = fx.entry(id, 0).await;
    assert_eq!(e.state, EntryState::Completed);
    assert_eq!(e.output, Some(json!(want)));
}

/// A resolve while the run is parked on the promise requeues it; the replayed await returns the value.
pub async fn resolve_while_parked_wakes(env: &dyn ContractEnv) {
    let fx = Fx::new(env);
    let (id, lease) = fx.running(json!(1)).await;
    let out = fx
        .store
        .promise_await(&lease, &[], await_(0, "p"), None)
        .await
        .must("await");
    assert_eq!(out, AwaitOutcome::Parked);
    let r = fx.run(id).await;
    assert_eq!(
        (
            r.status,
            r.wait_kind,
            r.wait_ref.as_deref(),
            r.next_wake_at_ms
        ),
        (RunStatus::Waiting, Some(WaitKind::Promise), Some("p"), None)
    );
    assert_eq!(fx.entry(id, 0).await.state, EntryState::Waiting);
    let p = fx.promise(id, "p").await;
    assert!(p.created_by_run);
    assert_eq!(p.state, PromiseState::Pending);
    fx.advance(1_000).await;
    assert!(
        fx.claim_max(1, 5).await.is_empty(),
        "a pending promise without deadline is never due"
    );
    let now = fx.now().await;
    fx.store
        .resolve_promise(&id, "p", json!(5), "t")
        .await
        .must("resolve");
    let r = fx.run(id).await;
    assert_eq!(
        (r.status, r.next_wake_at_ms, r.wait_kind),
        (RunStatus::Queued, Some(now), None)
    );
    let lease2 = fx.claim_only(id, 1).await.lease;
    let out = fx
        .store
        .promise_await(&lease2, &[], await_(0, "p"), None)
        .await
        .must("replayed await");
    assert_eq!(
        out,
        AwaitOutcome::Settled(PromiseSettlement::Resolved(json!(5)))
    );
    assert_eq!(fx.entry(id, 0).await.state, EntryState::Completed);
}

/// A settlement while the run runs (not parked on it) only records the value.
pub async fn resolve_while_running_does_not_requeue(env: &dyn ContractEnv) {
    let fx = Fx::new(env);
    let (id, lease) = fx.running(json!(1)).await;
    assert_eq!(
        fx.store
            .promise_create(&lease, &[], create(0, "p"), None)
            .await
            .must("create")
            .settlement,
        None
    );
    let before = fx.run(id).await;
    fx.store
        .resolve_promise(&id, "p", json!(1), "t")
        .await
        .must("resolve");
    let after = fx.run(id).await;
    assert_eq!(after.status, RunStatus::Running);
    assert_eq!(after.lease_epoch, before.lease_epoch);
    assert_eq!(after.lease_expires_at_ms, before.lease_expires_at_ms);
    fx.store.renew(&lease, 1_000).await.must("lease intact");
}

/// First write wins: a rejection is final and a later resolve gets `Conflict(Rejected)`.
pub async fn reject_wins_over_later_resolve(env: &dyn ContractEnv) {
    let fx = Fx::new(env);
    let (id, lease) = fx.running(json!(1)).await;
    assert_eq!(
        fx.store
            .reject_promise(&id, "p", rejection("denied"), "owner")
            .await
            .must("reject"),
        crate::store::ResolveOutcome::Settled
    );
    let want = PromiseSettlement::Rejected(rejection("denied"));
    assert_eq!(
        fx.store
            .resolve_promise(&id, "p", json!(1), "late")
            .await
            .must("resolve"),
        crate::store::ResolveOutcome::Conflict(want.clone())
    );
    assert_eq!(
        fx.store
            .promise_await(&lease, &[], await_(0, "p"), None)
            .await
            .must("await"),
        AwaitOutcome::Settled(want)
    );
    assert_eq!(
        fx.promise(id, "p").await.settled_by.as_deref(),
        Some("owner")
    );
}

/// The same settlement again → `Duplicate`.
pub async fn identical_resolve_duplicate(env: &dyn ContractEnv) {
    let fx = Fx::new(env);
    let id = fx.start(json!(1)).await;
    let s = &fx.store;
    assert_eq!(
        s.resolve_promise(&id, "p", json!({"a": [1, 2]}), "t")
            .await
            .must("1"),
        crate::store::ResolveOutcome::Settled
    );
    assert_eq!(
        s.resolve_promise(&id, "p", json!({"a": [1, 2]}), "other")
            .await
            .must("2"),
        crate::store::ResolveOutcome::Duplicate
    );
    assert_eq!(
        s.reject_promise(&id, "q", rejection("x"), "t")
            .await
            .must("3"),
        crate::store::ResolveOutcome::Settled
    );
    assert_eq!(
        s.reject_promise(&id, "q", rejection("x"), "t")
            .await
            .must("4"),
        crate::store::ResolveOutcome::Duplicate
    );
    assert_eq!(fx.promise(id, "p").await.settled_by.as_deref(), Some("t"));
}

/// A different settlement → `Conflict` carrying the stored one, which is unchanged.
pub async fn different_resolve_conflict(env: &dyn ContractEnv) {
    let fx = Fx::new(env);
    let id = fx.start(json!(1)).await;
    fx.store
        .resolve_promise(&id, "p", json!(1), "t")
        .await
        .must("first");
    let want = PromiseSettlement::Resolved(json!(1));
    assert_eq!(
        fx.store
            .resolve_promise(&id, "p", json!(2), "t")
            .await
            .must("second"),
        crate::store::ResolveOutcome::Conflict(want.clone())
    );
    assert_eq!(
        fx.store
            .reject_promise(&id, "p", rejection("x"), "t")
            .await
            .must("reject"),
        crate::store::ResolveOutcome::Conflict(want.clone())
    );
    assert_eq!(fx.settlement(id, "p").await, Some(want));
}

/// `promise_await` on a settled promise returns at once without suspending.
pub async fn await_returns_settled_immediately(env: &dyn ContractEnv) {
    let fx = Fx::new(env);
    let (id, lease) = fx.running(json!(1)).await;
    fx.store
        .promise_create(&lease, &[], create(0, "p"), None)
        .await
        .must("create");
    fx.store
        .reject_promise(&id, "p", rejection("r"), "t")
        .await
        .must("reject");
    let out = fx
        .store
        .promise_await(&lease, &[], await_(1, "p"), None)
        .await
        .must("await");
    assert_eq!(
        out,
        AwaitOutcome::Settled(PromiseSettlement::Rejected(rejection("r")))
    );
    let r = fx.run(id).await;
    assert_eq!((r.status, r.lease_epoch), (RunStatus::Running, 1));
}

/// `promise_create` reports the effective deadline (the minimum given so far) and journals it with its entry; a
/// repeated call returns what the entry recorded and changes nothing, whatever happened to the promise since (agy
/// M1 review Part 2 #2, Part 1 #5a).
pub async fn promise_create_reports_effective_deadline(env: &dyn ContractEnv) {
    let fx = Fx::new(env);
    let (id, lease) = fx.running(json!(1)).await;
    let now = fx.now().await;
    let s = &fx.store;
    let pending = |deadline_at_ms| PromiseCreated {
        settlement: None,
        deadline_at_ms,
    };
    let mut want = Vec::new();
    for (seq, given, effective) in [
        (0, None, None),
        (1, Some(now + 100), Some(now + 100)),
        (2, Some(now + 900), Some(now + 100)),
        (3, None, Some(now + 100)),
        (4, Some(now + 50), Some(now + 50)),
    ] {
        let got = s
            .promise_create(&lease, &[], create(seq, "p"), given)
            .await
            .must("create");
        assert_eq!(got, pending(effective), "seq {seq}");
        assert_eq!(fx.entry(id, seq).await.wake_at_ms, effective);
        want.push((seq, effective));
    }
    fx.advance(60).await;
    let before = fx.snapshot().await;
    for (seq, effective) in want {
        let again = s
            .promise_create(&lease, &[], create(seq, "p"), Some(now))
            .await
            .must("again");
        assert_eq!(again, pending(effective), "replayed seq {seq}");
    }
    assert_eq!(
        fx.snapshot().await,
        before,
        "a repeated call changes nothing"
    );
    // The deadline has passed: the next call settles and still reports the minimum.
    let timed_out = s
        .promise_create(&lease, &[], create(5, "p"), Some(now + 500))
        .await
        .must("due");
    assert_eq!(
        timed_out,
        PromiseCreated {
            settlement: Some(PromiseSettlement::TimedOut),
            deadline_at_ms: Some(now + 50),
        }
    );
    assert_eq!(fx.promise(id, "p").await.deadline_at_ms, Some(now + 50));
}

/// A repeated `promise_create` answers what its entry recorded, whatever happened to the promise since (it was
/// resolved, or its deadline passed), and changes nothing but the flushed locals.
pub async fn promise_create_retry_returns_recorded(env: &dyn ContractEnv) {
    let fx = Fx::new(env);
    let (id, lease) = fx.running(json!(1)).await;
    let now = fx.now().await;
    let s = &fx.store;
    let pending = PromiseCreated {
        settlement: None,
        deadline_at_ms: None,
    };
    let first = s.promise_create(&lease, &[], create(0, "p"), None).await;
    assert_eq!(first.must("p"), pending);
    let due = PromiseCreated {
        deadline_at_ms: Some(now + 100),
        ..pending.clone()
    };
    let first = s
        .promise_create(&lease, &[], create(1, "q"), Some(now + 100))
        .await;
    assert_eq!(first.must("q"), due);
    s.resolve_promise(&id, "p", json!("late"), "t")
        .await
        .must("resolve");
    fx.advance(200).await;
    let before = fx.snapshot().await;
    let again = s.promise_create(&lease, &[], create(0, "p"), None).await;
    assert_eq!(again.must("p again"), pending);
    let again = s
        .promise_create(&lease, &[], create(1, "q"), Some(now + 100))
        .await;
    assert_eq!(again.must("q again"), due);
    assert_eq!(fx.snapshot().await, before, "q is still pending");
    let locals = [local(2, EntryKind::Random, json!(5))];
    let again = s
        .promise_create(&lease, &locals, create(0, "p"), None)
        .await;
    assert_eq!(again.must("with locals"), pending);
    assert_eq!(fx.entry(id, 2).await.output, Some(json!(5)));
}

/// The effective deadline is the minimum of all deadlines given; it only shrinks.
pub async fn deadline_shrinks_only(env: &dyn ContractEnv) {
    let fx = Fx::new(env);
    let (id, lease) = fx.running(json!(1)).await;
    let now = fx.now().await;
    let s = &fx.store;
    s.promise_create(&lease, &[], create(0, "p"), Some(now + 10_000))
        .await
        .must("10s");
    assert_eq!(fx.promise(id, "p").await.deadline_at_ms, Some(now + 10_000));
    s.promise_create(&lease, &[], create(1, "p"), Some(now + 20_000))
        .await
        .must("20s");
    s.promise_create(&lease, &[], create(2, "p"), None)
        .await
        .must("none");
    assert_eq!(fx.promise(id, "p").await.deadline_at_ms, Some(now + 10_000));
    s.promise_create(&lease, &[], create(3, "p"), Some(now + 5_000))
        .await
        .must("5s");
    let out = s
        .promise_await(&lease, &[], await_(4, "p"), Some(now + 30_000))
        .await
        .must("await");
    assert_eq!(out, AwaitOutcome::Parked);
    assert_eq!(fx.promise(id, "p").await.deadline_at_ms, Some(now + 5_000));
    assert_eq!(fx.run(id).await.next_wake_at_ms, Some(now + 5_000));
}

/// A parked await with a deadline is due by the store clock (no wake signal) and its replay settles `TimedOut`;
/// an await whose deadline already passed times out at once.
pub async fn await_after_deadline_times_out(env: &dyn ContractEnv) {
    let fx = Fx::new(env);
    let (id, lease) = fx.running(json!(1)).await;
    let now = fx.now().await;
    assert_eq!(
        fx.store
            .promise_await(&lease, &[], await_(0, "p"), Some(now + 1_000))
            .await
            .must("await"),
        AwaitOutcome::Parked
    );
    fx.advance(999).await;
    assert!(fx.claim_max(1, 5).await.is_empty());
    fx.advance(1).await;
    let lease2 = fx.claim_only(id, 1).await.lease;
    assert_eq!(
        fx.store
            .promise_await(&lease2, &[], await_(0, "p"), Some(now + 1_000))
            .await
            .must("replay"),
        AwaitOutcome::Settled(PromiseSettlement::TimedOut)
    );
    let p = fx.promise(id, "p").await;
    assert_eq!(p.state, PromiseState::TimedOut);
    assert_eq!(p.settled_by.as_deref(), Some("zaamin:deadline"));
    // Deadline in the past at first entry.
    let past = fx.now().await - 1;
    assert_eq!(
        fx.store
            .promise_await(&lease2, &[], await_(1, "q"), Some(past))
            .await
            .must("past deadline"),
        AwaitOutcome::Settled(PromiseSettlement::TimedOut)
    );
    assert_eq!(fx.status(id).await, RunStatus::Running);
}

/// A resolve after the deadline, before any sweep, settles `TimedOut`, answers `Conflict(TimedOut)` and wakes the
/// parked run.
pub async fn resolve_after_deadline_unswept_gets_timed_out(env: &dyn ContractEnv) {
    let fx = Fx::new(env);
    let (id, lease) = fx.running(json!(1)).await;
    let now = fx.now().await;
    fx.store
        .promise_await(&lease, &[], await_(0, "p"), Some(now + 1_000))
        .await
        .must("await");
    fx.advance(1_000).await;
    assert_eq!(
        fx.store
            .resolve_promise(&id, "p", json!(1), "late")
            .await
            .must("late resolve"),
        crate::store::ResolveOutcome::Conflict(PromiseSettlement::TimedOut)
    );
    let p = fx.promise(id, "p").await;
    assert_eq!(
        (p.state, p.settled_by.as_deref()),
        (PromiseState::TimedOut, Some("zaamin:deadline"))
    );
    assert_eq!(fx.status(id).await, RunStatus::Queued);
}

/// The sweep settles due pending promises (parked or not), requeues parked runs and respects its limit.
pub async fn sweep_times_out_and_wakes(env: &dyn ContractEnv) {
    let fx = Fx::new(env);
    let (a, la) = fx.running(json!("a")).await;
    let now = fx.now().await;
    fx.store
        .promise_await(&la, &[], await_(0, "p"), Some(now + 1_000))
        .await
        .must("a parks");
    let (b, lb) = fx.running(json!("b")).await;
    fx.store
        .promise_create(&lb, &[], create(0, "p"), Some(now + 1_000))
        .await
        .must("b creates");
    fx.store
        .promise_create(&lb, &[], create(1, "q"), Some(now + 2_000))
        .await
        .must("b creates q");
    fx.advance(1_000).await;
    assert_eq!(fx.store.sweep_expired_promises(1).await.must("sweep 1"), 1);
    assert_eq!(fx.store.sweep_expired_promises(10).await.must("sweep 2"), 1);
    assert_eq!(fx.store.sweep_expired_promises(10).await.must("sweep 3"), 0);
    for r in [a, b] {
        let p = fx.promise(r, "p").await;
        assert_eq!(p.state, PromiseState::TimedOut);
        assert_eq!(p.settled_by.as_deref(), Some("zaamin:deadline"));
    }
    assert_eq!(fx.promise(b, "q").await.state, PromiseState::Pending);
    assert_eq!(fx.status(a).await, RunStatus::Queued);
    assert_eq!(fx.status(b).await, RunStatus::Running);
}

/// Resolve and deadline race, resolve first: the value wins; the sweep finds nothing.
pub async fn deadline_race_resolve_first(env: &dyn ContractEnv) {
    let fx = Fx::new(env);
    let (id, lease) = fx.running(json!(1)).await;
    let now = fx.now().await;
    fx.store
        .promise_await(&lease, &[], await_(0, "p"), Some(now + 1_000))
        .await
        .must("await");
    fx.advance(999).await;
    assert_eq!(
        fx.store
            .resolve_promise(&id, "p", json!("in time"), "t")
            .await
            .must("resolve"),
        crate::store::ResolveOutcome::Settled
    );
    fx.advance(1).await;
    assert_eq!(fx.store.sweep_expired_promises(10).await.must("sweep"), 0);
    let lease2 = fx.claim_only(id, 1).await.lease;
    assert_eq!(
        fx.store
            .promise_await(&lease2, &[], await_(0, "p"), Some(now + 1_000))
            .await
            .must("replay"),
        AwaitOutcome::Settled(PromiseSettlement::Resolved(json!("in time")))
    );
}

/// Resolve and deadline race, sweep first: the resolver gets `Conflict(TimedOut)`.
pub async fn deadline_race_sweep_first(env: &dyn ContractEnv) {
    let fx = Fx::new(env);
    let (id, lease) = fx.running(json!(1)).await;
    let now = fx.now().await;
    fx.store
        .promise_await(&lease, &[], await_(0, "p"), Some(now + 1_000))
        .await
        .must("await");
    fx.advance(1_000).await;
    assert_eq!(fx.store.sweep_expired_promises(10).await.must("sweep"), 1);
    assert_eq!(fx.status(id).await, RunStatus::Queued);
    assert_eq!(
        fx.store
            .resolve_promise(&id, "p", json!(1), "t")
            .await
            .must("resolve"),
        crate::store::ResolveOutcome::Conflict(PromiseSettlement::TimedOut)
    );
}

/// A resolve for a run that does not exist → `RunNotFound`.
pub async fn resolve_unknown_run_not_found(env: &dyn ContractEnv) {
    let fx = Fx::new(env);
    let ghost = RunId(uuid::Uuid::from_u128(0xDEAD));
    assert_err(
        fx.store.resolve_promise(&ghost, "p", json!(1), "t").await,
        &ZaaminError::RunNotFound { run_id: ghost },
        "resolve",
    );
    assert_err(
        fx.store
            .reject_promise(&ghost, "p", rejection("x"), "t")
            .await,
        &ZaaminError::RunNotFound { run_id: ghost },
        "reject",
    );
    assert_eq!(fx.store.get_promise(&ghost, "p").await.must("get"), None);
    // Reserved names are refused at the store's external entry point.
    let id = fx.start(json!(1)).await;
    assert_err(
        fx.store
            .resolve_promise(&id, "child:x", json!(1), "t")
            .await,
        &ZaaminError::ReservedName,
        "reserved name",
    );
}

/// A resolve of a new promise of a terminal run → `RunTerminal`.
pub async fn resolve_terminal_run_rejected(env: &dyn ContractEnv) {
    let fx = Fx::new(env);
    let (id, lease) = fx.running(json!(1)).await;
    fx.store
        .complete(&lease, &[], json!(1))
        .await
        .must("complete");
    assert_err(
        fx.store.resolve_promise(&id, "p", json!(1), "t").await,
        &ZaaminError::RunTerminal { run_id: id },
        "resolve after terminal",
    );
    assert_eq!(fx.store.get_promise(&id, "p").await.must("get"), None);
}

/// At the terminal transition pending promises become `cancelled`; settled ones are kept.
pub async fn pending_promises_cancelled_on_terminal(env: &dyn ContractEnv) {
    let fx = Fx::new(env);
    let (id, lease) = fx.running(json!(1)).await;
    fx.store
        .promise_create(&lease, &[], create(0, "p"), None)
        .await
        .must("create p");
    fx.store
        .resolve_promise(&id, "q", json!("kept"), "t")
        .await
        .must("resolve q");
    let now = fx.now().await;
    fx.store
        .complete(&lease, &[], json!(1))
        .await
        .must("complete");
    let p = fx.promise(id, "p").await;
    assert_eq!(p.state, PromiseState::Cancelled);
    assert_eq!(p.settlement, Some(PromiseSettlement::Cancelled));
    assert_eq!(p.settled_by.as_deref(), Some("zaamin:terminal"));
    assert_eq!(p.settled_at_ms, Some(now));
    assert_eq!(
        fx.settlement(id, "q").await,
        Some(PromiseSettlement::Resolved(json!("kept")))
    );
    assert_eq!(
        fx.store
            .resolve_promise(&id, "p", json!(1), "t")
            .await
            .must("resolve cancelled"),
        crate::store::ResolveOutcome::Conflict(PromiseSettlement::Cancelled)
    );
    let r = fx.run(id).await;
    assert_eq!((r.status, r.output), (RunStatus::Completed, Some(json!(1))));
    assert_eq!((r.finished_at_ms, r.next_wake_at_ms), (Some(now), None));
}

/// `promise_peek` never parks and never creates the promise; it times out a due pending promise.
pub async fn peek_never_parks(env: &dyn ContractEnv) {
    let fx = Fx::new(env);
    let (id, lease) = fx.running(json!(1)).await;
    assert_eq!(
        fx.store
            .promise_peek(&lease, &[], peek(0, "p"))
            .await
            .must("peek absent"),
        None
    );
    assert_eq!(fx.store.get_promise(&id, "p").await.must("get"), None);
    assert_eq!(fx.entry(id, 0).await.output, Some(json!(null)));
    assert_eq!(fx.status(id).await, RunStatus::Running);
    fx.store
        .resolve_promise(&id, "p", json!(3), "t")
        .await
        .must("resolve");
    let want = PromiseSettlement::Resolved(json!(3));
    assert_eq!(
        fx.store
            .promise_peek(&lease, &[], peek(1, "p"))
            .await
            .must("peek settled"),
        Some(want.clone())
    );
    assert_eq!(fx.entry(id, 1).await.output, Some(json!(Some(want))));
    let now = fx.now().await;
    fx.store
        .promise_create(&lease, &[], create(2, "q"), Some(now + 10))
        .await
        .must("create q");
    fx.advance(10).await;
    assert_eq!(
        fx.store
            .promise_peek(&lease, &[], peek(3, "q"))
            .await
            .must("peek due"),
        Some(PromiseSettlement::TimedOut)
    );
    assert_eq!(fx.promise(id, "q").await.state, PromiseState::TimedOut);
    assert_eq!(fx.status(id).await, RunStatus::Running);
}
