//! Worker tests over `MemJournal`: execute's outcome table, reclaims, version sweeping, maintenance periods, the
//! `run` loop with shutdown, lease loss and takeover, and the `RunAdmin` / `PromiseResolver` wrappers.

use std::sync::atomic::{AtomicU32, Ordering::SeqCst};
use std::sync::{Arc, Mutex};

use serde_json::json;

use super::execute::{Action, action_for_interrupt, failure_for_fatal};
use super::*;
use crate::admin::StartOptions;
use crate::context::WorkflowContext;
use crate::context::test_support::{Harness, Script, T0, drive, failed, script};
use crate::error::LeaseLostReason;
use crate::ids::{RunId, WorkflowKey};
use crate::interrupt::{Interrupt, SuspendReason};
use crate::promise::{Deadline, Rejection, Settlement};
use crate::state::RunStatus;
use crate::step::{AmoOptions, AttemptError, StepOptions};
use crate::store::{CancelOutcome, ResolveOutcome};
use crate::workflow::{Workflow, WorkflowError};

#[test]
fn outcome_table() {
    assert_eq!(
        action_for_interrupt(&Interrupt::Suspended(SuspendReason::Timer {
            wake_at_ms: 1
        })),
        Action::Nothing
    );
    assert_eq!(action_for_interrupt(&Interrupt::LeaseLost), Action::Nothing);
    assert_eq!(
        action_for_interrupt(&Interrupt::Store(crate::error::StoreError {
            transient: true,
            message: "down".into()
        })),
        Action::Nothing
    );
    assert_eq!(action_for_interrupt(&Interrupt::Cancelled), Action::Cancel);
    let Action::Fail(f) = action_for_interrupt(&Interrupt::Fatal(ZaaminError::LockReentry)) else {
        panic!("fatal fails the run");
    };
    assert_eq!(f.code, "lock_reentry");
    let f = failure_for_fatal(&ZaaminError::Codec {
        what: "promise_value",
        category: "data",
    });
    assert_eq!(f.code, "promise_decode");
    let f = failure_for_fatal(&ZaaminError::Codec {
        what: "step_output",
        category: "data",
    });
    assert_eq!(f.code, "codec");
}

fn sleeper_body() -> Script {
    script(|ctx, input| {
        Box::pin(async move {
            ctx.sleep("t", 1_000).await?;
            Ok(input)
        })
    })
}

#[tokio::test]
async fn panic_input_decode_failure_and_interrupt_returns() {
    struct Typed;
    #[async_trait::async_trait]
    impl Workflow for Typed {
        type Input = u32;
        type Output = u32;
        const NAME: &'static str = "typed";
        const VERSION: u32 = 1;
        async fn run(&self, _ctx: &mut WorkflowContext, input: u32) -> Result<u32, WorkflowError> {
            match input {
                0 => panic!("body panic"),
                1 => Err(WorkflowError::Interrupt(Interrupt::Cancelled)),
                2 => Err(failed("own_code")),
                3 => Ok(u32::MAX),
                _ => Err(WorkflowError::Interrupt(Interrupt::LeaseLost)),
            }
        }
    }
    let h = Harness::with_config(|r| r.register(Typed).unwrap(), |c| c.payload_max_bytes = 8);
    let ids = [
        h.enqueue_raw("typed", 1, json!(0)).await,
        h.enqueue_raw("typed", 1, json!(1)).await,
        h.enqueue_raw("typed", 1, json!(2)).await,
        h.enqueue_raw("typed", 1, json!(3)).await,
        h.enqueue_raw("typed", 1, json!("x")).await,
        h.enqueue_raw("typed", 1, json!(9)).await,
    ];
    h.pass().await;
    let mut seen = Vec::new();
    for id in ids {
        let r = h.run(id).await;
        seen.push((r.status, r.failure.map(|f| f.code)));
    }
    assert_eq!(
        seen,
        vec![
            (RunStatus::Failed, Some("panic".into())),
            (RunStatus::Cancelled, None),
            (RunStatus::Failed, Some("own_code".into())),
            (RunStatus::Failed, Some("payload_too_large".into())),
            (RunStatus::Failed, Some("input_decode".into())),
            (RunStatus::Running, None),
        ]
    );
}

#[tokio::test]
async fn reclaim_limit_fails_the_run_and_cancel_finalizes_without_replay() {
    let calls = Arc::new(AtomicU32::new(0));
    let c = Arc::clone(&calls);
    let h = Harness::with_config(
        |r| {
            r.register(script(move |ctx, input| {
                c.fetch_add(1, SeqCst);
                Box::pin(async move {
                    ctx.sleep("t", 1).await?;
                    Ok(input)
                })
            }))
            .unwrap();
        },
        |c| c.max_reclaims = 1,
    );
    let id = h.start::<Script>(&json!(1)).await;
    let zombie = WorkerId("zombie".into());
    for _ in 0..2 {
        assert_eq!(
            h.store
                .claim(&zombie, &h.registry.keys(), 1, 1_000)
                .await
                .unwrap()
                .len(),
            1
        );
        h.clock.advance_ms(1_000);
    }
    h.pass().await;
    let r = h.run(id).await;
    assert_eq!((r.status, r.reclaim_count), (RunStatus::Failed, 2));
    assert_eq!(r.failure.unwrap().code, "reclaim_limit");

    let id = h.start::<Script>(&json!(2)).await;
    h.store
        .claim(&zombie, &h.registry.keys(), 1, 1_000)
        .await
        .unwrap();
    assert_eq!(
        h.store.cancel_run(&id, "stop").await.unwrap(),
        CancelOutcome::Requested
    );
    h.clock.advance_ms(1_000);
    h.pass().await;
    assert_eq!(h.run(id).await.status, RunStatus::Cancelled);
    assert_eq!(calls.load(SeqCst), 0, "neither body was replayed");
}

#[tokio::test]
async fn unregistered_runs_park_version_missing_and_requeue_at_start() {
    let h = Harness::new(|r| r.register(sleeper_body()).unwrap());
    let ghost = h.enqueue_raw("ghost", 1, json!(null)).await;
    let other_version = h.enqueue_raw("script", 2, json!(null)).await;
    let report = h.pass().await;
    assert_eq!((report.claimed, report.version_missing), (0, 2));
    assert_eq!(h.run(ghost).await.status, RunStatus::VersionMissing);
    assert_eq!(h.run(other_version).await.status, RunStatus::VersionMissing);

    // A worker that registers script v2 requeues its run at startup and executes it.
    struct ScriptV2;
    #[async_trait::async_trait]
    impl Workflow for ScriptV2 {
        type Input = serde_json::Value;
        type Output = serde_json::Value;
        const NAME: &'static str = "script";
        const VERSION: u32 = 2;
        async fn run(
            &self,
            _ctx: &mut WorkflowContext,
            _input: serde_json::Value,
        ) -> Result<serde_json::Value, WorkflowError> {
            Ok(json!("v2"))
        }
    }
    let mut reg = Registry::new();
    reg.register(ScriptV2).unwrap();
    let reg = Arc::new(reg);
    let mut cfg = crate::context::test_support::test_config();
    cfg.worker_id = WorkerId("w2".into());
    let w2 = Harness::worker_with(&h.clock, &h.store, &h.wake, &h.ids, &reg, cfg);
    let (src, shutdown) = CancelSignal::pair();
    let run = w2.run(shutdown);
    let check = async {
        for _ in 0..1_000 {
            if h.run(other_version).await.status == RunStatus::Completed {
                break;
            }
            tokio::task::yield_now().await;
        }
        src.fire();
    };
    let (r, ()) = tokio::join!(run, check);
    r.unwrap();
    assert_eq!(h.run(other_version).await.output, Some(json!("v2")));
    assert_eq!(h.run(ghost).await.status, RunStatus::VersionMissing);
    let row = h.mem.worker_row(&WorkerId("w2".into())).unwrap();
    assert!(row.stopped_at_ms.is_some(), "stop_worker at shutdown");
}

