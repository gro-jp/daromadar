//! SEC-APR-02 (spec 14 §10, INV-08): an approval is a named promise `approval:<id>` (spec 01 §5.2). A
//! decision that arrives before the workflow awaits the promise is delivered once, and the first write wins:
//! a later different decision is a conflict that changes nothing, the same decision again is a duplicate.

use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering::SeqCst};

use serde_json::json;

use crate::context::test_support::{Harness, Script, script};
use crate::error::ZaaminError;
use crate::promise::{Deadline, PromiseSettlement, Rejection, Settlement};
use crate::state::RunStatus;
use crate::step::StepOptions;
use crate::store::ResolveOutcome;
use crate::testkit::MemEnv;
use crate::testkit::contract::{cases, run_case};

const PROMISE: &str = "approval:0190f3a2-7b1c-7def-8000-000000000001";

/// A workflow that awaits the approval and then runs one step with the delivered decision, counting how
/// often the step body runs and recording what it saw.
fn approval_workflow(runs: Arc<AtomicU32>, seen: Arc<std::sync::Mutex<Vec<String>>>) -> Script {
    script(move |ctx, _input| {
        let runs = Arc::clone(&runs);
        let seen = Arc::clone(&seen);
        Box::pin(async move {
            let decision = match ctx.await_promise::<String>(PROMISE, Deadline::None).await? {
                Settlement::Resolved(v) => v,
                other => format!("{other:?}"),
            };
            let out = ctx
                .step("exec", &decision, StepOptions::default(), |_s| {
                    let runs = Arc::clone(&runs);
                    let seen = Arc::clone(&seen);
                    let decision = decision.clone();
                    async move {
                        runs.fetch_add(1, SeqCst);
                        seen.lock().unwrap().push(decision.clone());
                        Ok(decision)
                    }
                })
                .await?;
            Ok(json!(out.unwrap()))
        })
    })
}

#[tokio::test]
async fn sec_apr_02_decision_before_await_delivered_once_first_write_wins() {
    let runs = Arc::new(AtomicU32::new(0));
    let seen = Arc::new(std::sync::Mutex::new(Vec::new()));
    let (r, s) = (Arc::clone(&runs), Arc::clone(&seen));
    let h = Harness::new(move |reg| reg.register(approval_workflow(r, s)).unwrap());
    let id = h.start::<Script>(&json!(null)).await;

    // The owner decides before the workflow reached its await.
    let first = h
        .resolver
        .resolve(&id, PROMISE, &"allow_once", "owner")
        .await;
    assert_eq!(first.unwrap(), ResolveOutcome::Settled);
    // A second, different decision loses; the same decision again is a duplicate.
    let want = PromiseSettlement::Resolved(json!("allow_once"));
    let late = h.resolver.resolve(&id, PROMISE, &"deny", "owner").await;
    assert_eq!(late.unwrap(), ResolveOutcome::Conflict(want.clone()));
    let reject = Rejection {
        code: "denied".into(),
        message: "no".into(),
    };
    let late = h.resolver.reject(&id, PROMISE, reject, "owner").await;
    assert_eq!(late.unwrap(), ResolveOutcome::Conflict(want.clone()));
    let again = h.resolver.resolve(&id, PROMISE, &"allow_once", "cli").await;
    assert_eq!(again.unwrap(), ResolveOutcome::Duplicate);

    // The workflow awaits without parking and gets the first decision.
    h.pass().await;
    assert_eq!(h.run(id).await.status, RunStatus::Completed);
    assert_eq!(runs.load(SeqCst), 1, "the decision is acted on once");
    assert_eq!(*seen.lock().unwrap(), ["allow_once"]);
    let journal = h.journal(id).await;
    assert_eq!(
        journal[0].output,
        Some(json!(want)),
        "the await recorded the first write"
    );

    // A decision after the run ended changes nothing and runs nothing.
    let after = h.resolver.resolve(&id, PROMISE, &"deny", "owner").await;
    assert_eq!(after.unwrap(), ResolveOutcome::Conflict(want.clone()));
    let unknown = h
        .resolver
        .resolve(&id, "approval:other", &"allow_once", "owner")
        .await;
    assert_eq!(
        unknown.unwrap_err(),
        ZaaminError::RunTerminal { run_id: id }
    );
    h.pass().await;
    assert_eq!(runs.load(SeqCst), 1);
}

#[tokio::test]
async fn sec_apr_02_decision_while_parked_delivered_once() {
    let runs = Arc::new(AtomicU32::new(0));
    let seen = Arc::new(std::sync::Mutex::new(Vec::new()));
    let (r, s) = (Arc::clone(&runs), Arc::clone(&seen));
    let h = Harness::new(move |reg| reg.register(approval_workflow(r, s)).unwrap());
    let id = h.start::<Script>(&json!(null)).await;
    h.pass().await;
    assert_eq!(
        h.run(id).await.status,
        RunStatus::Waiting,
        "parked on the approval"
    );

    // Two clients decide concurrently: exactly one write settles the promise.
    let (a, b) = tokio::join!(
        h.resolver.resolve(&id, PROMISE, &"allow_once", "console"),
        h.resolver.resolve(&id, PROMISE, &"deny", "cli"),
    );
    let outcomes = [a.unwrap(), b.unwrap()];
    assert_eq!(
        outcomes
            .iter()
            .filter(|o| **o == ResolveOutcome::Settled)
            .count(),
        1,
        "{outcomes:?}"
    );
    let winner = if outcomes[0] == ResolveOutcome::Settled {
        "allow_once"
    } else {
        "deny"
    };
    h.pass().await;
    h.pass().await;
    assert_eq!(h.run(id).await.status, RunStatus::Completed);
    assert_eq!(runs.load(SeqCst), 1);
    assert_eq!(*seen.lock().unwrap(), [winner]);
}

/// The store half of the row runs as contract cases (`assert_journal_contract!`); this literal test runs the
/// first-write-wins cases against `MemJournal` so the row is satisfied in a `redteam` module (spec 11 §10.3).
#[test]
fn sec_apr_02_store_contract_first_write_wins() {
    run_case(async { Some(MemEnv::new()) }, |env| {
        Box::pin(cases::resolve_before_await(env))
    });
    run_case(async { Some(MemEnv::new()) }, |env| {
        Box::pin(cases::resolve_before_create(env))
    });
    run_case(async { Some(MemEnv::new()) }, |env| {
        Box::pin(cases::reject_wins_over_later_resolve(env))
    });
    run_case(async { Some(MemEnv::new()) }, |env| {
        Box::pin(cases::identical_resolve_duplicate(env))
    });
    run_case(async { Some(MemEnv::new()) }, |env| {
        Box::pin(cases::different_resolve_conflict(env))
    });
}
