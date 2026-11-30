//! Context tests: accessors and poisoning on a detached context, and every §5 operation end to end through a
//! `Worker` over `MemJournal` (replay, determinism check, locals, cancellation fence, limits).

use std::sync::Arc;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU32, Ordering::SeqCst};

use serde_json::json;

use super::test_support::{Harness, Script, T0, drive, failed, script, step_hash};
use super::*;
use crate::ids::WorkerId;
use crate::inject::{Clock, Sleeper};
use crate::promise::Rejection;
use crate::retry::RetryPolicy;
use crate::state::RunStatus;
use crate::store::JournalStore;
use crate::workflow::{RunFailure, WorkflowError};

fn counter() -> Arc<AtomicU32> {
    Arc::new(AtomicU32::new(0))
}

fn step_fail(f: StepFailure) -> WorkflowError {
    WorkflowError::Failed(RunFailure::new("step_failed", &f.code).unwrap())
}

fn fast_retry(max_attempts: u32) -> StepOptions {
    StepOptions {
        retry: RetryPolicy {
            max_attempts,
            initial_backoff_ms: 10,
            max_backoff_ms: 10,
            multiplier_x100: 100,
            jitter_x100: 0,
        },
        attempt_timeout_ms: None,
    }
}

// ---- detached context: accessors, flags, poisoning ----

#[test]
fn accessors() {
    let ctx = WorkflowContext::detached_for_tests();
    assert_eq!(ctx.run_id(), &RunId(uuid::Uuid::from_u128(1)));
    assert_eq!(ctx.workflow().name, "test");
    assert_eq!(ctx.labels(), &json!({}));
    assert_eq!(ctx.scheduled_tick(), None);
    assert_eq!(ctx.attempt_info().claim_count, 1);
    assert!(ctx.held_locks().is_empty());
    assert!(!ctx.is_cancel_requested());
    assert!(format!("{ctx:?}").contains("WorkflowContext"));
}

#[test]
fn cancel_flag_poisons() {
    let mut ctx = WorkflowContext::detached_for_tests();
    assert_eq!(ctx.check_cancelled(), Ok(()));
    ctx.signals.request_cancel();
    assert!(ctx.is_cancel_requested());
    assert_eq!(ctx.check_cancelled(), Err(Interrupt::Cancelled));
    assert_eq!(ctx.now_ms(), Err(Interrupt::Cancelled), "poisoned");
    assert_eq!(ctx.recorded_interrupt(), Some(&Interrupt::Cancelled));
}

#[test]
fn lease_lost_flag_poisons() {
    let mut ctx = WorkflowContext::detached_for_tests();
    ctx.signals.lose_lease();
    assert_eq!(ctx.random_u64(), Err(Interrupt::LeaseLost));
    assert_eq!(ctx.new_id(), Err(Interrupt::LeaseLost));
}

#[test]
fn first_interrupt_wins() {
    let mut ctx = WorkflowContext::detached_for_tests();
    assert_eq!(ctx.poison(Interrupt::LeaseLost), Interrupt::LeaseLost);
    assert_eq!(ctx.poison(Interrupt::Cancelled), Interrupt::LeaseLost);
    assert_eq!(ctx.random_u64(), Err(Interrupt::LeaseLost));
}

#[tokio::test]
async fn locals_buffer_until_a_store_write() {
    let mut ctx = WorkflowContext::detached_for_tests();
    let now = ctx.now_ms().unwrap();
    assert_eq!(now, T0);
    let r = ctx.random_u64().unwrap();
    let id = ctx.new_id().unwrap();
    assert_ne!(id, uuid::Uuid::nil());
    assert_eq!(ctx.locals.len(), 3);
    assert_eq!(ctx.locals[1].output, Some(json!(r)));
    // The detached lease is unknown to the store: the first write is LeaseLost and poisons the context.
    assert_eq!(ctx.sleep("t", 5).await, Err(Interrupt::LeaseLost));
    assert_eq!(ctx.check_cancelled(), Err(Interrupt::LeaseLost));
    assert_eq!(
        ctx.take_locals().len(),
        4,
        "now, random, new_id and the sleep's now stay buffered"
    );
}

#[tokio::test]
async fn context_side_checks_are_fatal() {
    let mut ctx = WorkflowContext::detached_for_tests();
    let e = ctx
        .step("", &1, StepOptions::default(), |_s| async { Ok(1u8) })
        .await;
    assert_eq!(
        e,
        Err(Interrupt::Fatal(ZaaminError::InvalidName {
            what: "step_name"
        }))
    );

    let mut ctx = WorkflowContext::detached_for_tests();
    let opts = StepOptions {
        retry: RetryPolicy {
            max_attempts: 0,
            ..RetryPolicy::default()
        },
        attempt_timeout_ms: None,
    };
    let e = ctx.step("s", &1, opts, |_s| async { Ok(1u8) }).await;
    assert!(matches!(
        e,
        Err(Interrupt::Fatal(ZaaminError::InvalidRetryPolicy { .. }))
    ));

    let mut ctx = WorkflowContext::detached_for_tests();
    let e = ctx.promise::<u8>("zaamin:x", Deadline::None).await;
    assert_eq!(e, Err(Interrupt::Fatal(ZaaminError::ReservedName)));
    let mut ctx = WorkflowContext::detached_for_tests();
    let e = ctx.await_promise::<u8>("child:x", Deadline::None).await;
    assert_eq!(e, Err(Interrupt::Fatal(ZaaminError::ReservedName)));
    let mut ctx = WorkflowContext::detached_for_tests();
    let e = ctx.peek_promise::<u8>("").await;
    assert!(matches!(
        e,
        Err(Interrupt::Fatal(ZaaminError::InvalidName { .. }))
    ));
    let mut ctx = WorkflowContext::detached_for_tests();
    let e = ctx.lock(&"k".repeat(257)).await;
    assert!(matches!(
        e,
        Err(Interrupt::Fatal(ZaaminError::InvalidName { .. }))
    ));
    let mut ctx = WorkflowContext::detached_for_tests();
    let e = ctx.unlock(LockHandle { key: "k".into() }).await;
    assert_eq!(e, Err(Interrupt::Fatal(ZaaminError::LockNotHeld)));
    let mut ctx = WorkflowContext::detached_for_tests();
    let e = ctx.sleep_until("\u{7f}", 1).await;
    assert!(matches!(
        e,
        Err(Interrupt::Fatal(ZaaminError::InvalidName { .. }))
    ));
    let mut ctx = WorkflowContext::detached_for_tests();
    let e = ctx
        .enqueue_child::<Script>(&"c".repeat(251), &json!(1), ChildOptions::default())
        .await;
    assert!(matches!(
        e,
        Err(Interrupt::Fatal(ZaaminError::InvalidName { .. }))
    ));
    let mut ctx = WorkflowContext::detached_for_tests();
    let big = json!("x".repeat(1_048_577));
    let e = ctx
        .enqueue_child::<Script>("c", &big, ChildOptions::default())
        .await;
    assert!(matches!(
        e,
        Err(Interrupt::Fatal(ZaaminError::PayloadTooLarge { .. }))
    ));

    // Held locks are checked by the context before any store call.
    let mut ctx = WorkflowContext::detached_for_tests();
    ctx.held_locks.push("b".into());
    assert_eq!(
        ctx.lock("a").await,
        Err(Interrupt::Fatal(ZaaminError::LockOrderViolation))
    );
    let mut ctx = WorkflowContext::detached_for_tests();
    ctx.held_locks.push("b".into());
    assert_eq!(
        ctx.lock("b").await,
        Err(Interrupt::Fatal(ZaaminError::LockReentry))
    );
    let mut ctx = WorkflowContext::detached_for_tests();
    ctx.held_locks.push("b".into());
    assert_eq!(
        ctx.sleep("t", 1).await,
        Err(Interrupt::Fatal(ZaaminError::LockHeldAcrossSuspend))
    );
    let mut ctx = WorkflowContext::detached_for_tests();
    ctx.held_locks.push("b".into());
    assert_eq!(
        ctx.await_promise::<u8>("p", Deadline::None).await,
        Err(Interrupt::Fatal(ZaaminError::LockHeldAcrossSuspend))
    );
}