#[tokio::test]
async fn run_loop_wakes_on_hints_and_due_times_then_shuts_down() {
    let h = Harness::new(|r| r.register(sleeper_body()).unwrap());
    let (src, shutdown) = CancelSignal::pair();
    let run = h.worker.run(shutdown);
    let test = async {
        let id = h.start::<Script>(&json!("x")).await;
        h.wake.notify(Some(id));
        for _ in 0..1_000 {
            if h.run(id).await.status == RunStatus::Waiting {
                break;
            }
            tokio::task::yield_now().await;
        }
        assert_eq!(h.run(id).await.status, RunStatus::Waiting);
        h.wake.inject_gap();
        // The timer is due at T0 + 1000; the loop waits at most poll_interval at a time.
        for _ in 0..100 {
            if h.run(id).await.status == RunStatus::Completed {
                break;
            }
            h.clock.advance_ms(250);
            for _ in 0..20 {
                tokio::task::yield_now().await;
            }
        }
        assert_eq!(h.run(id).await.status, RunStatus::Completed);
        src.fire();
    };
    let (r, ()) = tokio::join!(run, test);
    r.unwrap();
    let row = h.mem.worker_row(&WorkerId("w1".into())).unwrap();
    assert!(row.stopped_at_ms.is_some());
}

#[tokio::test]
async fn graceful_shutdown_releases_leases_after_grace() {
    let started = Arc::new(AtomicU32::new(0));
    let signal: Arc<Mutex<Option<CancelSignal>>> = Arc::new(Mutex::new(None));
    let (s, c) = (Arc::clone(&started), Arc::clone(&signal));
    let h = Harness::new(|r| {
        r.register(script(move |ctx, _input| {
            let (s, c) = (Arc::clone(&s), Arc::clone(&c));
            Box::pin(async move {
                let _ = ctx
                    .step("long", &(), StepOptions::default(), |st| {
                        s.fetch_add(1, SeqCst);
                        *c.lock().unwrap() = Some(st.cancel.clone());
                        std::future::pending::<Result<u8, AttemptError>>()
                    })
                    .await?;
                Ok(json!(null))
            })
        }))
        .unwrap();
    });
    let id = h.start::<Script>(&json!(null)).await;
    let (src, shutdown) = CancelSignal::pair();
    let run = h.worker.run(shutdown);
    let test = async {
        for _ in 0..1_000 {
            if started.load(SeqCst) == 1 {
                break;
            }
            tokio::task::yield_now().await;
        }
        assert_eq!(started.load(SeqCst), 1);
        src.fire();
        // The grace period passes on the simulated clock.
        for _ in 0..1_000 {
            if h.run(id).await.status == RunStatus::Queued {
                break;
            }
            if let Some(d) = h.clock.next_sleeper_deadline() {
                h.clock.set_ms(d.max(h.clock.now_ms())).unwrap();
            }
            tokio::task::yield_now().await;
        }
    };
    let (r, ()) = tokio::join!(run, test);
    r.unwrap();
    assert_eq!(
        h.run(id).await.status,
        RunStatus::Queued,
        "release_lease requeues the run"
    );
    let fired = signal
        .lock()
        .unwrap()
        .as_ref()
        .is_some_and(CancelSignal::is_cancelled);
    assert!(fired, "StepCtx::cancel fired at shutdown");
    assert!(
        h.journal(id).await.is_empty(),
        "no write from the dropped step"
    );
}

#[tokio::test]
async fn shutdown_waits_for_runs_that_finish_within_grace() {
    let h = Harness::new(|r| {
        r.register(script(|ctx, _input| {
            Box::pin(async move {
                let v = ctx
                    .step(
                        "s",
                        &(),
                        StepOptions {
                            attempt_timeout_ms: None,
                            ..StepOptions::default()
                        },
                        |st| async move {
                            let _ = st.cancel.is_cancelled();
                            Ok::<_, AttemptError>(1u8)
                        },
                    )
                    .await?;
                Ok(json!(v.unwrap()))
            })
        }))
        .unwrap();
    });
    let (src, shutdown) = CancelSignal::pair();
    src.fire();
    h.worker.run(shutdown).await.unwrap();
    let id = h.start::<Script>(&json!(null)).await;
    assert_eq!(
        h.run(id).await.status,
        RunStatus::Queued,
        "a shut-down worker claims nothing"
    );
}

#[tokio::test]
async fn lease_loss_drops_the_body_without_writes() {
    let store_slot: Arc<Mutex<Option<Arc<dyn JournalStore>>>> = Arc::new(Mutex::new(None));
    let slot = Arc::clone(&store_slot);
    let h = Harness::with_config(
        |r| {
            r.register(script(move |ctx, input| {
                let slot = Arc::clone(&slot);
                Box::pin(async move {
                    let store = slot.lock().unwrap().clone().unwrap();
                    // Another worker takes the run over.
                    let take_over = |store: Arc<dyn JournalStore>| async move {
                        store
                            .expire_worker_leases(&[WorkerId("w1".into())])
                            .await
                            .unwrap();
                        let keys = [WorkflowKey::new("script", 1).unwrap()];
                        let got = store
                            .claim(&WorkerId("w9".into()), &keys, 1, 60_000)
                            .await
                            .unwrap();
                        assert_eq!(got.len(), 1);
                    };
                    if input == json!("body") {
                        take_over(store).await;
                        return Ok(json!("complete is fenced"));
                    }
                    let mode = input.clone();
                    let v = ctx
                        .step("s", &(), StepOptions::default(), |st| {
                            let store = Arc::clone(&store);
                            let mode = mode.clone();
                            async move {
                                take_over(store).await;
                                if mode == json!("renewal") {
                                    st.cancel.cancelled().await;
                                }
                                if mode == json!("retry_park") {
                                    return Err(AttemptError::retryable("busy", "m"));
                                }
                                Ok::<_, AttemptError>(1u8)
                            }
                        })
                        .await?;
                    Ok(json!(v.unwrap()))
                })
            }))
            .unwrap();
        },
        |c| c.inline_backoff_max_ms = 0,
    );
    *store_slot.lock().unwrap() = Some(Arc::clone(&h.store));
    for mode in ["fenced_write", "renewal", "retry_park", "body"] {
        let id = h.start::<Script>(&json!(mode)).await;
        h.pass().await;
        let r = h.run(id).await;
        assert_eq!(r.status, RunStatus::Running, "{mode}");
        assert_eq!(r.lease_worker_id, Some(WorkerId("w9".into())));
        assert!(h.journal(id).await.is_empty(), "{mode}: G6");
        h.store.cancel_run(&id, "cleanup").await.unwrap();
    }
}

#[tokio::test]
async fn maintenance_sweeps_retention_and_heartbeat_periods() {
    let h = Harness::with_config(
        |r| {
            r.register(script(|ctx, input| {
                Box::pin(async move {
                    if input == json!("await") {
                        let _: Settlement<u8> =
                            ctx.await_promise("p", Deadline::At(T0 + 10)).await?;
                    }
                    Ok(input)
                })
            }))
            .unwrap();
        },
        |c| {
            c.retention_ms = Some(1_000);
            c.retention_every_ms = 5_000;
            c.heartbeat_every_ms = 5_000;
        },
    );
    let done = h.start::<Script>(&json!("quick")).await;
    let waiting = h.start::<Script>(&json!("await")).await;
    let first = h.pass().await;
    assert_eq!(
        (first.claimed, first.full_batch, first.deleted),
        (2, false, 0)
    );
    assert_eq!(h.run(waiting).await.status, RunStatus::Waiting);
    let hb1 = h
        .mem
        .worker_row(&WorkerId("w1".into()))
        .unwrap()
        .last_seen_at_ms;
    assert_eq!(hb1, T0);
    // Deadline passed: the parked run is due and its replayed await times out. Retention is not due yet.
    h.clock.advance_ms(1_500);
    let second = h.pass().await;
    assert_eq!((second.claimed, second.deleted), (1, 0));
    assert_eq!(h.run(waiting).await.output, Some(json!("await")));
    assert_eq!(
        h.mem
            .worker_row(&WorkerId("w1".into()))
            .unwrap()
            .last_seen_at_ms,
        T0,
        "heartbeat every 5 s"
    );
    // Both runs finished more than retention_ms ago and the retention period has passed.
    h.clock.advance_ms(5_000);
    let third = h.pass().await;
    assert_eq!(third.deleted, 2);
    assert!(h.store.get_run(&done).await.unwrap().is_none());
    assert_eq!(
        h.mem
            .worker_row(&WorkerId("w1".into()))
            .unwrap()
            .last_seen_at_ms,
        T0 + 6_500
    );
}

