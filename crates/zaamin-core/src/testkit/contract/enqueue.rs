//! Contract cases: enqueue and run identity (spec 01 §8).

use serde_json::json;

use super::ContractEnv;
use super::fixture::{Fx, Must, assert_err, caller_id, req, wf, wf_other};
use crate::error::ZaaminError;
use crate::ids::{RunId, WorkflowKey};
use crate::limits::DEFAULT_PAYLOAD_MAX_BYTES;
use crate::state::RunStatus;
use crate::store::{EnqueueOutcome, EnqueueRequest, run_input_digest};

fn keyed(input: serde_json::Value, key: &str) -> EnqueueRequest {
    EnqueueRequest {
        idempotency_key: Some(key.to_owned()),
        ..req(input)
    }
}

fn with_id(input: serde_json::Value, id: RunId) -> EnqueueRequest {
    EnqueueRequest {
        run_id: Some(id),
        ..req(input)
    }
}

/// A new run is `queued`, due now, with its input digest and no lease.
pub async fn enqueue_creates_queued(env: &dyn ContractEnv) {
    let fx = Fx::new(env);
    let now = fx.now().await;
    let input = json!({"a": 1});
    let id = fx
        .start_req(EnqueueRequest {
            labels: json!({"l": "x"}),
            priority: 3,
            ..req(input.clone())
        })
        .await;
    let r = fx.run(id).await;
    assert_eq!(r.status, RunStatus::Queued);
    assert_eq!(r.workflow, wf());
    assert_eq!(r.input, input);
    assert_eq!(r.input_digest, run_input_digest("contract.w", &input));
    assert_eq!(r.labels, json!({"l": "x"}));
    assert_eq!(r.priority, 3);
    assert_eq!(r.next_wake_at_ms, Some(now));
    assert_eq!((r.created_at_ms, r.updated_at_ms), (now, now));
    assert_eq!((r.lease_epoch, r.claim_count, r.reclaim_count), (0, 0, 0));
    assert_eq!(r.lease_worker_id, None);
    assert_eq!((r.started_at_ms, r.finished_at_ms), (None, None));
    assert!(!id.0.is_nil());
    assert!(fx.journal(id).await.is_empty());
}

/// Same key, name and input → `Existing`; the version is not compared; one row.
pub async fn enqueue_idempotent_same_input(env: &dyn ContractEnv) {
    let fx = Fx::new(env);
    let id = fx.start_req(keyed(json!({"a": 1}), "k1")).await;
    let again = fx.store.enqueue(keyed(json!({"a": 1}), "k1")).await;
    assert_eq!(
        again.must("enqueue again"),
        EnqueueOutcome::Existing {
            run_id: id,
            status: RunStatus::Queued
        }
    );
    let v2 = EnqueueRequest {
        workflow: WorkflowKey {
            name: "contract.w".to_owned(),
            version: 2,
        },
        ..keyed(json!({"a": 1}), "k1")
    };
    assert_eq!(fx.store.enqueue(v2).await.must("v2").run_id(), id);
    assert_eq!(fx.all_runs().await.len(), 1);
}

/// Same key with another input or workflow name → `IdempotencyConflict`.
pub async fn enqueue_conflict_different_input(env: &dyn ContractEnv) {
    let fx = Fx::new(env);
    let id = fx.start_req(keyed(json!({"a": 1}), "k1")).await;
    let want = ZaaminError::IdempotencyConflict { existing: id };
    assert_err(
        fx.store.enqueue(keyed(json!({"a": 2}), "k1")).await,
        &want,
        "other input",
    );
    let other = EnqueueRequest {
        workflow: wf_other(),
        ..keyed(json!({"a": 1}), "k1")
    };
    assert_err(fx.store.enqueue(other).await, &want, "other workflow name");
    assert_eq!(fx.all_runs().await.len(), 1);
}