/// A step input that is `Send` but not `Sync`: the step future is still `Send` (input encoded at call time).
struct NotSync(std::cell::Cell<u8>);

impl Serialize for NotSync {
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_u8(self.0.get())
    }
}

/// Every operation is usable from a `Workflow::run` body, whose future `async_trait` requires to be `Send`.
struct AllOps;

#[async_trait::async_trait]
impl Workflow for AllOps {
    type Input = String;
    type Output = u64;
    const NAME: &'static str = "all_ops";
    const VERSION: u32 = 1;

    async fn run(&self, ctx: &mut WorkflowContext, input: String) -> Result<u64, WorkflowError> {
        let shared = Arc::new(input.clone());
        let a = ctx
            .step("a", &input, StepOptions::default(), |s: StepCtx| {
                let shared = Arc::clone(&shared);
                async move { Ok::<_, AttemptError>(shared.len() as u64 + u64::from(s.attempt)) }
            })
            .await?
            .unwrap_or(0);
        let ns = NotSync(std::cell::Cell::new(1));
        let _ = ctx
            .step("ns", &ns, StepOptions::default(), |_s| async { Ok(0u8) })
            .await?;
        let b = ctx
            .step_at_most_once("b", &a, AmoOptions::default(), |_s| async { Ok(1u64) })
            .await?
            .unwrap_or(0);
        let _h: PromiseHandle<bool> = ctx.promise("p", Deadline::After(1_000)).await?;
        let _s: Settlement<bool> = ctx.await_promise("p", Deadline::None).await?;
        let _p: Option<Settlement<bool>> = ctx.peek_promise("p").await?;
        ctx.sleep("t", 5).await?;
        ctx.sleep_until("t2", 10).await?;
        let now = ctx.now_ms()?;
        let r = ctx.random_u64()?;
        let _id = ctx.new_id()?;
        let l = ctx.lock("k").await?;
        ctx.unlock(l).await?;
        ctx.check_cancelled()?;
        let c = ctx
            .enqueue_child::<AllOps>("c", &input, ChildOptions::default())
            .await?;
        let _cs = ctx.await_child(&c, Deadline::At(now)).await?;
        Ok(a + b + r)
    }
}

#[tokio::test]
async fn all_ops_future_is_send_and_poisoning_holds() {
    fn assert_send<T: Send>(_: &T) {}
    let mut ctx = WorkflowContext::detached_for_tests();
    let fut = AllOps.run(&mut ctx, "x".into());
    assert_send(&fut);
    assert_eq!(
        fut.await,
        Err(WorkflowError::Interrupt(Interrupt::LeaseLost))
    );
    // Poisoned: every later operation returns the same interrupt.
    assert_eq!(ctx.sleep("t", 1).await, Err(Interrupt::LeaseLost));
    assert_eq!(ctx.lock("k").await, Err(Interrupt::LeaseLost));
}

// ---- steps ----

#[tokio::test]
async fn step_result_replayed_not_rerun() {
    let calls = counter();
    let c = Arc::clone(&calls);
    let h = Harness::new(|r| {
        r.register(script(move |ctx, input| {
            let c = Arc::clone(&c);
            Box::pin(async move {
                let v: u64 = ctx
                    .step("a", &input, StepOptions::default(), |s| {
                        let c = Arc::clone(&c);
                        async move {
                            assert_eq!(s.attempt, 1);
                            assert_eq!(s.idempotency_key, idempotency_key(&s.run_id, 0));
                            c.fetch_add(1, SeqCst);
                            Ok::<_, AttemptError>(7)
                        }
                    })
                    .await?
                    .map_err(step_fail)?;
                let Settlement::Resolved(x) =
                    ctx.await_promise::<u64>("go", Deadline::None).await?
                else {
                    return Err(failed("not_resolved"));
                };
                Ok(json!(v + x))
            })
        }))
        .unwrap();
    });
    let id = h.start::<Script>(&json!(1)).await;
    h.pass().await;
    assert_eq!(h.run(id).await.status, RunStatus::Waiting);
    h.resolver.resolve(&id, "go", &3u64, "test").await.unwrap();
    h.pass().await;
    let r = h.run(id).await;
    assert_eq!(
        (r.status, r.output),
        (RunStatus::Completed, Some(json!(10)))
    );
    assert_eq!(calls.load(SeqCst), 1, "G1: committed step never re-runs");
    let j = h.journal(id).await;
    assert_eq!(j[0].kind, EntryKind::Step);
    assert_eq!(j[0].input_hash, step_hash(EntryKind::Step, "a", &json!(1)));
}

#[tokio::test]
async fn step_terminal_failure_and_exhausted_retries_are_recorded() {
    let calls = counter();
    let c = Arc::clone(&calls);
    let h = Harness::new(|r| {
        r.register(script(move |ctx, _input| {
            let c = Arc::clone(&c);
            Box::pin(async move {
                let t = ctx
                    .step("t", &(), StepOptions::default(), |_s| async {
                        Err::<u8, _>(AttemptError::terminal("bad_input", "no"))
                    })
                    .await?;
                let e = ctx
                    .step("r", &(), fast_retry(3), |_s| {
                        let c = Arc::clone(&c);
                        async move {
                            c.fetch_add(1, SeqCst);
                            Err::<u8, _>(AttemptError::retryable("busy", "later"))
                        }
                    })
                    .await?;
                ctx.sleep("t1", 1_000).await?;
                Ok(json!([t.unwrap_err(), e.unwrap_err()]))
            })
        }))
        .unwrap();
    });
    let id = h.start::<Script>(&json!(null)).await;
    h.pass().await;
    assert_eq!(calls.load(SeqCst), 3, "max_attempts = 3, inline backoff");
    let j = h.journal(id).await;
    assert_eq!(
        (j[0].state, j[1].state),
        (EntryState::Failed, EntryState::Failed)
    );
    assert_eq!(j[1].attempt, 3);
    h.clock.advance_ms(1_000);
    h.pass().await;
    let r = h.run(id).await;
    assert_eq!(r.status, RunStatus::Completed);
    let out = r.output.unwrap();
    assert_eq!(out[0]["code"], "bad_input");
    assert_eq!(out[0]["attempts"], 1);
    assert_eq!(
        (out[1]["code"].clone(), out[1]["attempts"].clone()),
        (json!("busy"), json!(3))
    );
    assert_eq!(calls.load(SeqCst), 3, "failures are replayed, not retried");
}

#[tokio::test]
async fn retry_parks_and_resumes_with_next_attempt() {
    let attempts = Arc::new(Mutex::new(Vec::new()));
    let a = Arc::clone(&attempts);
    let h = Harness::with_config(
        |r| {
            r.register(script(move |ctx, _input| {
                let a = Arc::clone(&a);
                Box::pin(async move {
                    let opts = StepOptions {
                        retry: RetryPolicy {
                            jitter_x100: 0,
                            ..RetryPolicy::default()
                        },
                        attempt_timeout_ms: None,
                    };
                    let v = ctx
                        .step("s", &(), opts, |s| {
                            let a = Arc::clone(&a);
                            async move {
                                a.lock()
                                    .unwrap()
                                    .push((s.attempt, s.idempotency_key.clone()));
                                if s.attempt < 3 {
                                    Err(AttemptError::Retryable {
                                        code: "busy".into(),
                                        message: "m".into(),
                                        retry_after_ms: (s.attempt == 2).then_some(5_000),
                                    })
                                } else {
                                    Ok(s.attempt)
                                }
                            }
                        })
                        .await?
                        .map_err(step_fail)?;
                    Ok(json!(v))
                })
            }))
            .unwrap();
        },
        |c| c.inline_backoff_max_ms = 0,
    );
    let id = h.start::<Script>(&json!(null)).await;
    h.pass().await;
    let r = h.run(id).await;
    assert_eq!(
        (r.status, r.wait_kind),
        (RunStatus::Waiting, Some(crate::state::WaitKind::Retry))
    );
    assert_eq!(r.next_wake_at_ms, Some(T0 + 1_000));
    h.clock.advance_ms(999);
    assert_eq!(h.pass().await.claimed, 0, "not due before retry_at");
    h.clock.advance_ms(1);
    h.pass().await;
    let r = h.run(id).await;
    assert_eq!(
        r.next_wake_at_ms,
        Some(T0 + 1_000 + 5_000),
        "retry_after_ms replaces the backoff"
    );
    h.clock.advance_ms(5_000);
    h.pass().await;
    let r = h.run(id).await;
    assert_eq!((r.status, r.output), (RunStatus::Completed, Some(json!(3))));
    let seen = attempts.lock().unwrap().clone();
    assert_eq!(seen.iter().map(|x| x.0).collect::<Vec<_>>(), vec![1, 2, 3]);
    assert!(
        seen.iter().all(|x| x.1 == seen[0].1),
        "G2: stable idempotency key"
    );
}

