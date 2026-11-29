//! End-to-end scenarios of spec 11 §3.3 (M1 fast exit, brief §6.3): the production [`Worker::run`] loop over
//! `MemJournal` with a simulated clock and **every wake hint dropped**, so each outcome is reached by polling
//! and by the store's fences alone.
//!
//! | exit criterion | tests |
//! |---|---|
//! | resolve before create/await, first write wins | [`resolve_before_create_and_await_first_write_wins`]; contract `resolve_before_create`, `resolve_before_await` |
//! | `await_promise` on a settled promise does not suspend | [`await_on_settled_promise_does_not_suspend`]; contract `await_returns_settled_immediately` |
//! | stale epoch → `LeaseLost` on every mutating call | contract `zombie_<method>_rejected_after_reclaim` (every fenced method), `same_worker_id_old_epoch_rejected`; `tests_engine::lease_loss_drops_the_body_without_writes` |
//! | promise deadline → `TimedOut` with no wake signal | [`promise_deadline_times_out_by_polling_only`]; contract `await_after_deadline_times_out`, `sweep_times_out_and_wakes` |
//! | lock held across `await_promise` / `sleep` → `LockHeldAcrossSuspend` | [`lock_held_across_sleep_fails_the_run`]; contract `sleep_with_lock_rejected`, `await_with_lock_rejected`, `lock_held_across_await_fails_run` |
//! | FIFO hand-off and release on run termination | [`lock_hand_off_is_fifo_and_termination_releases`]; contract `lock_fifo_three_waiters`, `release_on_complete` / `_fail` / `_cancel` |
//! | cancel observed at the next fenced write or context operation | [`cancel_is_observed_at_the_next_park_or_operation`]; contract `cancel_running_sets_flag`, `renew_reports_cancel` |
//! | cancel committed before a park → `Cancelled` (timer, `Deadline::None` promise, contended lock, retry); park committed first → finalized by `cancel_run` | [`cancel_before_each_park_returns_cancelled`], [`park_then_cancel_finalizes_each_kind`]; contract `cancel_then_*`, `park_then_cancel_finalizes_directly` |
//! | unregistered `(name, version)` → `version_missing` | `tests_engine::unregistered_runs_park_version_missing_and_requeue_at_start`; contract `unregistered_due_run_marked_version_missing`, `version_missing_not_replayed` |
//! | timer wake time not recomputed on replay | `context::tests::timer_wake_time_is_journaled_once`; contract `timer_wake_at_journaled_once` |
//! | marker without result → `StepIndeterminate` on replay | `context::tests::amo_marker_without_result_replays_indeterminate`; contract `amo_marker_without_result_becomes_indeterminate`, `at_most_once_crash_after_effect_indeterminate` |
//! | cron misfire policies | `cron::tests` (`plan_ticks` per policy); contract `misfire_*` |
//! | journaled `now_ms` / `random_u64` / `new_id` replay identically | `context::tests::journaled_values_replay_identically`; contract `journaled_values_replay_identically` |

use std::sync::Arc;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU32, Ordering::SeqCst};

use serde_json::{Value, json};
use tokio::sync::Semaphore;

use super::*;
use crate::context::test_support::{Harness, Script, failed, script};
use crate::ids::{RunId, WorkflowKey};
use crate::promise::{Deadline, PromiseSettlement, Settlement};
use crate::retry::RetryPolicy;
use crate::state::{EntryKind, EntryState, RunStatus, WaitKind};
use crate::step::{AttemptError, StepOptions};
use crate::store::{CancelOutcome, EnqueueRequest, ResolveOutcome, RunRecord};

/// A step closure that waits until the test opens it, counting entries.
struct Gate {
    open: Semaphore,
    entered: AtomicU32,
}

impl Default for Gate {
    fn default() -> Self {
        Self {
            open: Semaphore::new(0),
            entered: AtomicU32::new(0),
        }
    }
}

impl Gate {
    async fn pass(&self) {
        self.entered.fetch_add(1, SeqCst);
        if let Ok(p) = self.open.acquire().await {
            p.forget();
        }
    }
}

/// A harness whose hints are all dropped (poll only). Renewal is slower than any scenario's clock movement
/// unless a scenario asks for it.
fn harness(register: impl FnOnce(&mut Registry), renew_every_ms: u64) -> Harness {
    let h = Harness::with_config(register, |c| {
        c.lease_ms = 600_000;
        c.renew_every_ms = renew_every_ms;
        c.inline_backoff_max_ms = 0;
    });
    h.wake.set_drop_hints(true);
    h
}