#[tokio::test]
async fn sweep_times_out_unparked_promises() {
    let h = Harness::new(|r| {
        r.register(script(|ctx, _input| {
            Box::pin(async move {
                let _h: crate::promise::PromiseHandle<u8> =
                    ctx.promise("p", Deadline::At(T0 + 10)).await?;
                ctx.sleep("t", 1_000).await?;
                let s: Option<Settlement<u8>> = ctx.peek_promise("p").await?;
                Ok(json!(matches!(s, Some(Settlement::TimedOut))))
            })
        }))
        .unwrap();
    });
    let id = h.start::<Script>(&json!(null)).await;
    h.pass().await;
    h.clock.advance_ms(10);
    let r = h.pass().await;
    assert_eq!(r.promises_timed_out, 1);
    assert!(r.loop_immediately());
    h.clock.advance_ms(1_000);
    h.pass().await;
    assert_eq!(h.run(id).await.output, Some(json!(true)));
}

#[tokio::test]
async fn full_batch_and_free_slots() {
    let h = Harness::with_config(
        |r| r.register(sleeper_body()).unwrap(),
        |c| {
            c.claim_batch = 2;
            c.max_concurrent_runs = 3;
        },
    );
    for i in 0..3 {
        h.start::<Script>(&json!(i)).await;
    }
    let r = h.pass().await;
    assert_eq!((r.claimed, r.full_batch), (2, true));
    assert!(r.loop_immediately());
    let r = h.pass().await;
    assert_eq!((r.claimed, r.full_batch), (1, false));
}

#[tokio::test]
async fn take_over_leases_ignores_own_id() {
    let h = Harness::new(|r| r.register(sleeper_body()).unwrap());
    assert_eq!(
        h.worker
            .take_over_leases(&[WorkerId("w1".into())])
            .await
            .unwrap(),
        0
    );
    let id = h.start::<Script>(&json!(null)).await;
    let old = WorkerId("old-1".into());
    h.store
        .claim(&old, &h.registry.keys(), 1, 30_000)
        .await
        .unwrap();
    assert_eq!(h.pass().await.claimed, 0, "leased by the crashed process");
    assert_eq!(
        h.worker
            .take_over_leases(&[old, WorkerId("w1".into())])
            .await
            .unwrap(),
        1
    );
    assert_eq!(h.pass().await.claimed, 1);
    assert_eq!(h.run(id).await.status, RunStatus::Waiting);
    assert!(format!("{:?}", h.worker).contains("Worker"));
    assert_eq!(h.worker.config().worker_id.as_str(), "w1");
}

#[tokio::test]
async fn new_rejects_invalid_config() {
    let h = Harness::new(|_| {});
    let mut cfg = crate::context::test_support::test_config();
    cfg.lease_ms = 0;
    let c: Arc<dyn crate::inject::Clock> = h.clock.clone();
    let s: Arc<dyn crate::inject::Sleeper> = h.clock.clone();
    let e = Worker::new(
        Arc::clone(&h.store),
        Arc::new(h.wake.clone()),
        Arc::clone(&h.registry),
        c,
        Arc::new(crate::testkit::SeqIdGen::new()),
        Arc::new(crate::testkit::SeqEntropy::new(1)),
        s,
        cfg,
    )
    .unwrap_err();
    assert_eq!(e, ZaaminError::InvalidConfig { field: "lease_ms" });
}

// ---- RunAdmin / PromiseResolver over MemJournal (admin.rs) ----

#[tokio::test]
async fn admin_and_resolver_wrappers() {
    let h = Harness::new(|r| {
        r.register(script(|ctx, _input| {
            Box::pin(async move {
                let s: Settlement<String> = ctx.await_promise("approval", Deadline::None).await?;
                Ok(json!(matches!(s, Settlement::Resolved(_))))
            })
        }))
        .unwrap();
    });
    let admin = crate::admin::RunAdmin::new(
        Arc::clone(&h.store),
        Arc::clone(&h.registry),
        Some(Arc::new(h.wake.clone())),
    );
    let resolver =
        crate::admin::PromiseResolver::new(Arc::clone(&h.store), Some(Arc::new(h.wake.clone())));
    let chosen = RunId(uuid::Uuid::from_u128(0xabc));
    let opts = StartOptions {
        run_id: Some(chosen),
        ..StartOptions::default()
    };
    let out = admin
        .start::<Script>(&json!({"a": 1}), opts.clone())
        .await
        .unwrap();
    assert_eq!(out.run_id(), chosen);
    let again = admin.start::<Script>(&json!({"a": 1}), opts).await.unwrap();
    assert!(matches!(
        again,
        crate::store::EnqueueOutcome::Existing { .. }
    ));
    assert!(h.wake.hints_published() > 0);
    h.pass().await;
    assert_eq!(
        admin.get(&chosen).await.unwrap().unwrap().status,
        RunStatus::Waiting
    );
    assert_eq!(admin.journal(&chosen).await.unwrap().len(), 1);
    let counts = admin.count_runs_by_version().await.unwrap();
    assert_eq!(
        counts,
        vec![(
            WorkflowKey::new("script", 1).unwrap(),
            RunStatus::Waiting,
            1
        )]
    );

    assert_eq!(
        resolver.resolve(&chosen, "zaamin:x", &"v", "t").await,
        Err(ZaaminError::ReservedName)
    );
    let bad = Rejection {
        code: "Bad".into(),
        message: "m".into(),
    };
    assert_eq!(
        resolver.reject(&chosen, "approval", bad, "t").await,
        Err(ZaaminError::InvalidFailureCode)
    );
    assert_eq!(
        resolver
            .resolve(&chosen, "approval", &"yes", "t")
            .await
            .unwrap(),
        ResolveOutcome::Settled
    );
    assert_eq!(
        resolver
            .resolve(&chosen, "approval", &"yes", "t")
            .await
            .unwrap(),
        ResolveOutcome::Duplicate
    );
    let ok = Rejection {
        code: "denied".into(),
        message: "m".into(),
    };
    assert!(matches!(
        resolver.reject(&chosen, "approval", ok, "t").await.unwrap(),
        ResolveOutcome::Conflict(_)
    ));
    assert!(resolver.get(&chosen, "approval").await.unwrap().is_some());
    h.pass().await;
    assert_eq!(
        admin.get(&chosen).await.unwrap().unwrap().output,
        Some(json!(true))
    );
    assert!(matches!(
        admin.cancel(&chosen, "late").await.unwrap(),
        CancelOutcome::AlreadyTerminal(RunStatus::Completed)
    ));
    assert!(admin.requeue(&chosen).await.is_err());
    assert!(matches!(
        h.store
            .renew(
                &crate::ids::LeaseToken {
                    run_id: chosen,
                    worker_id: WorkerId("w1".into()),
                    epoch: 1,
                    incarnation: 1,
                },
                1
            )
            .await,
        Err(ZaaminError::LeaseLost {
            reason: LeaseLostReason::NotRunning
        })
    ));
}