#[tokio::test]
async fn panic_and_timeout_in_step_are_retried() {
    let h = Harness::new(|r| {
        r.register(script(|ctx, _input| {
            Box::pin(async move {
                let p = ctx
                    .step("p", &(), fast_retry(2), |s| async move {
                        assert!(s.attempt > 1, "first attempt panics");
                        Ok::<_, AttemptError>(1u8)
                    })
                    .await?;
                let opts = StepOptions {
                    attempt_timeout_ms: Some(50),
                    ..fast_retry(2)
                };
                let t = ctx
                    .step("t", &(), opts, |s| async move {
                        if s.attempt == 1 {
                            std::future::pending::<()>().await;
                        }
                        Ok::<_, AttemptError>(2u8)
                    })
                    .await?;
                let never = ctx
                    .step(
                        "n",
                        &(),
                        StepOptions {
                            attempt_timeout_ms: Some(5),
                            ..fast_retry(1)
                        },
                        |_s| async { std::future::pending::<Result<u8, AttemptError>>().await },
                    )
                    .await?;
                Ok(json!([p.unwrap(), t.unwrap(), never.unwrap_err().code]))
            })
        }))
        .unwrap();
    });
    let id = h.start::<Script>(&json!(null)).await;
    h.pass().await;
    let r = h.run(id).await;
    assert_eq!(r.output, Some(json!([1, 2, "timeout"])), "{r:?}");
}

#[tokio::test]
async fn step_output_too_large_is_a_terminal_failure() {
    let h = Harness::with_config(
        |r| {
            r.register(script(|ctx, _input| {
                Box::pin(async move {
                    let s = ctx
                        .step("big", &(), StepOptions::default(), |_s| async {
                            Ok::<_, AttemptError>("x".repeat(64))
                        })
                        .await?;
                    let a = ctx
                        .step_at_most_once("big2", &(), AmoOptions::default(), |_s| async {
                            Ok::<_, AttemptError>("y".repeat(64))
                        })
                        .await?;
                    let StepError::Failed(a) = a.unwrap_err() else {
                        return Err(failed("indeterminate"));
                    };
                    Ok(json!([s.unwrap_err().code, a.code]))
                })
            }))
            .unwrap();
        },
        |c| c.payload_max_bytes = 48,
    );
    let id = h.start::<Script>(&json!(null)).await;
    h.pass().await;
    let r = h.run(id).await;
    assert_eq!(
        r.output,
        Some(json!(["payload_too_large", "payload_too_large"]))
    );
}

#[tokio::test]
async fn lock_held_retry_backs_off_inline() {
    let h = Harness::with_config(
        |r| {
            r.register(script(|ctx, _input| {
                Box::pin(async move {
                    let l = ctx.lock("k").await?;
                    let v = ctx
                        .step("s", &(), StepOptions::default(), |s| async move {
                            if s.attempt == 1 {
                                Err(AttemptError::retryable("busy", "m"))
                            } else {
                                Ok(s.attempt)
                            }
                        })
                        .await?
                        .map_err(step_fail)?;
                    ctx.unlock(l).await?;
                    Ok(json!(v))
                })
            }))
            .unwrap();
        },
        |c| c.inline_backoff_max_ms = 0,
    );
    let id = h.start::<Script>(&json!(null)).await;
    h.pass().await;
    let r = h.run(id).await;
    assert_eq!((r.status, r.output), (RunStatus::Completed, Some(json!(2))));
}

// ---- at-most-once ----

#[tokio::test]
async fn amo_records_result_failure_and_indeterminate() {
    let calls = counter();
    let c = Arc::clone(&calls);
    let h = Harness::new(|r| {
        r.register(script(move |ctx, _input| {
            let c = Arc::clone(&c);
            Box::pin(async move {
                let ok = ctx
                    .step_at_most_once("ok", &1, AmoOptions::default(), |_s| {
                        c.fetch_add(1, SeqCst);
                        async { Ok::<_, AttemptError>(5u8) }
                    })
                    .await?;
                let err = ctx
                    .step_at_most_once("err", &2, AmoOptions::default(), |_s| async {
                        Err::<u8, _>(AttemptError::retryable("nope", "m"))
                    })
                    .await?;
                let panicked = ctx
                    .step_at_most_once(
                        "panic",
                        &3,
                        AmoOptions::default(),
                        |_s| -> std::future::Ready<Result<u8, AttemptError>> {
                            panic!("effect blew up")
                        },
                    )
                    .await?;
                let timed_out = ctx
                    .step_at_most_once(
                        "slow",
                        &4,
                        AmoOptions {
                            timeout_ms: Some(10),
                        },
                        |_s| std::future::pending::<Result<u8, AttemptError>>(),
                    )
                    .await?;
                ctx.sleep("t", 100).await?;
                Ok(json!({
                    "ok": ok.unwrap(),
                    "err": err.unwrap_err(),
                    "panic": panicked.unwrap_err(),
                    "slow": timed_out.unwrap_err(),
                }))
            })
        }))
        .unwrap();
    });
    let id = h.start::<Script>(&json!(null)).await;
    h.pass().await;
    let j = h.journal(id).await;
    let states: Vec<_> = j
        .iter()
        .filter(|e| e.kind == EntryKind::StepAmo)
        .map(|e| e.state)
        .collect();
    assert_eq!(
        states,
        vec![
            EntryState::Completed,
            EntryState::Failed,
            EntryState::Indeterminate,
            EntryState::Indeterminate
        ]
    );
    h.clock.advance_ms(100);
    h.pass().await;
    let r = h.run(id).await;
    assert_eq!(r.status, RunStatus::Completed);
    let out = r.output.unwrap();
    assert_eq!(out["ok"], 5);
    assert_eq!(out["err"]["Failed"]["code"], "nope");
    assert_eq!(out["panic"]["Indeterminate"]["seq"], 2);
    assert_eq!(out["panic"]["Indeterminate"]["started_at_ms"], T0);
    assert_eq!(out["slow"]["Indeterminate"]["step"], "slow");
    assert_eq!(calls.load(SeqCst), 1, "G3");
}

#[tokio::test]
async fn amo_marker_without_result_replays_indeterminate() {
    let calls = counter();
    let c = Arc::clone(&calls);
    let h = Harness::new(|r| {
        r.register(script(move |ctx, _input| {
            let c = Arc::clone(&c);
            Box::pin(async move {
                let r = ctx
                    .step_at_most_once("send", &"mail", AmoOptions::default(), |_s| {
                        c.fetch_add(1, SeqCst);
                        async { Ok::<_, AttemptError>(1u8) }
                    })
                    .await?;
                Ok(json!(r.unwrap_err()))
            })
        }))
        .unwrap();
    });
    let id = h.start::<Script>(&json!(null)).await;
    // A worker that crashes right after committing the start marker.
    let zombie = WorkerId("zombie".into());
    let claimed = h
        .store
        .claim(&zombie, &h.registry.keys(), 1, 30_000)
        .await
        .unwrap()
        .remove(0);
    let marker = NewEntry {
        seq: 0,
        kind: EntryKind::StepAmo,
        name: "send".into(),
        input_hash: step_hash(EntryKind::StepAmo, "send", &json!("mail")),
        state: EntryState::Started,
        output: None,
        attempt: 0,
    };
    h.store
        .record_step_started(&claimed.lease, &[], marker)
        .await
        .unwrap();
    h.clock.advance_ms(30_000);
    h.pass().await;
    let r = h.run(id).await;
    assert_eq!(r.status, RunStatus::Completed);
    assert_eq!(r.reclaim_count, 1);
    assert_eq!(r.output.unwrap()["Indeterminate"]["started_at_ms"], T0);
    assert_eq!(calls.load(SeqCst), 0, "never invoked after a marker");
    assert_eq!(h.journal(id).await[0].state, EntryState::Indeterminate);
}