/// Lets spawned executions run.
async fn settle() {
    for _ in 0..64 {
        tokio::task::yield_now().await;
    }
}

/// Polls `id` until `want`, moving the clock 250 ms between polls (the worker waits at most `poll_interval`).
async fn until(h: &Harness, id: RunId, want: impl Fn(&RunRecord) -> bool, what: &str) {
    for _ in 0..800 {
        settle().await;
        if want(&h.run(id).await) {
            return;
        }
        h.clock.advance_ms(250);
    }
    panic!("{what}: run {id} stayed {:?}", h.run(id).await.status);
}

fn status_is(s: RunStatus) -> impl Fn(&RunRecord) -> bool {
    move |r| r.status == s
}

/// Runs `driver` next to the production loop of `h`'s worker and shuts the loop down after it. Every execution
/// must be parked or finished when `driver` ends.
async fn with_loop(h: &Harness, driver: impl std::future::Future<Output = ()>) {
    let (src, shutdown) = CancelSignal::pair();
    let run = h.worker.run(shutdown);
    let test = async {
        driver.await;
        src.fire();
    };
    let (r, ()) = tokio::join!(run, test);
    r.unwrap();
    assert_eq!(h.wake.hints_published(), 0, "every hint was dropped");
}

fn settlement_of(v: Settlement<Value>) -> Value {
    match v {
        Settlement::Resolved(v) => json!({ "resolved": v }),
        Settlement::Rejected(r) => json!({ "rejected": r.code }),
        Settlement::TimedOut => json!("timed_out"),
        Settlement::Cancelled => json!("cancelled"),
    }
}

#[tokio::test]
async fn resolve_before_create_and_await_first_write_wins() {
    let h = harness(
        |r| {
            r.register(script(|ctx, _| {
                Box::pin(async move {
                    let _ = ctx.promise::<Value>("a", Deadline::None).await?;
                    let a = ctx.await_promise::<Value>("a", Deadline::None).await?;
                    let b = ctx.await_promise::<Value>("b", Deadline::None).await?;
                    Ok(json!([settlement_of(a), settlement_of(b)]))
                })
            }))
            .unwrap();
        },
        10_000,
    );
    let id = h.start::<Script>(&json!(null)).await;
    // Both settlements arrive before the run exists in the journal: the first write wins.
    assert_eq!(
        h.resolver.resolve(&id, "a", &json!(1), "t").await.unwrap(),
        ResolveOutcome::Settled
    );
    let rejection = crate::promise::Rejection {
        code: "no".into(),
        message: String::new(),
    };
    assert_eq!(
        h.resolver.reject(&id, "b", rejection, "t").await.unwrap(),
        ResolveOutcome::Settled
    );
    assert_eq!(
        h.resolver.resolve(&id, "a", &json!(2), "t").await.unwrap(),
        ResolveOutcome::Conflict(PromiseSettlement::Resolved(json!(1)))
    );
    assert_eq!(
        h.resolver.resolve(&id, "b", &json!(3), "t").await.unwrap(),
        ResolveOutcome::Conflict(PromiseSettlement::Rejected(crate::promise::Rejection {
            code: "no".into(),
            message: String::new(),
        }))
    );
    with_loop(
        &h,
        until(&h, id, status_is(RunStatus::Completed), "complete"),
    )
    .await;
    let r = h.run(id).await;
    assert_eq!(
        r.output,
        Some(json!([{ "resolved": 1 }, { "rejected": "no" }]))
    );
}

#[tokio::test]
async fn await_on_settled_promise_does_not_suspend() {
    let h = harness(
        |r| {
            r.register(script(|ctx, _| {
                Box::pin(async move {
                    let v = ctx.await_promise::<Value>("ready", Deadline::None).await?;
                    Ok(settlement_of(v))
                })
            }))
            .unwrap();
        },
        10_000,
    );
    let id = h.start::<Script>(&json!(null)).await;
    h.resolver
        .resolve(&id, "ready", &json!("go"), "t")
        .await
        .unwrap();
    with_loop(
        &h,
        until(&h, id, status_is(RunStatus::Completed), "complete"),
    )
    .await;
    let r = h.run(id).await;
    assert_eq!(r.output, Some(json!({ "resolved": "go" })));
    // One claim: the await returned the settlement in the same execution, never parking.
    assert_eq!((r.claim_count, r.reclaim_count), (1, 0));
    let e = &h.journal(id).await[0];
    assert_eq!(
        (e.kind, e.state),
        (EntryKind::PromiseAwait, EntryState::Completed)
    );
}