/// One `payload_max_bytes` for the store, the worker and the wrappers: above the default (an input, a promise
/// value and an output over 1 MiB pass everywhere) and below it (each layer refuses with the configured limit).
#[tokio::test]
async fn one_payload_limit_for_store_worker_and_wrappers() {
    let setup = |max: u32| {
        let clock = crate::testkit::SimulatedClock::new(T0);
        let ids: Arc<dyn crate::inject::IdGen> = Arc::new(crate::testkit::SeqIdGen::new());
        let mem =
            crate::mem::MemJournal::new_with_payload_max(clock.clone(), Arc::clone(&ids), max);
        let store: Arc<dyn crate::store::JournalStore> = mem.clone();
        let mut reg = crate::workflow::Registry::new();
        reg.register(script(|_ctx, input| {
            Box::pin(async move {
                let n = input.as_u64().unwrap_or(0);
                Ok(json!("x".repeat(usize::try_from(n).unwrap())))
            })
        }))
        .unwrap();
        let registry = Arc::new(reg);
        let mut cfg = crate::context::test_support::test_config();
        cfg.payload_max_bytes = max;
        let worker = Harness::worker_with(&clock, &store, &mem.wake(), &ids, &registry, cfg);
        let admin =
            crate::admin::RunAdmin::new(Arc::clone(&store), registry, None).with_payload_max(max);
        let resolver =
            crate::admin::PromiseResolver::new(Arc::clone(&store), None).with_payload_max(max);
        (clock, store, worker, admin, resolver)
    };
    // Just over the default limit (the quotes add two bytes), under the configured 2 MiB.
    let over_default = crate::limits::DEFAULT_PAYLOAD_MAX_BYTES;
    let (clock, store, worker, admin, resolver) = setup(2 * over_default);
    assert!(format!("{admin:?} {resolver:?}").contains("payload_max_bytes: 2097152"));
    let big = json!("y".repeat(over_default as usize));
    let input_run = admin
        .start::<Script>(&big, StartOptions::default())
        .await
        .unwrap()
        .run_id();
    assert_eq!(
        resolver.resolve(&input_run, "p", &big, "t").await.unwrap(),
        ResolveOutcome::Settled
    );
    store.cancel_run(&input_run, "done").await.unwrap();
    let id = admin
        .start::<Script>(&json!(over_default), StartOptions::default())
        .await
        .unwrap()
        .run_id();
    drive(&clock, worker.run_once()).await.unwrap();
    let r = store.get_run(&id).await.unwrap().unwrap();
    assert_eq!(r.status, RunStatus::Completed, "{:?}", r.failure);

    let (_, store, _, admin, resolver) = setup(64);
    let too_large = |what| ZaaminError::PayloadTooLarge {
        what,
        size: 102,
        max: 64,
    };
    let input = json!("z".repeat(100));
    assert_eq!(
        admin
            .start::<Script>(&input, StartOptions::default())
            .await
            .unwrap_err(),
        too_large("input")
    );
    let labels = StartOptions {
        labels: json!({"l": "a\u{0}"}),
        ..StartOptions::default()
    };
    assert_eq!(
        admin.start::<Script>(&json!(1), labels).await.unwrap_err(),
        ZaaminError::NulCharacter { what: "labels" }
    );
    let id = admin
        .start::<Script>(&json!(1), StartOptions::default())
        .await
        .unwrap()
        .run_id();
    assert_eq!(
        resolver.resolve(&id, "p", &input, "t").await.unwrap_err(),
        too_large("promise_value")
    );
    assert_eq!(
        resolver.resolve(&id, "p", &"\u{0}", "t").await.unwrap_err(),
        ZaaminError::NulCharacter {
            what: "promise_value"
        }
    );
    assert_eq!(
        store
            .resolve_promise(&id, "p", input.clone(), "t")
            .await
            .unwrap_err(),
        too_large("promise_value")
    );
    let mut req = crate::store::EnqueueRequest {
        workflow: WorkflowKey::new("script", 1).unwrap(),
        input,
        run_id: None,
        idempotency_key: None,
        priority: 0,
        not_before_ms: None,
        labels: json!({}),
        parent: None,
        schedule: None,
    };
    assert_eq!(
        store.enqueue(req.clone()).await.unwrap_err(),
        too_large("input")
    );
    req.input = json!(1);
    req.labels = json!({"\u{0}": 1});
    assert_eq!(
        store.enqueue(req).await.unwrap_err(),
        ZaaminError::NulCharacter { what: "labels" }
    );
}

#[tokio::test]
async fn amo_cancel_then_crash_finalizes_indeterminate() {
    let h = Harness::new(|r| {
        r.register(script(|ctx, _input| {
            Box::pin(async move {
                let _ = ctx
                    .step_at_most_once("x", &(), AmoOptions::default(), |_s| async { Ok(1u8) })
                    .await?;
                Ok(json!(null))
            })
        }))
        .unwrap();
    });
    let id = h.start::<Script>(&json!(null)).await;
    let zombie = WorkerId("zombie".into());
    let c = h
        .store
        .claim(&zombie, &h.registry.keys(), 1, 1_000)
        .await
        .unwrap()
        .remove(0);
    let marker = crate::store::NewEntry {
        seq: 0,
        kind: crate::state::EntryKind::StepAmo,
        name: "x".into(),
        input_hash: crate::context::test_support::step_hash(
            crate::state::EntryKind::StepAmo,
            "x",
            &json!(null),
        ),
        state: crate::state::EntryState::Started,
        output: None,
        attempt: 0,
    };
    h.store
        .record_step_started(&c.lease, &[], marker)
        .await
        .unwrap();
    h.store.cancel_run(&id, "stop").await.unwrap();
    h.clock.advance_ms(1_000);
    drive(&h.clock, h.worker.run_once()).await.unwrap();
    assert_eq!(h.run(id).await.status, RunStatus::Cancelled);
    assert_eq!(
        h.journal(id).await[0].state,
        crate::state::EntryState::Indeterminate
    );
}

// ---- error paths through a fault-injecting store ----

fn waits_for_cancel(slot: Arc<Mutex<Option<CancelSignal>>>) -> Script {
    script(move |ctx, _input| {
        let slot = Arc::clone(&slot);
        Box::pin(async move {
            let v = ctx
                .step("s", &(), StepOptions::default(), |st| {
                    *slot.lock().unwrap() = Some(st.cancel.clone());
                    async move {
                        st.cancel.cancelled().await;
                        Ok::<_, AttemptError>(1u8)
                    }
                })
                .await?;
            Ok(json!(v.unwrap()))
        })
    })
}

#[tokio::test]
async fn renewal_failures_presume_the_lease_lost() {
    let slot = Arc::new(Mutex::new(None));
    let (h, flaky) = Harness::flaky(
        |r| r.register(waits_for_cancel(Arc::clone(&slot))).unwrap(),
        |_| {},
    );
    flaky.fail_next("renew", u32::MAX);
    let id = h.start::<Script>(&json!(null)).await;
    h.pass().await;
    assert_eq!(
        h.clock.now_ms(),
        T0 + 20_000,
        "two failed renewals = lease_ms - renew_every_ms"
    );
    assert!(
        slot.lock()
            .unwrap()
            .as_ref()
            .is_some_and(CancelSignal::is_cancelled)
    );
    let r = h.run(id).await;
    assert_eq!(
        r.status,
        RunStatus::Running,
        "no write after the lease is presumed lost"
    );
    assert!(h.journal(id).await.is_empty());
}

#[tokio::test]
async fn a_stalled_renewal_presumes_the_lease_lost_at_its_deadline() {
    // codex M1 review Part 1 #9: `renew` never answers. The renewal deadline (lease_ms − renew_every_ms / 2 after
    // the claim) fires the closure's cancel signal and ends the execution without a write, before the lease
    // (30 s) can expire and be reclaimed.
    let slot = Arc::new(Mutex::new(None));
    let (h, flaky) = Harness::flaky(
        |r| r.register(waits_for_cancel(Arc::clone(&slot))).unwrap(),
        |_| {},
    );
    flaky.stall_next("renew", u32::MAX);
    let id = h.start::<Script>(&json!(null)).await;
    h.pass().await;
    assert_eq!(h.clock.now_ms(), T0 + 25_000, "the renewal deadline");
    assert_eq!(flaky.log().count("renew"), 1, "one renewal, stalled");
    assert!(
        slot.lock()
            .unwrap()
            .as_ref()
            .is_some_and(CancelSignal::is_cancelled)
    );
    let r = h.run(id).await;
    assert_eq!(r.status, RunStatus::Running, "no write after the deadline");
    assert!(h.journal(id).await.is_empty());
}