// ---- promises ----

#[tokio::test]
async fn promise_resolve_before_create_and_peek() {
    let h = Harness::new(|r| {
        r.register(script(|ctx, _input| {
            Box::pin(async move {
                let early: Option<Settlement<String>> = ctx.peek_promise("early").await?;
                let none: Option<Settlement<String>> = ctx.peek_promise("missing").await?;
                let hd: PromiseHandle<String> = ctx.promise("early", Deadline::At(T0 + 10)).await?;
                let s: Settlement<String> = ctx.await_promise("early", Deadline::None).await?;
                Ok(json!([
                    matches!(early, Some(Settlement::Resolved(ref v)) if v == "yes"),
                    none.is_none(),
                    hd.deadline_at_ms,
                    matches!(s, Settlement::Resolved(ref v) if v == "yes"),
                ]))
            })
        }))
        .unwrap();
    });
    let id = h.start::<Script>(&json!(null)).await;
    h.resolver
        .resolve(&id, "early", &"yes", "test")
        .await
        .unwrap();
    h.pass().await;
    let r = h.run(id).await;
    assert_eq!(r.output, Some(json!([true, true, T0 + 10, true])));
}

#[tokio::test]
async fn promise_deadline_after_is_journaled_and_times_out() {
    let deadlines = Arc::new(Mutex::new(Vec::new()));
    let d = Arc::clone(&deadlines);
    let h = Harness::new(|r| {
        r.register(script(move |ctx, _input| {
            let d = Arc::clone(&d);
            Box::pin(async move {
                let hd: PromiseHandle<u8> = ctx.promise("p", Deadline::After(500)).await?;
                d.lock().unwrap().push(hd.deadline_at_ms);
                let s: Settlement<u8> = ctx.await_promise("p", Deadline::After(10_000)).await?;
                Ok(json!(matches!(s, Settlement::TimedOut)))
            })
        }))
        .unwrap();
    });
    h.wake.set_drop_hints(true);
    let id = h.start::<Script>(&json!(null)).await;
    h.pass().await;
    let r = h.run(id).await;
    assert_eq!(
        (r.status, r.next_wake_at_ms),
        (RunStatus::Waiting, Some(T0 + 500)),
        "deadlines shrink"
    );
    h.clock.advance_ms(500);
    h.pass().await;
    let r = h.run(id).await;
    assert_eq!(
        (r.status, r.output),
        (RunStatus::Completed, Some(json!(true)))
    );
    assert_eq!(
        *deadlines.lock().unwrap(),
        vec![Some(T0 + 500), Some(T0 + 500)],
        "replayed handle is identical"
    );
    let kinds: Vec<_> = h.journal(id).await.iter().map(|e| e.kind).collect();
    assert_eq!(
        kinds,
        vec![
            EntryKind::Now,
            EntryKind::PromiseCreate,
            EntryKind::Now,
            EntryKind::PromiseAwait
        ]
    );
}

#[tokio::test]
async fn promise_rejection_and_decode_failure() {
    let h = Harness::new(|r| {
        r.register(script(|ctx, input| {
            Box::pin(async move {
                if input == json!("reject") {
                    let s: Settlement<u8> = ctx.await_promise("p", Deadline::None).await?;
                    let Settlement::Rejected(r) = s else {
                        return Err(failed("not_rejected"));
                    };
                    return Ok(json!(r.code));
                }
                let _: Settlement<u8> = ctx.await_promise("p", Deadline::None).await?;
                Ok(json!("unreachable"))
            })
        }))
        .unwrap();
    });
    let a = h.start::<Script>(&json!("reject")).await;
    let b = h.start::<Script>(&json!("decode")).await;
    let rej = Rejection {
        code: "denied".into(),
        message: "no".into(),
    };
    h.resolver.reject(&a, "p", rej, "test").await.unwrap();
    h.resolver
        .resolve(&b, "p", &"not a number", "test")
        .await
        .unwrap();
    h.pass().await;
    assert_eq!(h.run(a).await.output, Some(json!("denied")));
    let rb = h.run(b).await;
    assert_eq!(rb.status, RunStatus::Failed);
    assert_eq!(rb.failure.unwrap().code, "promise_decode");
}

// ---- timers ----

#[tokio::test]
async fn timer_wake_time_is_journaled_once() {
    let h = Harness::new(|r| {
        r.register(script(|ctx, _input| {
            Box::pin(async move {
                ctx.sleep_until("past", T0 - 1).await?;
                ctx.sleep("nap", 1_000).await?;
                Ok(json!(ctx.now_ms()?))
            })
        }))
        .unwrap();
    });
    h.wake.set_drop_hints(true);
    let id = h.start::<Script>(&json!(null)).await;
    h.pass().await;
    let r = h.run(id).await;
    assert_eq!(
        (r.status, r.next_wake_at_ms),
        (RunStatus::Waiting, Some(T0 + 1_000))
    );
    // Claimed late: the wake time is read from the journal, not recomputed from the new now.
    h.clock.advance_ms(5_000);
    h.pass().await;
    let r = h.run(id).await;
    assert_eq!(
        (r.status, r.output),
        (RunStatus::Completed, Some(json!(T0 + 5_000)))
    );
    let j = h.journal(id).await;
    assert_eq!(j[0].state, EntryState::Fired);
    assert_eq!(j[2].wake_at_ms, Some(T0 + 1_000));
    assert_eq!(j[2].state, EntryState::Fired);
}

// ---- journaled values ----

#[tokio::test]
async fn journaled_values_replay_identically() {
    let seen = Arc::new(Mutex::new(Vec::new()));
    let s = Arc::clone(&seen);
    let h = Harness::new(|r| {
        r.register(script(move |ctx, _input| {
            let s = Arc::clone(&s);
            Box::pin(async move {
                let v = json!([ctx.now_ms()?, ctx.random_u64()?, ctx.new_id()?.to_string()]);
                s.lock().unwrap().push(v.clone());
                let _: Settlement<u8> = ctx.await_promise("go", Deadline::None).await?;
                Ok(v)
            })
        }))
        .unwrap();
    });
    let id = h.start::<Script>(&json!(null)).await;
    h.pass().await;
    h.clock.advance_ms(777);
    h.resolver.resolve(&id, "go", &1u8, "test").await.unwrap();
    h.pass().await;
    let seen = seen.lock().unwrap().clone();
    assert_eq!(seen.len(), 2);
    assert_eq!(seen[0], seen[1]);
    assert_eq!(h.run(id).await.output, Some(seen[0].clone()));
}

// ---- determinism check ----

/// A body that changes behaviour when `switch` is set, to simulate a code change between executions.
fn switching(switch: Arc<AtomicU32>) -> Script {
    script(move |ctx, _input| {
        let sw = switch.load(SeqCst);
        Box::pin(async move {
            match sw {
                0 => {
                    let _ = ctx
                        .step("a", &1, StepOptions::default(), |_s| async { Ok(1u8) })
                        .await?;
                    let _ = ctx.now_ms()?;
                }
                1 => {
                    let _ = ctx
                        .step("b", &1, StepOptions::default(), |_s| async { Ok(1u8) })
                        .await?;
                }
                2 => {
                    let _ = ctx
                        .step("a", &2, StepOptions::default(), |_s| async { Ok(1u8) })
                        .await?;
                }
                3 => {
                    let _ = ctx
                        .step("a", &1, StepOptions::default(), |_s| async { Ok(1u8) })
                        .await?;
                    let _ = ctx.random_u64()?;
                }
                _ => {
                    let _ = ctx
                        .step("a", &1, StepOptions::default(), |_s| async { Ok(1u8) })
                        .await?;
                    let _ = ctx.now_ms()?;
                    return Ok(json!("short"));
                }
            }
            let _: Settlement<u8> = ctx.await_promise("go", Deadline::None).await?;
            Ok(json!("done"))
        })
    })
}