/// A caller-chosen id enqueued twice with the same name and input → `Existing`, one row.
pub async fn enqueue_with_caller_run_id_idempotent(env: &dyn ContractEnv) {
    let fx = Fx::new(env);
    let x = caller_id(1);
    assert_eq!(
        fx.store.enqueue(with_id(json!(1), x)).await.must("first"),
        EnqueueOutcome::Created(x)
    );
    assert_eq!(
        fx.store.enqueue(with_id(json!(1), x)).await.must("second"),
        EnqueueOutcome::Existing {
            run_id: x,
            status: RunStatus::Queued
        }
    );
    assert_eq!(fx.all_runs().await.len(), 1);
    assert_eq!(fx.run(x).await.run_id, x);
}

/// A caller-chosen id with another input or workflow name → `IdempotencyConflict`.
pub async fn enqueue_caller_run_id_conflict(env: &dyn ContractEnv) {
    let fx = Fx::new(env);
    let x = caller_id(2);
    fx.start_req(with_id(json!(1), x)).await;
    let want = ZaaminError::IdempotencyConflict { existing: x };
    assert_err(
        fx.store.enqueue(with_id(json!(2), x)).await,
        &want,
        "other input",
    );
    let other = EnqueueRequest {
        workflow: wf_other(),
        ..with_id(json!(1), x)
    };
    assert_err(fx.store.enqueue(other).await, &want, "other workflow");
    // Same id, key given but the run has none.
    assert_err(
        fx.store
            .enqueue(EnqueueRequest {
                idempotency_key: Some("k".to_owned()),
                ..with_id(json!(1), x)
            })
            .await,
        &want,
        "key on a keyless run",
    );
    assert_eq!(fx.all_runs().await.len(), 1);
}

/// `run_id` and key naming two different runs → conflict naming the `run_id` match.
pub async fn enqueue_caller_run_id_and_key_name_different_runs_conflict(env: &dyn ContractEnv) {
    let fx = Fx::new(env);
    let x = caller_id(3);
    fx.start_req(with_id(json!(1), x)).await;
    fx.start_req(keyed(json!(1), "kb")).await;
    let r = EnqueueRequest {
        idempotency_key: Some("kb".to_owned()),
        ..with_id(json!(1), x)
    };
    assert_err(
        fx.store.enqueue(r).await,
        &ZaaminError::IdempotencyConflict { existing: x },
        "id and key name different runs",
    );
    assert_eq!(fx.all_runs().await.len(), 2);
}

/// A new caller id with a key already used by another run → conflict naming that run.
pub async fn enqueue_caller_run_id_with_key_already_used_conflict(env: &dyn ContractEnv) {
    let fx = Fx::new(env);
    let b = fx.start_req(keyed(json!(1), "kb")).await;
    let r = EnqueueRequest {
        idempotency_key: Some("kb".to_owned()),
        ..with_id(json!(1), caller_id(4))
    };
    assert_err(
        fx.store.enqueue(r).await,
        &ZaaminError::IdempotencyConflict { existing: b },
        "key already names another id",
    );
    assert_eq!(fx.store.get_run(&caller_id(4)).await.must("get"), None);
}

/// Two concurrent enqueues of one caller id → one `Created`, one `Existing`, one row.
pub async fn enqueue_caller_run_id_concurrent_one_row(env: &dyn ContractEnv) {
    let fx = Fx::new(env);
    let x = caller_id(5);
    let (a, b) = futures::future::join(
        fx.store.enqueue(with_id(json!({"c": 1}), x)),
        fx.store.enqueue(with_id(json!({"c": 1}), x)),
    )
    .await;
    let mut outs = [a.must("a"), b.must("b")];
    outs.sort_by_key(|o| matches!(o, EnqueueOutcome::Existing { .. }));
    assert_eq!(outs[0], EnqueueOutcome::Created(x));
    assert_eq!(outs[1].run_id(), x);
    assert!(matches!(outs[1], EnqueueOutcome::Existing { .. }));
    assert_eq!(fx.all_runs().await.len(), 1);
}

/// The nil UUID as run id → `InvalidRunId`, nothing written.
pub async fn enqueue_nil_run_id_rejected(env: &dyn ContractEnv) {
    let fx = Fx::new(env);
    assert_err(
        fx.store
            .enqueue(with_id(json!(1), RunId(uuid::Uuid::nil())))
            .await,
        &ZaaminError::InvalidRunId,
        "nil run id",
    );
    assert!(fx.all_runs().await.is_empty());
}