#[tokio::test]
async fn a_cancel_ends_an_inline_backoff_held_with_a_lock() {
    // codex M1 review Part 1 #9: a run holding a lock sleeps every retry backoff inline (spec 01 §5.1 step 6). A
    // cancel observed by the renewal (at 10 s) ends a 60 s backoff at once, so the run is finalized and the key
    // handed on without waiting out the backoff.
    let attempts = Arc::new(AtomicU32::new(0));
    let a = Arc::clone(&attempts);
    let h = Harness::new(|r| {
        r.register(script(move |ctx, _input| {
            let a = Arc::clone(&a);
            Box::pin(async move {
                ctx.lock("k").await?;
                let opts = StepOptions {
                    retry: crate::RetryPolicy {
                        max_attempts: 5,
                        initial_backoff_ms: 60_000,
                        max_backoff_ms: 60_000,
                        multiplier_x100: 100,
                        jitter_x100: 0,
                    },
                    ..StepOptions::default()
                };
                let v = ctx
                    .step("s", &(), opts, |_st| {
                        let a = Arc::clone(&a);
                        async move {
                            a.fetch_add(1, SeqCst);
                            Err::<u8, _>(AttemptError::retryable("busy", "m"))
                        }
                    })
                    .await?;
                Ok(json!(v.is_ok()))
            })
        }))
        .unwrap();
    });
    let id = h.start::<Script>(&json!(null)).await;
    let pass = h.worker.run_once();
    let cancel = async {
        for _ in 0..1_000 {
            if attempts.load(SeqCst) > 0 {
                break;
            }
            tokio::task::yield_now().await;
        }
        assert_eq!(
            h.store.cancel_run(&id, "stop").await.unwrap(),
            CancelOutcome::Requested
        );
    };
    let (r, ()) = tokio::join!(drive(&h.clock, pass), cancel);
    r.unwrap();
    assert_eq!(h.run(id).await.status, RunStatus::Cancelled);
    assert_eq!(h.clock.now_ms(), T0 + 10_000, "woken by the renewal");
    assert_eq!(attempts.load(SeqCst), 1, "no second attempt");
    assert_eq!(h.mem.lock_holder("k"), None, "the key is released");
}

#[tokio::test]
async fn renewal_reports_cancel_to_the_closure() {
    let slot = Arc::new(Mutex::new(None));
    let h = Harness::new(|r| r.register(waits_for_cancel(Arc::clone(&slot))).unwrap());
    let id = h.start::<Script>(&json!(null)).await;
    let pass = h.worker.run_once();
    let cancel = async {
        for _ in 0..100 {
            if slot.lock().unwrap().is_some() {
                break;
            }
            tokio::task::yield_now().await;
        }
        assert_eq!(
            h.store.cancel_run(&id, "stop").await.unwrap(),
            CancelOutcome::Requested
        );
    };
    let (r, ()) = tokio::join!(drive(&h.clock, pass), cancel);
    r.unwrap();
    // The closure returned only because the renewal fired its cancel signal. No context operation follows the
    // step, so `complete` commits even though a cancel was requested (spec 01 §5.6).
    assert_eq!(h.run(id).await.status, RunStatus::Completed);
    assert_eq!(
        h.journal(id).await[0].output,
        Some(json!(1)),
        "the closure's result is recorded"
    );
}

#[tokio::test]
async fn run_loop_survives_pass_errors_and_repasses_full_batches() {
    let (h, flaky) = Harness::flaky(
        |r| {
            r.register(script(|_ctx, input| Box::pin(async move { Ok(input) })))
                .unwrap();
        },
        |c| c.claim_batch = 1,
    );
    flaky.fail_next("claim", 1);
    flaky.fail_next("next_due_at", 1);
    let a = h.start::<Script>(&json!("a")).await;
    let b = h.start::<Script>(&json!("b")).await;
    let (src, shutdown) = CancelSignal::pair();
    let run = h.worker.run(shutdown);
    let test = async {
        for _ in 0..200 {
            if h.run(a).await.status == RunStatus::Completed
                && h.run(b).await.status == RunStatus::Completed
            {
                break;
            }
            h.clock.advance_ms(1_000);
            for _ in 0..20 {
                tokio::task::yield_now().await;
            }
        }
        src.fire();
    };
    let (r, ()) = tokio::join!(run, test);
    r.unwrap();
    assert_eq!(h.run(a).await.status, RunStatus::Completed);
    assert_eq!(h.run(b).await.status, RunStatus::Completed);
}

#[tokio::test]
async fn startup_errors_are_returned_and_shutdown_release_errors_logged() {
    let slot = Arc::new(Mutex::new(None));
    let (h, flaky) = Harness::flaky(
        |r| r.register(waits_for_cancel(Arc::clone(&slot))).unwrap(),
        |_| {},
    );
    flaky.fail_next("heartbeat_worker", 1);
    assert!(
        h.worker
            .run(CancelSignal::never())
            .await
            .unwrap_err()
            .is_transient()
    );
    flaky.fail_next("requeue_version_missing", 1);
    let r = h.worker.run(CancelSignal::never()).await;
    assert!(r.unwrap_err().is_transient(), "the startup requeue");
    flaky.fail_next("claim", 1);
    assert!(h.worker.run_once().await.unwrap_err().is_transient());

    let id = h.start::<Script>(&json!(null)).await;
    flaky.fail_next("release_lease", u32::MAX);
    let (src, shutdown) = CancelSignal::pair();
    let run = h.worker.run(shutdown);
    let test = async {
        for _ in 0..1_000 {
            if slot.lock().unwrap().is_some() {
                break;
            }
            tokio::task::yield_now().await;
        }
        src.fire();
        for _ in 0..1_000 {
            if let Some(d) = h.clock.next_sleeper_deadline() {
                h.clock.set_ms(d.max(h.clock.now_ms())).unwrap();
            }
            tokio::task::yield_now().await;
        }
    };
    let (r, ()) = tokio::join!(run, test);
    r.unwrap();
    assert_eq!(
        h.run(id).await.status,
        RunStatus::Running,
        "release failed; lease expiry reclaims"
    );
}

#[tokio::test]
async fn cron_ticks_are_materialized_by_the_pass() {
    let h = Harness::new(|r| {
        r.register(script(|ctx, input| {
            Box::pin(async move {
                let tick = ctx.scheduled_tick().map(|t| t.tick_ms);
                Ok(json!([input, tick.is_some()]))
            })
        }))
        .unwrap();
    });
    h.admin
        .schedule(crate::cron::ScheduleSpec::new(
            "every-minute",
            "* * * * *",
            "UTC",
            "script",
            json!("tick"),
        ))
        .await
        .unwrap();
    h.store
        .upsert_schedule(crate::cron::ScheduleSpec::new(
            "ghost",
            "* * * * *",
            "UTC",
            "ghost",
            json!(null),
        ))
        .await
        .unwrap();
    h.clock.advance_ms(60_000);
    let r = h.pass().await;
    assert_eq!(r.ticks_fired, 1);
    assert!(r.loop_immediately());
    h.pass().await;
    let runs = h
        .store
        .list_runs(&crate::store::RunFilter {
            workflow_name: Some("script".into()),
            ..Default::default()
        })
        .await
        .unwrap();
    assert_eq!(runs.len(), 1);
    assert_eq!(runs[0].output, Some(json!(["tick", true])));
}

/// How often [`run_for`] and [`run_while`] let the loop go on between two steps of the clock. Four, the least that was
/// tried, is enough for every test; this is three times that. 50 and 20 made three tests too slow on a busy machine.
const TURNS: usize = 12;

/// How often a test lets the loop go on before it changes something: less than [`TURNS`], so before the first step of
/// the clock.
const BEFORE_THE_CLOCK: usize = TURNS - 2;

/// Runs the worker loop for `ms` of simulated time in steps of 100 ms, with every wake hint dropped.
async fn run_for(h: &Harness, ms: u64) {
    h.wake.set_drop_hints(true);
    let (src, shutdown) = CancelSignal::pair();
    let run = h.worker.run(shutdown);
    let test = async {
        for _ in 0..ms / 100 {
            for _ in 0..TURNS {
                tokio::task::yield_now().await;
            }
            h.clock.advance_ms(100);
        }
        for _ in 0..TURNS {
            tokio::task::yield_now().await;
        }
        src.fire();
        for _ in 0..1_000 {
            if h.worker.inner.inflight_count() == 0 {
                break;
            }
            tokio::task::yield_now().await;
            h.clock.advance_ms(100);
        }
    };
    let (r, ()) = tokio::join!(run, test);
    r.unwrap();
}

fn every_second(name: &str, workflow: &str) -> crate::cron::ScheduleSpec {
    crate::cron::ScheduleSpec::new(name, "* * * * * *", "UTC", workflow, json!("tick"))
}