#[tokio::test]
async fn promise_deadline_times_out_by_polling_only() {
    let h = harness(
        |r| {
            r.register(script(|ctx, _| {
                Box::pin(async move {
                    let v = ctx
                        .await_promise::<Value>("approval", Deadline::After(5_000))
                        .await?;
                    Ok(settlement_of(v))
                })
            }))
            .unwrap();
        },
        10_000,
    );
    let id = h.start::<Script>(&json!(null)).await;
    with_loop(&h, async {
        until(
            &h,
            id,
            |r| r.wait_kind == Some(WaitKind::Promise),
            "park on the promise",
        )
        .await;
        until(&h, id, status_is(RunStatus::Completed), "time out").await;
    })
    .await;
    assert_eq!(h.run(id).await.output, Some(json!("timed_out")));
    let p = h.resolver.get(&id, "approval").await.unwrap().unwrap();
    assert_eq!(p.settlement, Some(PromiseSettlement::TimedOut));
    // A resolver that arrives late gets the deadline's settlement.
    assert_eq!(
        h.resolver
            .resolve(&id, "approval", &json!(1), "t")
            .await
            .unwrap(),
        ResolveOutcome::Conflict(PromiseSettlement::TimedOut)
    );
}

#[tokio::test]
async fn lock_held_across_sleep_fails_the_run() {
    let h = harness(
        |r| {
            r.register(script(|ctx, _| {
                Box::pin(async move {
                    let _held = ctx.lock("k").await?;
                    ctx.sleep("nap", 1_000).await?;
                    Ok(json!("unreachable"))
                })
            }))
            .unwrap();
        },
        10_000,
    );
    let id = h.start::<Script>(&json!(null)).await;
    with_loop(&h, until(&h, id, status_is(RunStatus::Failed), "fail")).await;
    let r = h.run(id).await;
    assert_eq!(r.failure.unwrap().code, "lock_held_across_suspend");
    assert_eq!(h.mem.lock_holder("k"), None, "termination released the key");
}

#[tokio::test]
async fn lock_hand_off_is_fifo_and_termination_releases() {
    let gate = Arc::new(Gate::default());
    let order: Arc<Mutex<Vec<String>>> = Arc::default();
    let (g, o) = (Arc::clone(&gate), Arc::clone(&order));
    let h = harness(
        move |r| {
            r.register(script(move |ctx, input| {
                let (g, o) = (Arc::clone(&g), Arc::clone(&o));
                Box::pin(async move {
                    let name = input.as_str().unwrap_or_default().to_owned();
                    let _held = ctx.lock("k").await?;
                    let who = name.clone();
                    ctx.step("work", &name, StepOptions::default(), move |_| {
                        let (g, o, who) = (Arc::clone(&g), Arc::clone(&o), who.clone());
                        async move {
                            if who == "a" {
                                g.pass().await;
                            }
                            o.lock().unwrap().push(who);
                            Ok::<_, AttemptError>(())
                        }
                    })
                    .await?
                    .map_err(|_| failed("work"))?;
                    // No unlock: the key is released when the run terminates (failed for `a`).
                    if name == "a" {
                        return Err(failed("holder_fails"));
                    }
                    Ok(json!(name))
                })
            }))
            .unwrap();
        },
        10_000,
    );
    let a = h.start::<Script>(&json!("a")).await;
    let b = h.start::<Script>(&json!("b")).await;
    let c = h.start::<Script>(&json!("c")).await;
    with_loop(&h, async {
        until(&h, c, |r| r.wait_kind == Some(WaitKind::Lock), "c waits").await;
        assert_eq!(h.mem.lock_waiters("k"), vec![b, c], "FIFO queue");
        assert_eq!(h.mem.lock_holder("k").map(|(r, _)| r), Some(a));
        gate.open.add_permits(1);
        until(&h, c, status_is(RunStatus::Completed), "c completes").await;
    })
    .await;
    assert_eq!(*order.lock().unwrap(), vec!["a", "b", "c"]);
    assert_eq!(h.run(a).await.status, RunStatus::Failed);
    assert_eq!(h.run(b).await.status, RunStatus::Completed);
    assert_eq!(h.mem.lock_holder("k"), None);
}