#[tokio::test]
async fn determinism_violations_park_nondeterministic() {
    // (switch value, violating seq, has requested fingerprint)
    for (sw, seq, requested) in [(1, 0, true), (2, 0, true), (3, 1, true), (4, 2, false)] {
        let switch = Arc::new(AtomicU32::new(0));
        let h = Harness::new(|r| r.register(switching(Arc::clone(&switch))).unwrap());
        let id = h.start::<Script>(&json!(null)).await;
        h.pass().await;
        assert_eq!(h.run(id).await.status, RunStatus::Waiting);
        switch.store(sw, SeqCst);
        h.resolver.resolve(&id, "go", &1u8, "test").await.unwrap();
        h.pass().await;
        let r = h.run(id).await;
        assert_eq!(r.status, RunStatus::Nondeterministic, "switch {sw}");
        let Some(BlockReason::DeterminismViolation(v)) = r.block_reason() else {
            panic!("no block reason: {r:?}");
        };
        assert_eq!(
            (v.seq, v.requested.is_some(), v.recorded.is_some()),
            (seq, requested, true),
            "switch {sw}"
        );
    }
}

#[tokio::test]
async fn swallowed_interrupt_still_suspends() {
    let h = Harness::new(|r| {
        r.register(script(|ctx, _input| {
            Box::pin(async move {
                let first = ctx.sleep("t", 1_000).await;
                let later = ctx.now_ms();
                Ok(json!([first.is_err(), later == first.map(|()| 0)]))
            })
        }))
        .unwrap();
    });
    let id = h.start::<Script>(&json!(null)).await;
    h.pass().await;
    assert_eq!(
        h.run(id).await.status,
        RunStatus::Waiting,
        "the recorded interrupt wins over Ok"
    );
}

// ---- locks ----

#[tokio::test]
async fn lock_contention_hands_off_fifo() {
    let order = Arc::new(Mutex::new(Vec::new()));
    let o = Arc::clone(&order);
    let h = Harness::new(|r| {
        r.register(script(move |ctx, input| {
            let o = Arc::clone(&o);
            Box::pin(async move {
                let l = ctx.lock("k").await?;
                assert_eq!(ctx.held_locks(), ["k".to_owned()]);
                let me = input.clone();
                let _ = ctx
                    .step("work", &input, fast_retry(2), |s| {
                        let o = Arc::clone(&o);
                        let me = me.clone();
                        async move {
                            if s.attempt == 1 && me == json!("a") {
                                return Err(AttemptError::retryable("busy", "m"));
                            }
                            o.lock().unwrap().push(me);
                            Ok(1u8)
                        }
                    })
                    .await?;
                ctx.unlock(l).await?;
                Ok(input)
            })
        }))
        .unwrap();
    });
    let a = h.start::<Script>(&json!("a")).await;
    let b = h.start::<Script>(&json!("b")).await;
    h.pass().await;
    assert_eq!(h.run(a).await.status, RunStatus::Completed);
    assert_eq!(
        h.run(b).await.status,
        RunStatus::Queued,
        "handed the lock and requeued"
    );
    h.pass().await;
    assert_eq!(h.run(b).await.status, RunStatus::Completed);
    assert_eq!(*order.lock().unwrap(), vec![json!("a"), json!("b")]);
}

#[tokio::test]
async fn lock_misuse_fails_the_run() {
    let h = Harness::new(|r| {
        r.register(script(|ctx, input| {
            Box::pin(async move {
                let l = ctx.lock("b").await?;
                match input.as_str() {
                    Some("order") => {
                        ctx.lock("a").await?;
                    }
                    Some("sleep") => ctx.sleep("t", 1).await?,
                    _ => {
                        let _: Settlement<u8> = ctx.await_promise("p", Deadline::None).await?;
                    }
                }
                ctx.unlock(l).await?;
                Ok(json!(null))
            })
        }))
        .unwrap();
    });
    let mut ids = Vec::new();
    for case in ["order", "sleep", "await"] {
        ids.push((case, h.start::<Script>(&json!(case)).await));
        h.pass().await;
    }
    for (case, id) in ids {
        let r = h.run(id).await;
        assert_eq!(r.status, RunStatus::Failed, "{case}");
        let code = r.failure.unwrap().code;
        let want = if case == "order" {
            "lock_order_violation"
        } else {
            "lock_held_across_suspend"
        };
        assert_eq!(code, want);
        assert!(h.mem.lock_holder("b").is_none(), "released on failure");
    }
}

// ---- cancellation ----

#[tokio::test]
async fn cancel_requested_during_step_is_observed_at_next_park() {
    let store_slot: Arc<Mutex<Option<Arc<dyn JournalStore>>>> = Arc::new(Mutex::new(None));
    let slot = Arc::clone(&store_slot);
    let h = Harness::new(|r| {
        r.register(script(move |ctx, input| {
            let slot = Arc::clone(&slot);
            Box::pin(async move {
                let run = *ctx.run_id();
                let _ = ctx
                    .step("s", &(), StepOptions::default(), |_s| {
                        let store = slot.lock().unwrap().clone().unwrap();
                        async move {
                            store.cancel_run(&run, "test").await.unwrap();
                            Ok(1u8)
                        }
                    })
                    .await?;
                match input.as_str() {
                    Some("timer") => ctx.sleep("t", 1_000).await?,
                    Some("promise") => {
                        let _: Settlement<u8> = ctx.await_promise("p", Deadline::None).await?;
                    }
                    Some("amo") => {
                        let _ = ctx
                            .step_at_most_once("x", &(), AmoOptions::default(), |_s| async {
                                Ok(1u8)
                            })
                            .await?;
                    }
                    Some("retry") => {
                        let opts = StepOptions {
                            retry: RetryPolicy {
                                jitter_x100: 0,
                                ..RetryPolicy::default()
                            },
                            attempt_timeout_ms: None,
                        };
                        let _ = ctx
                            .step("r", &(), opts, |_s| async {
                                Err::<u8, _>(AttemptError::retryable("busy", "m"))
                            })
                            .await?;
                    }
                    _ => {
                        ctx.lock("held").await?;
                    }
                }
                Ok(json!("not cancelled"))
            })
        }))
        .unwrap();
    });
    *store_slot.lock().unwrap() = Some(Arc::clone(&h.store));
    h.wake.set_drop_hints(true);
    for case in ["timer", "promise", "amo", "retry"] {
        let id = h.start::<Script>(&json!(case)).await;
        h.pass().await;
        let r = h.run(id).await;
        assert_eq!(r.status, RunStatus::Cancelled, "{case}: {r:?}");
        if case == "amo" {
            assert!(
                h.journal(id)
                    .await
                    .iter()
                    .all(|e| e.kind != EntryKind::StepAmo),
                "no marker"
            );
        }
    }
}

#[tokio::test]
async fn cancel_signal_reaches_step_closure_via_renewal() {
    let store_slot: Arc<Mutex<Option<Arc<dyn JournalStore>>>> = Arc::new(Mutex::new(None));
    let slot = Arc::clone(&store_slot);
    let h = Harness::new(|r| {
        r.register(script(move |ctx, _input| {
            let slot = Arc::clone(&slot);
            Box::pin(async move {
                let run = *ctx.run_id();
                let v = ctx
                    .step_at_most_once("effect", &(), AmoOptions::default(), |s| {
                        let store = slot.lock().unwrap().clone().unwrap();
                        async move {
                            store.cancel_run(&run, "test").await.unwrap();
                            s.cancel.cancelled().await;
                            Ok::<_, AttemptError>("stopped".to_owned())
                        }
                    })
                    .await?;
                assert!(ctx.is_cancel_requested());
                ctx.check_cancelled()?;
                Ok(json!(v.unwrap()))
            })
        }))
        .unwrap();
    });
    *store_slot.lock().unwrap() = Some(Arc::clone(&h.store));
    let id = h.start::<Script>(&json!(null)).await;
    h.pass().await;
    let r = h.run(id).await;
    assert_eq!(r.status, RunStatus::Cancelled);
    let j = h.journal(id).await;
    assert_eq!(
        (j[0].state, j[0].output.clone()),
        (EntryState::Completed, Some(json!("stopped")))
    );
}

