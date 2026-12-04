//! SEC-EFF-04 and the zaamin part of SEC-EFF-05 (spec 14 §10, INV-09; spec 01 §5.1, §5.6).
//!
//! An approved intent runs as `step_at_most_once("exec:{id}")`. A crash between its start marker and its
//! result leaves the outcome unknown: replay answers `StepIndeterminate` and never calls the closure again.
//! A cancel of the run while the closure runs only fires `StepCtx::cancel`; the engine keeps awaiting the
//! closure and records what it returns. A cancel followed by a crash finalizes the run without replaying
//! the body, and the marker becomes `indeterminate` (the daromadar reconciler repairs its ledger row,
//! spec 12 §10.3).

use std::sync::atomic::{AtomicU32, Ordering::SeqCst};
use std::sync::{Arc, Mutex};

use serde_json::json;

use crate::cancel::CancelSignal;
use crate::context::test_support::{Harness, Script, drive, script, step_hash};
use crate::ids::WorkerId;
use crate::state::{EntryKind, EntryState, RunStatus};
use crate::step::{AmoOptions, AttemptError, StepError};
use crate::store::{CancelOutcome, NewEntry};

const EXEC: &str = "exec:0190f3a2-7b1c-7def-8000-0000000000e1";

/// A workflow whose body runs `exec:{id}` at most once; it counts body runs and closure runs and returns
/// how the step ended.
fn exec_workflow(bodies: Arc<AtomicU32>, effects: Arc<AtomicU32>) -> Script {
    script(move |ctx, _input| {
        bodies.fetch_add(1, SeqCst);
        let effects = Arc::clone(&effects);
        Box::pin(async move {
            let out = ctx
                .step_at_most_once(EXEC, &(), AmoOptions::default(), move |_s| async move {
                    effects.fetch_add(1, SeqCst);
                    Ok::<_, AttemptError>(json!("appended"))
                })
                .await?;
            Ok(match out {
                Ok(v) => json!({"done": v}),
                Err(StepError::Indeterminate(i)) => {
                    json!({"indeterminate": i.step, "seq": i.seq, "started_at_ms": i.started_at_ms})
                }
                Err(StepError::Failed(f)) => json!({"failed": f.code}),
            })
        })
    })
}

/// The start marker of `exec:{id}` at seq 0, as `record_step_started` writes it.
fn marker() -> NewEntry {
    NewEntry {
        seq: 0,
        kind: EntryKind::StepAmo,
        name: EXEC.into(),
        input_hash: step_hash(EntryKind::StepAmo, EXEC, &json!(null)),
        state: EntryState::Started,
        output: None,
        attempt: 0,
    }
}

/// A worker that died after committing the marker: claims the run, writes the marker, and is never heard
/// from again. Returns when its lease has expired.
async fn crash_after_marker(h: &Harness) -> i64 {
    let zombie = WorkerId("crashed".into());
    let claim = h
        .store
        .claim(&zombie, &h.registry.keys(), 1, 1_000)
        .await
        .unwrap()
        .remove(0);
    h.store
        .record_step_started(&claim.lease, &[], marker())
        .await
        .unwrap();
    let started = h.journal(claim.lease.run_id).await[0]
        .started_at_ms
        .unwrap();
    h.clock.advance_ms(1_000);
    started
}

#[tokio::test]
async fn sec_eff_04_replay_with_marker_and_no_result_is_indeterminate() {
    let (bodies, effects) = (Arc::new(AtomicU32::new(0)), Arc::new(AtomicU32::new(0)));
    let (b, e) = (Arc::clone(&bodies), Arc::clone(&effects));
    let h = Harness::new(move |reg| reg.register(exec_workflow(b, e)).unwrap());
    let id = h.start::<Script>(&json!(null)).await;
    let started = crash_after_marker(&h).await;

    // The next worker replays: the marker has no result, so the outcome is unknown.
    h.pass().await;
    let run = h.run(id).await;
    assert_eq!(run.status, RunStatus::Completed);
    assert_eq!(
        run.output,
        Some(json!({"indeterminate": EXEC, "seq": 0, "started_at_ms": started}))
    );
    assert_eq!(effects.load(SeqCst), 0, "the closure is never called again");
    assert_eq!(h.journal(id).await[0].state, EntryState::Indeterminate);
    assert_eq!(
        bodies.load(SeqCst),
        1,
        "the body replayed once, after the crash"
    );

    // Nothing retries it later either.
    h.clock.advance_ms(60_000);
    h.pass().await;
    assert_eq!(effects.load(SeqCst), 0);
    assert_eq!(h.journal(id).await.len(), 1);
}