/// A generated run id that collides with an existing run is drawn again: `enqueue` and `enqueue_child` create the
/// run under the next id instead of failing (agy M1 review Part 1 #4.1: PostgreSQL retried with the same id). The
/// contract stores generate ids with a fresh `SeqIdGen`, so the case knows the next id.
pub async fn generated_run_id_collision_draws_fresh_id(env: &dyn ContractEnv) {
    use crate::testkit::clock::SeqIdGen;
    let fx = Fx::new(env);
    let parent = fx.start(json!("parent")).await;
    assert_eq!(
        parent.0,
        SeqIdGen::id(1),
        "the contract store generates ids with a fresh SeqIdGen"
    );
    let lease = fx.claim_only(parent, 1).await.lease;
    // The caller takes the id the generator hands out next.
    let taken = RunId(SeqIdGen::id(2));
    fx.start_req(with_id(json!("taken"), taken)).await;
    assert_eq!(
        fx.store.enqueue(req(json!("generated"))).await,
        Ok(EnqueueOutcome::Created(RunId(SeqIdGen::id(3)))),
        "enqueue skips the taken id"
    );
    fx.start_req(with_id(json!("taken 2"), RunId(SeqIdGen::id(4))))
        .await;
    let child = RunId(SeqIdGen::id(5));
    let r = EnqueueRequest {
        parent: Some(crate::store::ParentLink {
            parent_run_id: parent,
            promise_name: "child:c".to_owned(),
            cancel_with_parent: true,
        }),
        ..req(json!({"child": "c"}))
    };
    assert_eq!(
        fx.store
            .enqueue_child(&lease, &[], super::fixture::child_entry(0, "c", child), r)
            .await,
        Ok(child),
        "enqueue_child skips the taken id"
    );
    assert_eq!(fx.run(child).await.parent_run_id, Some(parent));
    assert_eq!(fx.all_runs().await.len(), 5);
}

/// A run with `not_before` is not claimable before that time by the store clock.
pub async fn enqueue_not_before_not_claimable_early(env: &dyn ContractEnv) {
    let fx = Fx::new(env);
    let now = fx.now().await;
    let id = fx
        .start_req(EnqueueRequest {
            not_before_ms: Some(now + 10_000),
            ..req(json!(1))
        })
        .await;
    assert_eq!(fx.run(id).await.next_wake_at_ms, Some(now + 10_000));
    // A not_before in the past is due now.
    let past = fx
        .start_req(EnqueueRequest {
            not_before_ms: Some(now - 5),
            ..req(json!(2))
        })
        .await;
    assert_eq!(fx.run(past).await.next_wake_at_ms, Some(now));
    fx.claim_only(past, 1).await;
    assert!(fx.claim_max(1, 10).await.is_empty());
    fx.advance(9_999).await;
    assert!(fx.claim_max(1, 10).await.is_empty());
    fx.advance(1).await;
    fx.claim_only(id, 1).await;
}

/// Inputs and promise values over the payload limit → `PayloadTooLarge`, nothing written.
pub async fn payload_too_large_rejected(env: &dyn ContractEnv) {
    let fx = Fx::new(env);
    let max = usize::try_from(DEFAULT_PAYLOAD_MAX_BYTES).unwrap_or(usize::MAX);
    let big = json!("x".repeat(max));
    let r = fx.store.enqueue(req(big.clone())).await;
    assert!(
        matches!(r, Err(ZaaminError::PayloadTooLarge { what: "input", .. })),
        "{r:?}"
    );
    assert!(fx.all_runs().await.is_empty());
    let id = fx.start(json!(1)).await;
    let r = fx.store.resolve_promise(&id, "p", big, "t").await;
    assert!(
        matches!(r, Err(ZaaminError::PayloadTooLarge { .. })),
        "{r:?}"
    );
    assert_eq!(fx.store.get_promise(&id, "p").await.must("get"), None);
}