// ---- children ----

struct Child;

#[async_trait::async_trait]
impl Workflow for Child {
    type Input = u32;
    type Output = u32;
    const NAME: &'static str = "child";
    const VERSION: u32 = 1;

    async fn run(&self, ctx: &mut WorkflowContext, input: u32) -> Result<u32, WorkflowError> {
        assert!(ctx.labels()["from"] == "parent");
        if input == 0 {
            return Err(failed("zero"));
        }
        Ok(input * 2)
    }
}

#[tokio::test]
async fn child_completion_and_failure_settle_parent_promises() {
    let h = Harness::new(|r| {
        r.register(Child).unwrap();
        r.register(script(|ctx, input| {
            Box::pin(async move {
                let n = u32::try_from(input.as_u64().unwrap()).unwrap();
                let opts = ChildOptions {
                    labels: json!({"from": "parent"}),
                    ..ChildOptions::default()
                };
                let c = ctx.enqueue_child::<Child>("c", &n, opts).await?;
                let s = ctx.await_child(&c, Deadline::None).await?;
                Ok(match s {
                    Settlement::Resolved(v) => json!(v),
                    Settlement::Rejected(r) => json!(r.code),
                    _ => json!("other"),
                })
            })
        }))
        .unwrap();
    });
    let ok = h.start::<Script>(&json!(21)).await;
    let bad = h.start::<Script>(&json!(0)).await;
    for _ in 0..3 {
        h.pass().await;
    }
    assert_eq!(h.run(ok).await.output, Some(json!(42)));
    assert_eq!(h.run(bad).await.output, Some(json!("child_failed")));
    let j = h.journal(ok).await;
    assert_eq!(
        j.iter().map(|e| e.kind).collect::<Vec<_>>(),
        vec![EntryKind::NewId, EntryKind::Child, EntryKind::PromiseAwait]
    );
    let child_id: uuid::Uuid = serde_json::from_value(j[1].output.clone().unwrap()).unwrap();
    let child = h.run(RunId(child_id)).await;
    assert_eq!(child.parent_run_id, Some(ok));
    assert_eq!(child.idempotency_key, Some(child_idempotency_key(&ok, "c")));
    assert_eq!(
        j[1].input_hash,
        step_hash(
            EntryKind::Child,
            "c",
            &json!({"workflow": "child", "version": 1, "input": 21})
        )
    );
    let kids = h
        .store
        .list_runs(&crate::store::RunFilter {
            parent_run_id: Some(ok),
            ..Default::default()
        })
        .await
        .unwrap();
    assert_eq!(kids.len(), 1, "replayed enqueue_child is idempotent");
}

#[tokio::test]
async fn drive_advances_to_sleepers() {
    let clock = crate::testkit::SimulatedClock::new(T0);
    let c = Arc::clone(&clock);
    drive(&clock, async move { c.sleep_ms(250).await }).await;
    assert_eq!(clock.now_ms(), T0 + 250);
}

// ---- replay of completed operations, locals flush, retry_wait replay ----

#[tokio::test]
async fn locals_flushed_before_step_closure() {
    let store_slot: Arc<Mutex<Option<Arc<dyn JournalStore>>>> = Arc::new(Mutex::new(None));
    let slot = Arc::clone(&store_slot);
    let h = Harness::new(|r| {
        r.register(script(move |ctx, _input| {
            let slot = Arc::clone(&slot);
            Box::pin(async move {
                let now = ctx.now_ms()?;
                let run = *ctx.run_id();
                let seen = ctx
                    .step("s", &now, StepOptions::default(), |_s| {
                        let store = slot.lock().unwrap().clone().unwrap();
                        async move {
                            let j = store.load_journal_unfenced(&run).await.unwrap();
                            Ok::<_, AttemptError>(
                                j.iter()
                                    .map(|e| e.kind.as_str().to_owned())
                                    .collect::<Vec<_>>(),
                            )
                        }
                    })
                    .await?;
                Ok(json!(seen.unwrap()))
            })
        }))
        .unwrap();
    });
    *store_slot.lock().unwrap() = Some(Arc::clone(&h.store));
    let id = h.start::<Script>(&json!(null)).await;
    h.pass().await;
    assert_eq!(
        h.run(id).await.output,
        Some(json!(["now"])),
        "§5.4: flushed before the closure"
    );
}

#[tokio::test]
async fn completed_operations_replay_without_store_calls() {
    let h = Harness::new(|r| {
        r.register(script(|ctx, _input| {
            Box::pin(async move {
                let a: Settlement<u8> = ctx.await_promise("a", Deadline::None).await?;
                let p: Option<Settlement<u8>> = ctx.peek_promise("a").await?;
                let l = ctx.lock("k").await?;
                ctx.unlock(l).await?;
                ctx.sleep("t", 10).await?;
                Ok(json!([
                    matches!(a, Settlement::Resolved(1)),
                    matches!(p, Some(Settlement::Resolved(1)))
                ]))
            })
        }))
        .unwrap();
    });
    let id = h.start::<Script>(&json!(null)).await;
    h.resolver.resolve(&id, "a", &1u8, "test").await.unwrap();
    h.pass().await;
    assert_eq!(h.run(id).await.status, RunStatus::Waiting);
    h.clock.advance_ms(10);
    h.pass().await;
    assert_eq!(h.run(id).await.output, Some(json!([true, true])));
}

fn zombie_entry(
    seq: u32,
    kind: EntryKind,
    name: &str,
    input: serde_json::Value,
    state: EntryState,
) -> NewEntry {
    NewEntry {
        seq,
        kind,
        name: name.into(),
        input_hash: step_hash(kind, name, &input),
        state,
        output: None,
        attempt: if kind == EntryKind::Step { 1 } else { 0 },
    }
}

#[tokio::test]
async fn retry_wait_replay_reparks_or_waits_inline_with_locks() {
    let attempts = Arc::new(Mutex::new(Vec::new()));
    let a = Arc::clone(&attempts);
    let h = Harness::new(|r| {
        r.register(script(move |ctx, input| {
            let a = Arc::clone(&a);
            Box::pin(async move {
                let l = if input == json!("locked") {
                    Some(ctx.lock("k").await?)
                } else {
                    None
                };
                let v = ctx
                    .step("s", &(), StepOptions::default(), |s| {
                        let a = Arc::clone(&a);
                        let tag = input.clone();
                        async move {
                            a.lock().unwrap().push((tag, s.attempt));
                            Ok::<_, AttemptError>(s.attempt)
                        }
                    })
                    .await?
                    .map_err(step_fail)?;
                if let Some(l) = l {
                    ctx.unlock(l).await?;
                }
                Ok(json!(v))
            })
        }))
        .unwrap();
    });
    let free = h.start::<Script>(&json!("free")).await;
    let locked = h.start::<Script>(&json!("locked")).await;
    let zombie = WorkerId("zombie".into());
    let claims = h
        .store
        .claim(&zombie, &h.registry.keys(), 2, 30_000)
        .await
        .unwrap();
    let retry_at = T0 + 100_000;
    let last = StepFailure {
        code: "busy".into(),
        message: "m".into(),
        attempts: 1,
    };
    for c in &claims {
        let mut seq = 0;
        if c.lease.run_id == locked {
            let e = zombie_entry(
                0,
                EntryKind::LockAcquire,
                "k",
                json!("k"),
                EntryState::Waiting,
            );
            assert_eq!(
                h.store.lock_acquire(&c.lease, &[], e, "k").await.unwrap(),
                LockOutcome::Granted
            );
            seq = 1;
        }
        let e = zombie_entry(
            seq,
            EntryKind::Step,
            "s",
            json!(null),
            EntryState::RetryWait,
        );
        h.store
            .record_step_retry(&c.lease, &[], e, last.clone(), retry_at, false)
            .await
            .unwrap();
    }
    h.clock.advance_ms(30_000);
    h.pass().await;
    let r = h.run(free).await;
    assert_eq!(
        (r.status, r.next_wake_at_ms),
        (RunStatus::Waiting, Some(retry_at)),
        "re-parked until retry_at"
    );
    assert_eq!(
        h.run(locked).await.output,
        Some(json!(2)),
        "lock held: waited inline, next attempt"
    );
    h.pass().await;
    assert_eq!(h.run(free).await.output, Some(json!(2)));
    assert_eq!(attempts.lock().unwrap().len(), 2);
}