#[tokio::test]
async fn sec_eff_04_panic_in_the_closure_is_indeterminate_never_retried() {
    let calls = Arc::new(AtomicU32::new(0));
    let c = Arc::clone(&calls);
    let h = Harness::new(move |reg| {
        reg.register(script(move |ctx, _input| {
            let c = Arc::clone(&c);
            Box::pin(async move {
                let out = ctx
                    .step_at_most_once(EXEC, &(), AmoOptions::default(), move |_s| async move {
                        // The handler dies mid-effect on every call; the engine must not call it twice.
                        if c.fetch_add(1, SeqCst) < u32::MAX {
                            panic!("handler crashed mid-effect");
                        }
                        Ok::<_, AttemptError>(1u8)
                    })
                    .await?;
                Ok(json!(matches!(out, Err(StepError::Indeterminate(_)))))
            })
        }))
        .unwrap();
    });
    let id = h.start::<Script>(&json!(null)).await;
    h.pass().await;
    assert_eq!(h.run(id).await.output, Some(json!(true)));
    assert_eq!(h.journal(id).await[0].state, EntryState::Indeterminate);
    h.clock.advance_ms(60_000);
    h.pass().await;
    assert_eq!(calls.load(SeqCst), 1, "an unknown outcome is never retried");
}

#[tokio::test]
async fn sec_eff_05_cancel_then_crash_finalizes_without_replay() {
    let (bodies, effects) = (Arc::new(AtomicU32::new(0)), Arc::new(AtomicU32::new(0)));
    let (b, e) = (Arc::clone(&bodies), Arc::clone(&effects));
    let h = Harness::new(move |reg| reg.register(exec_workflow(b, e)).unwrap());
    let id = h.start::<Script>(&json!(null)).await;

    // The approved intent runs (marker committed); the owner cancels; the daemon dies before the handler
    // returns. The order of marker and cancel inside the crashed worker does not matter to the restart.
    let zombie = WorkerId("crashed".into());
    let claim = h
        .store
        .claim(&zombie, &h.registry.keys(), 1, 1_000)
        .await
        .unwrap()
        .remove(0);
    h.store
        .record_step_started(&claim.lease, &[], marker())
        .await
        .unwrap();
    assert_eq!(
        h.admin.cancel(&id, "owner cancel").await.unwrap(),
        CancelOutcome::Requested
    );
    h.clock.advance_ms(1_000);

    // Restart: the run is finalized as cancelled without replaying its body.
    h.pass().await;
    assert_eq!(h.run(id).await.status, RunStatus::Cancelled);
    assert_eq!(bodies.load(SeqCst), 0, "no replay of the body");
    assert_eq!(effects.load(SeqCst), 0, "nothing is retried");
    let journal = h.journal(id).await;
    assert_eq!(journal.len(), 1);
    assert_eq!(
        journal[0].state,
        EntryState::Indeterminate,
        "finalize marks the started marker indeterminate"
    );
}

#[tokio::test]
async fn sec_eff_05_cancel_without_crash_records_the_handler_outcome() {
    let slot: Arc<Mutex<Option<CancelSignal>>> = Arc::new(Mutex::new(None));
    let effects = Arc::new(AtomicU32::new(0));
    let (sl, ef) = (Arc::clone(&slot), Arc::clone(&effects));
    let h = Harness::new(move |reg| {
        reg.register(script(move |ctx, _input| {
            let sl = Arc::clone(&sl);
            let ef = Arc::clone(&ef);
            Box::pin(async move {
                let out = ctx
                    .step_at_most_once(EXEC, &(), AmoOptions::default(), move |st| {
                        *sl.lock().unwrap() = Some(st.cancel.clone());
                        async move {
                            // The handler keeps running until it sees the cancel, then finishes its
                            // effect and reports it.
                            st.cancel.cancelled().await;
                            ef.fetch_add(1, SeqCst);
                            Ok::<_, AttemptError>(json!("appended after cancel"))
                        }
                    })
                    .await?;
                assert!(out.is_ok());
                // The next context operation observes the cancel.
                ctx.check_cancelled()?;
                Ok(json!("not reached"))
            })
        }))
        .unwrap();
    });
    let id = h.start::<Script>(&json!(null)).await;
    let pass = h.worker.run_once();
    let cancel = async {
        for _ in 0..1_000 {
            if slot.lock().unwrap().is_some() {
                break;
            }
            tokio::task::yield_now().await;
        }
        assert!(slot.lock().unwrap().is_some(), "the handler started");
        assert_eq!(
            h.store.cancel_run(&id, "owner cancel").await.unwrap(),
            CancelOutcome::Requested
        );
    };
    let (r, ()) = tokio::join!(drive(&h.clock, pass), cancel);
    r.unwrap();

    assert!(
        slot.lock().unwrap().as_ref().unwrap().is_cancelled(),
        "the cancel reached the handler as StepCtx::cancel"
    );
    assert_eq!(
        effects.load(SeqCst),
        1,
        "the handler was awaited, not dropped"
    );
    let journal = h.journal(id).await;
    assert_eq!(journal[0].state, EntryState::Completed);
    assert_eq!(
        journal[0].output,
        Some(json!("appended after cancel")),
        "the returned outcome is recorded"
    );
    assert_eq!(h.run(id).await.status, RunStatus::Cancelled);
}