/// The wait between passes ends at the next tick of a schedule, not at the poll interval (agy M1 review Part 1 #6):
/// a schedule that fires every second skips no tick on an idle worker that polls once a minute. A schedule that is
/// left due (its workflow is not registered) does not change that.
#[tokio::test]
async fn idle_worker_wakes_for_every_tick() {
    let h = Harness::with_config(
        |r| {
            r.register(script(|_ctx, input| Box::pin(async move { Ok(input) })))
                .unwrap();
        },
        |c| c.poll_interval_ms = 60_000,
    );
    h.admin
        .schedule(every_second("live", "script"))
        .await
        .unwrap();
    h.admin
        .schedule(every_second("left-due", "ghost"))
        .await
        .unwrap();
    run_for(&h, 5_050).await;
    let live = &h.store.list_schedules().await.unwrap()[1];
    assert_eq!(live.spec.name, "live");
    assert_eq!(live.last_tick_ms, Some(T0 + 5_000));
    assert_eq!(live.skipped_ticks, 0);
    let runs = h.store.list_runs(&Default::default()).await.unwrap();
    assert_eq!(runs.len(), 5);
    assert!(runs.iter().all(|r| r.status == RunStatus::Completed));
}

/// The same while every slot is taken and due runs wait: they are the pass's business, not the wait's.
#[tokio::test]
async fn busy_worker_wakes_for_every_tick() {
    let slot = Arc::new(Mutex::new(None));
    let h = Harness::with_config(
        |r| r.register(waits_for_cancel(Arc::clone(&slot))).unwrap(),
        |c| {
            c.poll_interval_ms = 60_000;
            c.max_concurrent_runs = 1;
        },
    );
    let blocker = h.start::<Script>(&json!(null)).await;
    let waiting = h.start::<Script>(&json!(null)).await;
    h.admin
        .schedule(every_second("live", "script"))
        .await
        .unwrap();
    run_for(&h, 5_050).await;
    let live = &h.store.list_schedules().await.unwrap()[0];
    assert_eq!(live.last_tick_ms, Some(T0 + 5_000));
    assert_eq!(live.skipped_ticks, 0);
    assert_eq!(h.run(waiting).await.claim_count, 0);
    assert_eq!(h.run(blocker).await.claim_count, 1);
}

/// `RunAdmin::schedule` applies its payload limit to the input and publishes a hint for an enabled schedule.
#[tokio::test]
async fn admin_schedule_limit_and_hint() {
    let h = Harness::new(|r| r.register(sleeper_body()).unwrap());
    let signal = crate::mem::MemWake::new();
    let admin = crate::admin::RunAdmin::new(
        Arc::clone(&h.store),
        Arc::clone(&h.registry),
        Some(Arc::new(signal.clone())),
    )
    .with_payload_max(16);
    let mut spec = every_second("s", "script");
    spec.input = json!("x".repeat(15));
    assert_eq!(
        admin.schedule(spec.clone()).await,
        Err(ZaaminError::PayloadTooLarge {
            what: "input",
            size: 17,
            max: 16
        })
    );
    assert!(h.store.list_schedules().await.unwrap().is_empty());
    assert_eq!(signal.hints_published(), 0);
    spec.input = json!("x".repeat(14));
    let id = admin.schedule(spec.clone()).await.unwrap();
    assert_eq!(signal.hints_published(), 1);
    spec.enabled = false;
    assert_eq!(admin.schedule(spec).await.unwrap(), id);
    assert_eq!(signal.hints_published(), 1);
}

fn echo() -> Script {
    script(|_ctx, input| Box::pin(async move { Ok(input) }))
}

/// When the worker row of `w1` was last refreshed.
fn last_seen(h: &Harness) -> i64 {
    h.mem
        .worker_row(&WorkerId("w1".into()))
        .unwrap()
        .last_seen_at_ms
}

/// Other workers take a worker without a fresh heartbeat for dead and park the runs only it serves (spec 01 §9.4).
/// So the heartbeat does not depend on any other step of the pass: not on one that keeps failing.
#[tokio::test]
async fn a_failing_step_of_the_pass_does_not_stop_the_heartbeat() {
    for method in [
        "claim",
        "sweep_expired_promises",
        "mark_version_missing",
        "materialize_due_ticks",
    ] {
        let (h, flaky) = Harness::flaky(|r| r.register(echo()).unwrap(), |_| {});
        h.pass().await;
        assert_eq!(last_seen(&h), T0, "{method}");
        flaky.fail_next(method, u32::MAX);
        for period in 1..=4 {
            h.clock.advance_ms(h.worker.config().heartbeat_every_ms);
            assert!(h.worker.run_once().await.is_err(), "{method}");
            assert_eq!(last_seen(&h), T0 + period * 10_000, "{method}");
            // Nor the requeue.
            let requeues = flaky.log().count("requeue_version_missing");
            assert_eq!(i64::try_from(requeues).unwrap(), 1 + period, "{method}");
        }
    }
}

/// A heartbeat that failed is tried again in the next pass, not a period later, and the pass reports the failure.
#[tokio::test]
async fn a_failed_heartbeat_is_tried_again_in_the_next_pass() {
    let (h, flaky) = Harness::flaky(|r| r.register(echo()).unwrap(), |_| {});
    h.pass().await;
    h.clock.advance_ms(10_000);
    flaky.fail_next("heartbeat_worker", 1);
    let id = h.start::<Script>(&json!(1)).await;
    assert!(h.worker.run_once().await.is_err());
    assert_eq!(last_seen(&h), T0);
    assert_eq!(
        h.run(id).await.status,
        RunStatus::Completed,
        "the rest of the pass still ran"
    );
    h.clock.advance_ms(1);
    h.pass().await;
    assert_eq!(last_seen(&h), T0 + 10_001);
}

/// The wait between passes ends at the next heartbeat, whatever the poll interval: an idle worker that polls once a
/// minute is not taken for dead.
#[tokio::test]
async fn an_idle_worker_heartbeats_between_its_polls() {
    let (h, flaky) = Harness::flaky(
        |r| r.register(echo()).unwrap(),
        |c| {
            c.poll_interval_ms = 60_000;
            c.heartbeat_every_ms = 1_000;
        },
    );
    run_for(&h, 3_500).await;
    assert_eq!(last_seen(&h), T0 + 3_000);
    assert_eq!(flaky.log().count("heartbeat_worker"), 4);
    assert!(
        flaky.log().count("claim") <= 6,
        "a pass per heartbeat, no spinning: {}",
        flaky.log().count("claim")
    );
}

/// A heartbeat that keeps failing does not make the loop spin: it is tried again after the poll interval.
#[tokio::test]
async fn a_heartbeat_that_keeps_failing_does_not_make_the_loop_spin() {
    let (h, flaky) = Harness::flaky(
        |r| r.register(echo()).unwrap(),
        |c| {
            c.poll_interval_ms = 500;
            c.heartbeat_every_ms = 1_000;
        },
    );
    // The startup heartbeat must succeed, so the faults are armed while the loop runs.
    let ((), ()) = tokio::join!(run_for(&h, 3_500), async {
        for _ in 0..BEFORE_THE_CLOCK {
            tokio::task::yield_now().await;
        }
        flaky.fail_next("heartbeat_worker", u32::MAX);
    });
    let beats = flaky.log().count("heartbeat_worker");
    assert!((5..=9).contains(&beats), "{beats}");
}

/// `run_once` executes inside the pass; while a long step runs there, the heartbeat goes on.
#[tokio::test]
async fn a_long_pass_heartbeats_while_its_runs_execute() {
    let clock: Arc<Mutex<Option<Arc<crate::testkit::SimulatedClock>>>> = Arc::default();
    let c = Arc::clone(&clock);
    let (h, flaky) = Harness::flaky(
        move |r| {
            r.register(script(move |ctx, _input| {
                let c = Arc::clone(&c);
                Box::pin(async move {
                    let v = ctx
                        .step("s", &(), StepOptions::default(), |_st| {
                            let clock = c.lock().unwrap().clone().unwrap();
                            async move {
                                crate::inject::Sleeper::sleep_ms(&*clock, 95_000).await;
                                Ok::<_, AttemptError>(1u8)
                            }
                        })
                        .await?;
                    Ok(json!(v.unwrap()))
                })
            }))
            .unwrap();
        },
        |_| {},
    );
    *clock.lock().unwrap() = Some(Arc::clone(&h.clock));
    let id = h.start::<Script>(&json!(null)).await;
    h.pass().await;
    assert_eq!(h.run(id).await.status, RunStatus::Completed);
    assert_eq!(h.clock.now_ms(), T0 + 95_000);
    assert_eq!(last_seen(&h), T0 + 90_000);
    assert_eq!(
        flaky.log().count("heartbeat_worker"),
        9,
        "every 10 s of the 95 s"
    );
}