#[tokio::test]
async fn contended_lock_under_cancel_fence_and_output_encode_failure() {
    struct Unencodable;
    impl Serialize for Unencodable {
        fn serialize<S: serde::Serializer>(&self, _s: S) -> Result<S::Ok, S::Error> {
            Err(serde::ser::Error::custom("no"))
        }
    }
    impl<'de> serde::Deserialize<'de> for Unencodable {
        fn deserialize<D: serde::Deserializer<'de>>(_d: D) -> Result<Self, D::Error> {
            Ok(Self)
        }
    }
    let store_slot: Arc<Mutex<Option<Arc<dyn JournalStore>>>> = Arc::new(Mutex::new(None));
    let slot = Arc::clone(&store_slot);
    let h = Harness::new(|r| {
        r.register(script(move |ctx, input| {
            let slot = Arc::clone(&slot);
            Box::pin(async move {
                if input == json!("encode") {
                    let r = ctx
                        .step("u", &(), StepOptions::default(), |_s| async {
                            Ok::<_, AttemptError>(Unencodable)
                        })
                        .await?;
                    return Ok(json!(r.err().map(|f| f.code)));
                }
                let run = *ctx.run_id();
                let store = slot.lock().unwrap().clone().unwrap();
                store.cancel_run(&run, "test").await.unwrap();
                ctx.lock("held").await?;
                Ok(json!("not cancelled"))
            })
        }))
        .unwrap();
    });
    *store_slot.lock().unwrap() = Some(Arc::clone(&h.store));
    // A crashed run holds "held".
    let holder = h.start::<Script>(&json!("holder")).await;
    let c = h
        .store
        .claim(&WorkerId("zombie".into()), &h.registry.keys(), 1, 60_000)
        .await
        .unwrap()
        .remove(0);
    assert_eq!(c.lease.run_id, holder);
    let e = zombie_entry(
        0,
        EntryKind::LockAcquire,
        "held",
        json!("held"),
        EntryState::Waiting,
    );
    h.store
        .lock_acquire(&c.lease, &[], e, "held")
        .await
        .unwrap();
    let id = h.start::<Script>(&json!("cancel")).await;
    let enc = h.start::<Script>(&json!("encode")).await;
    h.pass().await;
    assert_eq!(h.run(id).await.status, RunStatus::Cancelled);
    assert!(
        h.mem.lock_waiters("held").is_empty(),
        "no waiter row under the fence"
    );
    assert_eq!(h.run(enc).await.output, Some(json!("output_encode")));
}

#[test]
fn corrupt_journal_entries_are_fatal() {
    fn rec(
        kind: EntryKind,
        name: &str,
        input: serde_json::Value,
        state: EntryState,
        output: Option<serde_json::Value>,
    ) -> JournalEntry {
        JournalEntry {
            seq: 0,
            kind,
            name: name.into(),
            input_hash: step_hash(kind, name, &input),
            state,
            output,
            attempt: 0,
            failure: None,
            retry_at_ms: None,
            wake_at_ms: None,
            started_at_ms: None,
            recorded_at_ms: T0,
            lease_epoch: 1,
        }
    }
    fn is_fatal<T: std::fmt::Debug>(r: Result<T, Interrupt>) {
        assert!(
            matches!(
                r,
                Err(Interrupt::Fatal(
                    ZaaminError::Corrupt { .. } | ZaaminError::Codec { .. }
                ))
            ),
            "{r:?}"
        );
    }
    let null = json!(null);
    let rt = tokio::runtime::Builder::new_current_thread()
        .build()
        .unwrap();
    rt.block_on(async {
        let ctx = |e: JournalEntry| test_support::context_with_journal(vec![e], false);
        let s = |_s: StepCtx| async { Ok::<u8, AttemptError>(1) };
        is_fatal(
            ctx(rec(
                EntryKind::Step,
                "s",
                null.clone(),
                EntryState::Started,
                None,
            ))
            .step("s", &(), StepOptions::default(), s)
            .await,
        );
        is_fatal(
            ctx(rec(
                EntryKind::Step,
                "s",
                null.clone(),
                EntryState::Failed,
                None,
            ))
            .step("s", &(), StepOptions::default(), s)
            .await,
        );
        is_fatal(
            ctx(rec(
                EntryKind::Step,
                "s",
                null.clone(),
                EntryState::RetryWait,
                None,
            ))
            .step("s", &(), StepOptions::default(), s)
            .await,
        );
        is_fatal(
            ctx(rec(
                EntryKind::Step,
                "s",
                null.clone(),
                EntryState::Completed,
                Some(json!("x")),
            ))
            .step("s", &(), StepOptions::default(), s)
            .await,
        );
        is_fatal(
            ctx(rec(
                EntryKind::StepAmo,
                "s",
                null.clone(),
                EntryState::RetryWait,
                None,
            ))
            .step_at_most_once("s", &(), AmoOptions::default(), s)
            .await,
        );
        is_fatal(
            ctx(rec(
                EntryKind::StepAmo,
                "s",
                null.clone(),
                EntryState::Failed,
                None,
            ))
            .step_at_most_once("s", &(), AmoOptions::default(), s)
            .await,
        );
        is_fatal(
            ctx(rec(
                EntryKind::PromiseCreate,
                "p",
                null.clone(),
                EntryState::Waiting,
                None,
            ))
            .promise::<u8>("p", Deadline::None)
            .await,
        );
        is_fatal(
            ctx(rec(
                EntryKind::PromiseAwait,
                "p",
                null.clone(),
                EntryState::Fired,
                None,
            ))
            .await_promise::<u8>("p", Deadline::None)
            .await,
        );
        is_fatal(
            ctx(rec(
                EntryKind::PromiseAwait,
                "p",
                null.clone(),
                EntryState::Completed,
                Some(json!(3)),
            ))
            .await_promise::<u8>("p", Deadline::None)
            .await,
        );
        is_fatal(
            ctx(rec(
                EntryKind::PromisePeek,
                "p",
                null.clone(),
                EntryState::Waiting,
                None,
            ))
            .peek_promise::<u8>("p")
            .await,
        );
        is_fatal(
            ctx(rec(
                EntryKind::Timer,
                "t",
                null.clone(),
                EntryState::Completed,
                None,
            ))
            .sleep_until("t", 1)
            .await,
        );
        is_fatal(
            ctx(rec(
                EntryKind::Timer,
                "t",
                null.clone(),
                EntryState::Waiting,
                None,
            ))
            .sleep_until("t", 1)
            .await,
        );
        is_fatal(
            ctx(rec(
                EntryKind::Now,
                "",
                null.clone(),
                EntryState::Waiting,
                None,
            ))
            .now_ms(),
        );
        is_fatal(
            ctx(rec(
                EntryKind::Now,
                "",
                null.clone(),
                EntryState::Completed,
                Some(json!("x")),
            ))
            .now_ms(),
        );
        is_fatal(
            ctx(rec(
                EntryKind::LockAcquire,
                "k",
                json!("k"),
                EntryState::Fired,
                None,
            ))
            .lock("k")
            .await,
        );
        let mut c = ctx(rec(
            EntryKind::LockRelease,
            "k",
            json!("k"),
            EntryState::Waiting,
            None,
        ));
        c.held_locks.push("k".into());
        is_fatal(c.unlock(LockHandle { key: "k".into() }).await);
        let mut c = test_support::context_with_journal(
            vec![
                JournalEntry {
                    output: Some(json!(uuid::Uuid::from_u128(5).to_string())),
                    ..rec(
                        EntryKind::NewId,
                        "",
                        null.clone(),
                        EntryState::Completed,
                        None,
                    )
                },
                JournalEntry {
                    seq: 1,
                    ..rec(
                        EntryKind::Child,
                        "c",
                        json!({"workflow": "script", "version": 1, "input": 1}),
                        EntryState::Waiting,
                        None,
                    )
                },
            ],
            false,
        );
        is_fatal(
            c.enqueue_child::<Script>("c", &json!(1), ChildOptions::default())
                .await,
        );
    });
}