#[tokio::test]
async fn cancel_is_observed_at_the_next_park_or_operation() {
    let gate = Arc::new(Gate::default());
    let after = Arc::new(AtomicU32::new(0));
    let (g, n) = (Arc::clone(&gate), Arc::clone(&after));
    // Renewal every 2 s: the second run's cancel reaches it through renewal while its first step runs.
    let h = harness(
        move |r| {
            r.register(script(move |ctx, input| {
                let (g, n) = (Arc::clone(&g), Arc::clone(&n));
                Box::pin(async move {
                    ctx.step("first", &(), StepOptions::default(), move |_| {
                        let g = Arc::clone(&g);
                        async move {
                            g.pass().await;
                            Ok::<_, AttemptError>(())
                        }
                    })
                    .await?
                    .map_err(|_| failed("first"))?;
                    if input == json!("park") {
                        // A parking transition: the fence sees the committed cancel and does not park.
                        let _ = ctx.await_promise::<Value>("never", Deadline::None).await?;
                    }
                    // A step without a store write: the in-memory flag (set by renewal) stops it.
                    let n = Arc::clone(&n);
                    ctx.step("second", &(), StepOptions::default(), move |_| {
                        let n = Arc::clone(&n);
                        async move {
                            n.fetch_add(1, SeqCst);
                            Ok::<_, AttemptError>(())
                        }
                    })
                    .await?
                    .map_err(|_| failed("second"))?;
                    Ok(json!("done"))
                })
            }))
            .unwrap();
        },
        2_000,
    );
    let park = h.start::<Script>(&json!("park")).await;
    let op = h.start::<Script>(&json!("op")).await;
    with_loop(&h, async {
        for _ in 0..200 {
            if gate.entered.load(SeqCst) == 2 {
                break;
            }
            settle().await;
        }
        assert_eq!(gate.entered.load(SeqCst), 2);
        // `op`'s cancel reaches its execution through a renewal (2 s) while its first step runs.
        assert_eq!(
            h.admin.cancel(&op, "user").await.unwrap(),
            CancelOutcome::Requested
        );
        h.clock.advance_ms(2_500);
        settle().await;
        // `park`'s cancel commits after that renewal: only the fence of its next park can see it.
        assert_eq!(
            h.admin.cancel(&park, "user").await.unwrap(),
            CancelOutcome::Requested
        );
        gate.open.add_permits(2);
        until(&h, park, status_is(RunStatus::Cancelled), "park run").await;
        until(&h, op, status_is(RunStatus::Cancelled), "op run").await;
    })
    .await;
    assert_eq!(
        after.load(SeqCst),
        0,
        "no operation ran after the cancel was observed"
    );
    let p = h.resolver.get(&park, "never").await.unwrap().unwrap();
    assert_eq!(p.settlement, Some(PromiseSettlement::Cancelled));
    // The first steps' results were committed (no `Cancelled` outcome on that write).
    for id in [park, op] {
        assert_eq!(h.journal(id).await[0].state, EntryState::Completed);
    }
}

/// The parking operation a scenario ends with.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Park {
    Timer,
    Promise,
    Lock,
    Retry,
}

impl Park {
    const ALL: [Park; 4] = [Park::Timer, Park::Promise, Park::Lock, Park::Retry];

    fn name(self) -> &'static str {
        match self {
            Park::Timer => "timer",
            Park::Promise => "promise",
            Park::Lock => "lock",
            Park::Retry => "retry",
        }
    }

    fn wait_kind(self) -> WaitKind {
        match self {
            Park::Timer => WaitKind::Timer,
            Park::Promise => WaitKind::Promise,
            Park::Lock => WaitKind::Lock,
            Park::Retry => WaitKind::Retry,
        }
    }
}

/// `script` v1: an optional gated step (input `{"gate": true}`), then the park named by `{"park": …}`.
fn park_harness(gate: &Arc<Gate>) -> Harness {
    let g = Arc::clone(gate);
    harness(
        move |r| {
            r.register(script(move |ctx, input| {
                let g = Arc::clone(&g);
                Box::pin(async move {
                    if input["gate"] == json!(true) {
                        ctx.step("gate", &(), StepOptions::default(), move |_| {
                            let g = Arc::clone(&g);
                            async move {
                                g.pass().await;
                                Ok::<_, AttemptError>(())
                            }
                        })
                        .await?
                        .map_err(|_| failed("gate"))?;
                    }
                    match input["park"].as_str().unwrap_or_default() {
                        "timer" => ctx.sleep("t", 60_000).await?,
                        "promise" => {
                            let _ = ctx.await_promise::<Value>("p", Deadline::None).await?;
                        }
                        "lock" => {
                            let _k = ctx.lock("busy").await?;
                        }
                        _ => {
                            let opts = StepOptions {
                                retry: RetryPolicy {
                                    initial_backoff_ms: 60_000,
                                    ..RetryPolicy::default()
                                },
                                attempt_timeout_ms: None,
                            };
                            let _ = ctx
                                .step("flaky", &(), opts, |_| async {
                                    Err::<(), _>(AttemptError::retryable("down", "x"))
                                })
                                .await?;
                        }
                    }
                    Ok(json!("not cancelled"))
                })
            }))
            .unwrap();
        },
        10_000,
    )
}