/// A worker clock that was set back does not stop the heartbeat until it has caught up.
#[tokio::test]
async fn a_clock_set_back_does_not_stop_the_heartbeat() {
    let h = Harness::new(|r| r.register(echo()).unwrap());
    h.pass().await;
    h.clock.advance_ms(1_000);
    guard(&h.worker.inner.periodic).last_heartbeat_ms = Some(T0 + 3_600_000);
    h.pass().await;
    assert_eq!(last_seen(&h), T0 + 1_000);
}

/// A cancel that was accepted wins over the reclaim limit: the run ends `cancelled`, not `failed`.
#[tokio::test]
async fn a_cancelled_run_over_the_reclaim_limit_ends_cancelled() {
    let h = Harness::with_config(|r| r.register(echo()).unwrap(), |c| c.max_reclaims = 1);
    let id = h.start::<Script>(&json!(1)).await;
    let zombie = WorkerId("zombie".into());
    for n in 0..2 {
        h.store
            .claim(&zombie, &h.registry.keys(), 1, 1_000)
            .await
            .unwrap();
        if n == 1 {
            assert_eq!(
                h.store.cancel_run(&id, "stop").await.unwrap(),
                CancelOutcome::Requested
            );
        }
        h.clock.advance_ms(1_000);
    }
    h.pass().await;
    let r = h.run(id).await;
    assert_eq!((r.status, r.reclaim_count), (RunStatus::Cancelled, 2));
    assert_eq!(r.failure, None);
}

/// A child's input is measured in stored form, like every other payload.
#[tokio::test]
async fn a_child_input_is_measured_in_stored_form() {
    // 22 bytes as printed, 18 as stored, so three of them are 70 and 58.
    let input = json!(vec![1.234_567_890_123_456_8e17_f64; 3]);
    assert_eq!(input.to_string().len(), 70);
    assert_eq!(
        crate::limits::normalized_json(input.clone())
            .to_string()
            .len(),
        58
    );
    let h = Harness::with_config(
        |r| {
            r.register(script(move |ctx, n| {
                let input = input.clone();
                Box::pin(async move {
                    if n == json!("parent") {
                        ctx.enqueue_child::<Script>(
                            "c",
                            &input,
                            crate::handles::ChildOptions::default(),
                        )
                        .await?;
                    }
                    Ok(json!(0))
                })
            }))
            .unwrap();
        },
        |c| c.payload_max_bytes = 60,
    );
    let id = h.start::<Script>(&json!("parent")).await;
    h.pass().await;
    let r = h.run(id).await;
    assert_eq!(r.status, RunStatus::Completed, "{:?}", r.failure);
}

/// Polls `fut` while the clock moves on in steps of 100 ms, for `ms`; returns whether it ended.
async fn run_while<F: std::future::Future>(h: &Harness, ms: u64, fut: F) -> bool {
    let clock = async {
        for _ in 0..ms / 100 {
            for _ in 0..TURNS {
                tokio::task::yield_now().await;
            }
            h.clock.advance_ms(100);
        }
        for _ in 0..TURNS {
            tokio::task::yield_now().await;
        }
    };
    matches!(
        futures::future::select(std::pin::pin!(fut), std::pin::pin!(clock)).await,
        futures::future::Either::Left(_)
    )
}

/// A step of the pass that does not answer (a long delete, a lock) does not stop the heartbeat: not of the loop, and
/// not of a single pass.
#[tokio::test]
async fn a_step_that_does_not_answer_does_not_stop_the_heartbeat() {
    for method in ["claim", "sweep_expired_promises", "materialize_due_ticks"] {
        for looping in [true, false] {
            let (h, flaky) = Harness::flaky(
                |r| r.register(echo()).unwrap(),
                |c| c.heartbeat_every_ms = 500,
            );
            h.pass().await;
            flaky.stall_next(method, u32::MAX);
            let (_src, shutdown) = CancelSignal::pair();
            let ended = if looping {
                run_while(&h, 2_100, h.worker.run(shutdown)).await
            } else {
                run_while(&h, 2_100, h.worker.run_once()).await
            };
            assert!(!ended, "{method} stalls");
            assert_eq!(last_seen(&h), T0 + 2_000, "{method}, looping = {looping}");
        }
    }
}

/// One heartbeat that does not answer, or fails, is sent again within a period, whatever the poll interval: the worker
/// stays alive for the others, who wait three periods.
#[tokio::test]
async fn one_lost_heartbeat_is_made_up_for_within_a_period() {
    for stalls in [true, false] {
        let (h, flaky) = Harness::flaky(
            |r| r.register(echo()).unwrap(),
            |c| {
                c.poll_interval_ms = 60_000;
                c.heartbeat_every_ms = 1_000;
            },
        );
        let (_src, shutdown) = CancelSignal::pair();
        let run = h.worker.run(shutdown);
        let lose = async {
            for _ in 0..BEFORE_THE_CLOCK {
                tokio::task::yield_now().await;
            }
            if stalls {
                flaky.stall_next("heartbeat_worker", 1);
            } else {
                flaky.fail_next("heartbeat_worker", 1);
            }
        };
        // Lost at 1,000 ms, and sent again half a period later.
        let (ended, ()) = tokio::join!(run_while(&h, 1_600, run), lose);
        assert!(!ended);
        assert_eq!(last_seen(&h), T0 + 1_500, "stalls = {stalls}");
    }
}

/// A requeue that takes long or does not answer delays no heartbeat: not at startup, and not later. Nor does a wake
/// signal that is slow to subscribe.
#[tokio::test]
async fn a_requeue_that_does_not_answer_does_not_stop_the_heartbeat() {
    for from_start in [true, false] {
        let (h, flaky) = Harness::flaky(
            |r| r.register(echo()).unwrap(),
            |c| c.heartbeat_every_ms = 500,
        );
        let (_src, shutdown) = CancelSignal::pair();
        let run = h.worker.run(shutdown);
        let stall = async {
            for _ in 0..if from_start { 0 } else { BEFORE_THE_CLOCK } {
                tokio::task::yield_now().await;
            }
            flaky.stall_next("requeue_version_missing", u32::MAX);
        };
        let (ended, ()) = tokio::join!(run_while(&h, 2_100, run), stall);
        assert!(!ended);
        assert_eq!(last_seen(&h), T0 + 2_000, "from_start = {from_start}");
    }
}

/// A single pass requeues this worker's parked runs at its end when a period has passed since the last requeue,
/// although its heartbeats went on meanwhile, and reports it.
#[tokio::test]
async fn a_long_pass_requeues_its_parked_runs() {
    let clock: Arc<Mutex<Option<Arc<crate::testkit::SimulatedClock>>>> = Arc::default();
    let c = Arc::clone(&clock);
    let h = Harness::new(move |r| {
        r.register(script(move |ctx, _input| {
            let c = Arc::clone(&c);
            Box::pin(async move {
                let v = ctx
                    .step("s", &(), StepOptions::default(), |_st| {
                        let clock = c.lock().unwrap().clone().unwrap();
                        async move {
                            crate::inject::Sleeper::sleep_ms(&*clock, 12_000).await;
                            Ok::<_, AttemptError>(1u8)
                        }
                    })
                    .await?;
                Ok(json!(v.unwrap()))
            })
        }))
        .unwrap();
    });
    *clock.lock().unwrap() = Some(Arc::clone(&h.clock));
    let parked = h.start::<Script>(&json!(0)).await;
    assert_eq!(h.store.mark_version_missing(&[], 1, 10).await.unwrap(), 1);
    assert_eq!(h.run(parked).await.status, RunStatus::VersionMissing);
    h.start::<Script>(&json!(1)).await;
    let first = h.pass().await;
    assert_eq!((first.claimed, first.requeued), (1, 1));
    assert!(first.loop_immediately());
    assert_eq!(h.run(parked).await.status, RunStatus::Queued);
    // The same in later passes: each takes 12 s and heartbeats at 10 s, so a heartbeat is never due at its end.
    assert_eq!(h.pass().await.claimed, 1);
    let parked = h.start::<Script>(&json!(2)).await;
    assert_eq!(h.store.mark_version_missing(&[], 1, 10).await.unwrap(), 1);
    h.start::<Script>(&json!(3)).await;
    assert_eq!(h.pass().await.requeued, 1);
    assert_eq!(h.run(parked).await.status, RunStatus::Queued);
}