#[test]
fn claim_cancel_flag_and_deps_debug() {
    let mut ctx = test_support::context_with_journal(Vec::new(), true);
    assert!(ctx.is_cancel_requested());
    assert_eq!(ctx.check_cancelled(), Err(Interrupt::Cancelled));
    assert!(format!("{:?}", ctx.deps).contains("payload_max_bytes"));
}

// ---- M1 review: child names, effective deadlines, a marker found at the start ----

#[tokio::test]
async fn child_names_are_checked_before_any_id_is_taken() {
    // `child:{uuid}:{name}` must fit 256 bytes, so a name has at most 213.
    for (len, ok) in [(213, true), (214, false), (250, false)] {
        let h = Harness::new(|r| {
            r.register(script(|ctx, input| {
                Box::pin(async move {
                    if input.is_null() {
                        return Ok(json!("child"));
                    }
                    let name = input.as_str().unwrap().to_owned();
                    ctx.enqueue_child::<Script>(&name, &json!(null), ChildOptions::default())
                        .await?;
                    Ok(json!("enqueued"))
                })
            }))
            .unwrap();
        });
        let id = h.start::<Script>(&json!("c".repeat(len))).await;
        h.pass().await;
        let r = h.run(id).await;
        if ok {
            assert_eq!(r.output, Some(json!("enqueued")));
        } else {
            let f = r.failure.unwrap();
            assert_eq!(
                (f.code.as_str(), f.message.as_str()),
                ("invalid_name", "invalid child_name")
            );
            assert!(h.journal(id).await.is_empty(), "no id was taken");
        }
    }
}

#[tokio::test]
async fn promise_handle_reports_the_effective_deadline() {
    let seen = Arc::new(Mutex::new(Vec::new()));
    let s = Arc::clone(&seen);
    let h = Harness::new(|r| {
        r.register(script(move |ctx, _input| {
            let s = Arc::clone(&s);
            Box::pin(async move {
                let mut got = Vec::new();
                for d in [
                    Deadline::None,
                    Deadline::At(T0 + 500),
                    Deadline::At(T0 + 900),
                    Deadline::None,
                    Deadline::At(T0 + 100),
                ] {
                    let hd: PromiseHandle<u8> = ctx.promise("p", d).await?;
                    got.push(hd.deadline_at_ms);
                }
                s.lock().unwrap().push(got);
                ctx.await_promise::<u8>("p", Deadline::None).await?;
                Ok(json!(null))
            })
        }))
        .unwrap();
    });
    let id = h.start::<Script>(&json!(null)).await;
    h.pass().await;
    h.clock.advance_ms(100);
    h.pass().await;
    assert_eq!(h.run(id).await.status, RunStatus::Completed);
    let want = vec![
        None,
        Some(T0 + 500),
        Some(T0 + 500),
        Some(T0 + 500),
        Some(T0 + 100),
    ];
    assert_eq!(
        *seen.lock().unwrap(),
        vec![want.clone(), want],
        "live and replayed handles report the stored minimum at each call"
    );
}

#[tokio::test]
async fn marker_found_at_the_start_write_is_reconciled_not_invoked() {
    // The journal was loaded without the marker, then the marker appeared under the same lease (an ambiguous commit
    // of the start write): the closure may have run, so it is not invoked again (G3).
    let h = Harness::new(|r| {
        r.register(script(|_ctx, input| Box::pin(async move { Ok(input) })))
            .unwrap();
    });
    let id = h.start::<Script>(&json!(null)).await;
    let keys = h.registry.keys();
    let w1 = WorkerId("w1".into());
    let claim = h.store.claim(&w1, &keys, 1, 30_000);
    let claimed = claim.await.unwrap().remove(0);
    let deps = Arc::clone(&WorkflowContext::detached_for_tests().deps);
    let deps = Arc::new(EngineDeps {
        store: Arc::clone(&h.store),
        clock: h.clock.clone(),
        ids: Arc::clone(&deps.ids),
        entropy: Arc::clone(&deps.entropy),
        sleeper: h.clock.clone(),
        payload_max_bytes: deps.payload_max_bytes,
        inline_backoff_max_ms: deps.inline_backoff_max_ms,
    });
    let mut ctx = WorkflowContext::new(deps, &claimed, Vec::new(), RunSignals::new(false));
    let marker = NewEntry {
        seq: 0,
        kind: EntryKind::StepAmo,
        name: "pay".into(),
        input_hash: step_hash(EntryKind::StepAmo, "pay", &json!(1)),
        state: EntryState::Started,
        output: None,
        attempt: 0,
    };
    let first = h.store.record_step_started(&claimed.lease, &[], marker);
    assert_eq!(first.await.unwrap(), StartOutcome::Started);
    h.clock.advance_ms(5);
    let calls = counter();
    let c = Arc::clone(&calls);
    let out: Result<u8, StepError> = ctx
        .step_at_most_once("pay", &1, AmoOptions::default(), move |_s| async move {
            c.fetch_add(1, SeqCst);
            Ok(1u8)
        })
        .await
        .unwrap();
    assert_eq!(
        out,
        Err(StepError::Indeterminate(StepIndeterminate {
            step: "pay".into(),
            seq: 0,
            started_at_ms: T0,
        }))
    );
    assert_eq!(calls.load(SeqCst), 0);
    assert_eq!(h.journal(id).await[0].state, EntryState::Indeterminate);
}

/// A step signal that is neither a cancel nor a lease loss (shutdown stops the closures) does not cut an inline
/// backoff short, and the worker clock, which may be set back meanwhile, does not make it longer.
#[tokio::test]
async fn a_backoff_sleeps_its_time_whatever_the_wall_clock_does() {
    struct SetBack(std::sync::atomic::AtomicI64);
    impl crate::inject::Clock for SetBack {
        fn now_ms(&self) -> i64 {
            self.0
                .fetch_sub(60_000, std::sync::atomic::Ordering::SeqCst)
        }
    }
    let h = Harness::new(|_| {});
    let mut ctx = crate::context::test_support::context_with_journal(Vec::new(), false);
    ctx.deps = Arc::new(crate::context::runtime::EngineDeps {
        store: Arc::clone(&ctx.deps.store),
        clock: Arc::new(SetBack(T0.into())),
        ids: Arc::clone(&ctx.deps.ids),
        entropy: Arc::clone(&ctx.deps.entropy),
        sleeper: h.clock.clone(),
        payload_max_bytes: ctx.deps.payload_max_bytes,
        inline_backoff_max_ms: ctx.deps.inline_backoff_max_ms,
    });
    let signals = Arc::clone(&ctx.signals);
    let mut backoff = std::pin::pin!(ctx.backoff(2_000));
    assert!(futures::poll!(backoff.as_mut()).is_pending());
    signals.fire_step_cancel();
    assert!(futures::poll!(backoff.as_mut()).is_pending());
    h.clock.advance_ms(1_999);
    assert!(futures::poll!(backoff.as_mut()).is_pending());
    h.clock.advance_ms(1);
    assert!(futures::poll!(backoff.as_mut()).is_ready());
}