/// Holds key `busy` with a run of another workflow, claimed and locked directly through the store.
async fn hold_busy(h: &Harness) -> RunId {
    let other = WorkflowKey::new("holder", 1).unwrap();
    let id = h
        .store
        .enqueue(EnqueueRequest {
            workflow: other.clone(),
            input: json!("holder"),
            run_id: None,
            idempotency_key: None,
            priority: 0,
            not_before_ms: None,
            labels: json!({}),
            parent: None,
            schedule: None,
        })
        .await
        .unwrap()
        .run_id();
    let c = h
        .store
        .claim(&WorkerId("holder".into()), &[other], 1, 3_600_000)
        .await
        .unwrap()
        .remove(0);
    let entry = crate::store::NewEntry {
        seq: 0,
        kind: EntryKind::LockAcquire,
        name: "busy".into(),
        input_hash: crate::canon::digest("lock_acquire", "busy", &json!("busy")),
        state: EntryState::Waiting,
        output: None,
        attempt: 0,
    };
    let out = h
        .store
        .lock_acquire(&c.lease, &[], entry, "busy")
        .await
        .unwrap();
    assert_eq!(out, crate::store::LockOutcome::Granted);
    id
}

#[tokio::test]
async fn cancel_before_each_park_returns_cancelled() {
    for kind in Park::ALL {
        let gate = Arc::new(Gate::default());
        let h = park_harness(&gate);
        if kind == Park::Lock {
            hold_busy(&h).await;
        }
        let id = h
            .start::<Script>(&json!({ "gate": true, "park": kind.name() }))
            .await;
        with_loop(&h, async {
            for _ in 0..200 {
                if gate.entered.load(SeqCst) == 1 {
                    break;
                }
                settle().await;
            }
            assert_eq!(gate.entered.load(SeqCst), 1, "{kind:?}");
            // The cancel commits while the run is running (no renewal delivers it: renewal is every 10 s).
            assert_eq!(
                h.admin.cancel(&id, "user").await.unwrap(),
                CancelOutcome::Requested
            );
            gate.open.add_permits(1);
            until(&h, id, status_is(RunStatus::Cancelled), kind.name()).await;
        })
        .await;
        let r = h.run(id).await;
        assert_eq!(
            r.claim_count, 1,
            "{kind:?}: finalized by the same execution"
        );
        assert_eq!(r.output, None, "{kind:?}");
        assert!(
            h.mem.lock_waiters("busy").is_empty(),
            "{kind:?}: no waiter row"
        );
        let last = h.journal(id).await.pop().unwrap();
        assert_ne!(
            last.state,
            EntryState::Completed,
            "{kind:?}: the park entry was not settled"
        );
    }
}

#[tokio::test]
async fn park_then_cancel_finalizes_each_kind() {
    for kind in Park::ALL {
        let gate = Arc::new(Gate::default());
        let h = park_harness(&gate);
        let holder = if kind == Park::Lock {
            Some(hold_busy(&h).await)
        } else {
            None
        };
        let id = h.start::<Script>(&json!({ "park": kind.name() })).await;
        with_loop(&h, async {
            until(
                &h,
                id,
                |r| r.wait_kind == Some(kind.wait_kind()),
                kind.name(),
            )
            .await;
            // The park committed first: cancel_run finds the run waiting and finalizes it directly.
            assert_eq!(
                h.admin.cancel(&id, "user").await.unwrap(),
                CancelOutcome::Finalized
            );
        })
        .await;
        let r = h.run(id).await;
        assert_eq!(
            (r.status, r.next_wake_at_ms, r.wait_kind),
            (RunStatus::Cancelled, None, None),
            "{kind:?}"
        );
        assert!(
            h.mem.lock_waiters("busy").is_empty(),
            "{kind:?}: waiter row deleted"
        );
        if let Some(holder) = holder {
            assert_eq!(h.mem.lock_holder("busy").map(|(r, _)| r), Some(holder));
        }
        if kind == Park::Promise {
            let p = h.resolver.get(&id, "p").await.unwrap().unwrap();
            assert_eq!(p.settlement, Some(PromiseSettlement::Cancelled));
        }
    }
}