/// A requeue that failed is tried again in the next pass, like a heartbeat that failed.
#[tokio::test]
async fn a_failed_requeue_is_tried_again_in_the_next_pass() {
    let (h, flaky) = Harness::flaky(|r| r.register(echo()).unwrap(), |_| {});
    let parked = h.start::<Script>(&json!(0)).await;
    assert_eq!(h.store.mark_version_missing(&[], 1, 10).await.unwrap(), 1);
    flaky.fail_next("requeue_version_missing", 1);
    assert!(h.worker.run_once().await.is_err());
    assert_eq!(h.run(parked).await.status, RunStatus::VersionMissing);
    assert_eq!(h.pass().await.requeued, 1);
}

/// The heartbeat goes on while the worker shuts down: its runs have `shutdown_grace_ms` to end.
#[tokio::test]
async fn the_heartbeat_goes_on_during_the_shutdown_grace() {
    let slot = Arc::new(Mutex::new(None));
    let h = Harness::with_config(
        |r| r.register(waits_for_cancel(Arc::clone(&slot))).unwrap(),
        |c| {
            c.heartbeat_every_ms = 500;
            c.shutdown_grace_ms = 60_000;
        },
    );
    h.start::<Script>(&json!(null)).await;
    let (src, shutdown) = CancelSignal::pair();
    let stop = async {
        for _ in 0..1_000 {
            if slot.lock().unwrap().is_some() {
                break;
            }
            tokio::task::yield_now().await;
        }
        src.fire();
    };
    let (ended, ()) = tokio::join!(run_while(&h, 2_100, h.worker.run(shutdown)), stop);
    assert!(!ended, "the grace has not passed");
    assert_eq!(last_seen(&h), T0 + 2_000);
}

/// The loop's own requeue: a run that another worker parked while this one runs is requeued within a heartbeat period,
/// and the loop is woken for it, with no hint and a poll interval of a minute. A requeue that failed is repeated after
/// the poll interval at the latest, not a whole period later.
#[tokio::test]
async fn the_loop_requeues_and_runs_what_another_worker_parked() {
    for (poll, every, fails, done_by) in [(60_000, 500, 0, 1_100), (200, 1_000, 1, 1_500)] {
        let (h, flaky) = Harness::flaky(
            |r| r.register(echo()).unwrap(),
            |c| {
                c.poll_interval_ms = poll;
                c.heartbeat_every_ms = every;
            },
        );
        h.wake.set_drop_hints(true);
        let (_src, shutdown) = CancelSignal::pair();
        let run = h.worker.run(shutdown);
        let parked = Mutex::new(None);
        let park = async {
            for _ in 0..BEFORE_THE_CLOCK {
                tokio::task::yield_now().await;
            }
            // Not yet due for this worker, and parked by one that does not see its row any more.
            let id = h.start::<Script>(&json!(1)).await;
            h.clock.advance_ms(2);
            assert_eq!(h.mem.mark_version_missing(&[], 1, 10).await.unwrap(), 1);
            flaky.fail_next("requeue_version_missing", fails);
            *parked.lock().unwrap() = Some(id);
        };
        let (ended, ()) = tokio::join!(run_while(&h, done_by, run), park);
        assert!(!ended);
        let id = parked.lock().unwrap().unwrap();
        let r = h.run(id).await;
        assert_eq!(r.status, RunStatus::Completed, "poll = {poll}");
    }
}

/// `run_once` requeues once per heartbeat period, not in every pass.
#[tokio::test]
async fn run_once_requeues_once_per_period() {
    let (h, flaky) = Harness::flaky(|r| r.register(echo()).unwrap(), |_| {});
    for _ in 0..3 {
        h.pass().await;
        h.clock.advance_ms(1_000);
    }
    assert_eq!(flaky.log().count("requeue_version_missing"), 1);
    assert_eq!(flaky.log().count("heartbeat_worker"), 1);
    h.clock.advance_ms(7_000);
    h.pass().await;
    assert_eq!(flaky.log().count("requeue_version_missing"), 2);
}

/// A heartbeat that has not answered after half a period gets another one beside it and is not given up for it, so a
/// slow store does not cost the worker its liveness. At most four are outstanding.
#[tokio::test]
async fn unanswered_heartbeats_wait_beside_each_other() {
    let h = Harness::with_config(
        |r| r.register(echo()).unwrap(),
        |c| c.heartbeat_every_ms = 1_000,
    );
    let gate = crate::testkit::Gate::new();
    let store: Arc<dyn crate::store::JournalStore> = crate::testkit::FaultyStore::with_parts(
        Arc::clone(&h.mem) as Arc<dyn crate::store::JournalStore>,
        crate::testkit::CallLog::new(),
        Some(Arc::clone(&gate)),
    );
    let cfg = h.worker.config().clone();
    let w = Harness::worker_with(&h.clock, &store, &h.wake, &h.ids, &h.registry, cfg);
    let (_src, shutdown) = CancelSignal::pair();
    let mut run = std::pin::pin!(w.run(shutdown));
    let waiting = || {
        let names = gate.waiting();
        names.iter().filter(|m| **m == "heartbeat_worker").count()
    };
    assert!(futures::poll!(run.as_mut()).is_pending());
    assert!(
        gate.open_method("heartbeat_worker"),
        "the first one, at startup"
    );
    // Nothing is answered: one more every half period, from 1,000 ms on, and four at most.
    let mut seen = Vec::new();
    for _ in 0..8 {
        assert!(futures::poll!(run.as_mut()).is_pending());
        seen.push(waiting());
        h.clock.advance_ms(500);
    }
    assert_eq!(seen, [0, 0, 1, 2, 3, 4, 1, 2]);
    // The oldest one answers: it counts, and the next one is sent a period later.
    assert!(gate.open_method("heartbeat_worker"));
    assert!(futures::poll!(run.as_mut()).is_pending());
    let now = h.clock.now_ms();
    assert_eq!(last_seen(&h), now);
    let left = waiting();
    for _ in 0..9 {
        h.clock.advance_ms(100);
        assert!(futures::poll!(run.as_mut()).is_pending());
        assert_eq!(waiting(), left);
    }
    h.clock.advance_ms(100);
    assert!(futures::poll!(run.as_mut()).is_pending());
    assert_eq!(waiting(), left + 1);
}

/// A shutdown ends a startup that does not answer.
#[tokio::test]
async fn a_shutdown_ends_a_startup_that_does_not_answer() {
    let (h, flaky) = Harness::flaky(|r| r.register(echo()).unwrap(), |_| {});
    flaky.stall_next("requeue_version_missing", u32::MAX);
    let (src, shutdown) = CancelSignal::pair();
    let run = h.worker.run(shutdown);
    let stop = async {
        for _ in 0..20 {
            tokio::task::yield_now().await;
        }
        src.fire();
    };
    let (r, ()) = tokio::join!(run, stop);
    r.unwrap();
    let row = h.mem.worker_row(&WorkerId("w1".into())).unwrap();
    assert!(row.stopped_at_ms.is_some());
}

/// The requeue at the end of a single pass may take long; the pass heartbeats beside it.
#[tokio::test]
async fn a_single_pass_heartbeats_beside_its_requeue() {
    let (h, flaky) = Harness::flaky(
        |r| r.register(echo()).unwrap(),
        |c| c.heartbeat_every_ms = 500,
    );
    flaky.stall_next("requeue_version_missing", u32::MAX);
    assert!(!run_while(&h, 2_100, h.worker.run_once()).await);
    assert!(last_seen(&h) >= T0 + 1_500, "{}", last_seen(&h) - T0);
}
