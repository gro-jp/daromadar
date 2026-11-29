//! Contract case: text that no store can hold (U+0000, spec 01 §3 limits).
//!
//! PostgreSQL `JSONB` rejects `\u0000` and `TEXT` rejects the NUL byte, while an in-memory store could keep
//! them. Every store refuses such payloads with the same domain error, and removes U+0000 from failure and
//! rejection messages and cancel reasons, so a run behaves the same on every backend.

use serde_json::json;

use super::ContractEnv;
use super::fixture::{Fx, Must, acquire, assert_err, req, step};
use crate::cron::ScheduleSpec;
use crate::error::ZaaminError;
use crate::promise::{PromiseSettlement, Rejection};
use crate::state::{EntryState, RunStatus};
use crate::step::StepFailure;
use crate::store::{EnqueueRequest, ResolveOutcome};
use crate::workflow::RunFailure;

fn nul(what: &'static str) -> ZaaminError {
    ZaaminError::NulCharacter { what }
}

/// Inputs, labels, promise values, step outputs, run outputs and schedule payloads containing U+0000 are
/// refused with `NulCharacter` and write nothing; keys with it are invalid names; failure and rejection
/// messages and cancel reasons are stored without it.
pub async fn nul_in_payload_handled_identically(env: &dyn ContractEnv) {
    let fx = Fx::new(env);
    // External entry points.
    assert_err(
        fx.store.enqueue(req(json!({"a": "x\u{0}y"}))).await,
        &nul("input"),
        "NUL in an input string",
    );
    assert_err(
        fx.store.enqueue(req(json!({"k\u{0}": 1}))).await,
        &nul("input"),
        "NUL in an input key",
    );
    let labelled = EnqueueRequest {
        labels: json!({"l": ["\u{0}"]}),
        ..req(json!(1))
    };
    assert_err(
        fx.store.enqueue(labelled).await,
        &nul("labels"),
        "NUL in labels",
    );
    let keyed = EnqueueRequest {
        idempotency_key: Some("k\u{0}".to_owned()),
        ..req(json!(1))
    };
    assert_err(
        fx.store.enqueue(keyed).await,
        &ZaaminError::InvalidName {
            what: "idempotency_key",
        },
        "NUL in an idempotency key",
    );
    assert!(fx.all_runs().await.is_empty());
    let schedule = ScheduleSpec::new("s", "* * * * *", "UTC", "contract.w", json!("\u{0}"));
    assert_err(
        fx.store.upsert_schedule(schedule).await,
        &nul("input"),
        "NUL in a schedule input",
    );
    assert!(fx.store.list_schedules().await.must("list").is_empty());

    let (id, lease) = fx.running(json!(1)).await;
    assert_err(
        fx.store
            .resolve_promise(&id, "p", json!(["\u{0}"]), "t")
            .await,
        &nul("promise_value"),
        "NUL in a promise value",
    );
    assert_eq!(fx.store.get_promise(&id, "p").await.must("get"), None);
    let rejection = Rejection {
        code: "denied".to_owned(),
        message: "a\u{0}b".to_owned(),
    };
    assert_eq!(
        fx.store
            .reject_promise(&id, "q", rejection, "t")
            .await
            .must("reject"),
        ResolveOutcome::Settled
    );
    assert_eq!(
        fx.settlement(id, "q").await,
        Some(PromiseSettlement::Rejected(Rejection {
            code: "denied".to_owned(),
            message: "ab".to_owned(),
        }))
    );

    // Fenced writes.
    assert_err(
        fx.store
            .record_step_result(
                &lease,
                &[],
                step(0, "s", EntryState::Completed, Some(json!("a\u{0}b"))),
                None,
            )
            .await,
        &nul("step_output"),
        "NUL in a step output",
    );
    assert!(!fx.has_entry(id, 0).await);
    let failure = StepFailure {
        code: "bad\u{0}".to_owned(),
        message: "m\u{0}n".to_owned(),
        attempts: 1,
    };
    fx.store
        .record_step_result(
            &lease,
            &[],
            step(0, "s", EntryState::Failed, None),
            Some(failure),
        )
        .await
        .must("failed step with NUL in its failure");
    assert_eq!(
        fx.entry(id, 0).await.failure,
        Some(StepFailure {
            code: "bad".to_owned(),
            message: "mn".to_owned(),
            attempts: 1,
        })
    );
    assert_err(
        fx.store
            .lock_acquire(&lease, &[], acquire(1, "k"), "k\u{0}")
            .await,
        &ZaaminError::InvalidName { what: "lock_key" },
        "NUL in a lock key",
    );
    assert_err(
        fx.store
            .complete(&lease, &[], json!({"out": "\u{0}"}))
            .await,
        &nul("output"),
        "NUL in a run output",
    );
    assert_eq!(fx.status(id).await, RunStatus::Running);
    fx.store
        .fail(
            &lease,
            &[],
            RunFailure {
                code: "own".to_owned(),
                message: "x\u{0}y".to_owned(),
            },
        )
        .await
        .must("fail with NUL in the message");
    let r = fx.run(id).await;
    assert_eq!(r.status, RunStatus::Failed);
    assert_eq!(
        r.failure,
        Some(RunFailure {
            code: "own".to_owned(),
            message: "xy".to_owned(),
        })
    );

    // Cancel reasons.
    let queued = fx.start(json!(2)).await;
    fx.store
        .cancel_run(&queued, "stop\u{0}now")
        .await
        .must("cancel");
    assert_eq!(
        fx.run(queued).await.cancel_reason.as_deref(),
        Some("stopnow")
    );
}
