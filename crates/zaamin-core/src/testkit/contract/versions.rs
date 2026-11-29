//! Contract cases: version sweeping and blocked runs (G10, G11, spec 01 §4, §9.4, §10.7).

use serde_json::json;

use super::ContractEnv;
use super::fixture::{
    Fx, LEASE_MS, Must, assert_err, registered, req, timer, wf, wf_unregistered, worker,
};
use crate::error::ZaaminError;
use crate::ids::RunId;
use crate::interrupt::{BlockReason, DeterminismViolation, EntryFingerprint};
use crate::state::{EntryKind, RunStatus};
use crate::store::EnqueueRequest;

fn unregistered_req(input: serde_json::Value) -> EnqueueRequest {
    EnqueueRequest {
        workflow: wf_unregistered(),
        ..req(input)
    }
}

/// A run under the unregistered key, parked `version_missing` by the sweep.
async fn version_missing_run(fx: &Fx<'_>) -> RunId {
    let id = fx.start_req(unregistered_req(json!("vm"))).await;
    assert_eq!(
        fx.store
            .mark_version_missing(&registered(), 10)
            .await
            .must("sweep"),
        1
    );
    id
}

/// Due runs whose (name, version) is not registered move to `version_missing`; others are untouched.
pub async fn unregistered_due_run_marked_version_missing(env: &dyn ContractEnv) {
    let fx = Fx::new(env);
    let s = &fx.store;
    let reg = registered();
    let queued = fx.start_req(unregistered_req(json!(1))).await;
    let ok = fx.start(json!(2)).await;
    // An unregistered run that is waiting on a timer that is not due yet, and one whose lease expired.
    let waiting = fx.start_req(unregistered_req(json!(3))).await;
    let expired = fx.start_req(unregistered_req(json!(4))).await;
    let all = [wf(), wf_unregistered()];
    let claimed = s.claim(&worker(1), &all, 10, LEASE_MS).await.must("claim");
    let lease_of = |id: RunId| {
        claimed
            .iter()
            .find(|c| c.lease.run_id == id)
            .map(|c| c.lease.clone())
            .must("lease")
    };
    s.release_lease(&lease_of(queued)).await.must("requeue");
    s.release_lease(&lease_of(ok)).await.must("requeue ok");
    let wake = fx.now().await + 60_000;
    s.park_timer(&lease_of(waiting), &[], timer(0, "t"), wake)
        .await
        .must("park");
    let _ = lease_of(expired);
    fx.advance(LEASE_MS).await;
    let limited = s.mark_version_missing(&reg, 1).await.must("sweep limited");
    assert_eq!(limited, 1);
    let rest = s.mark_version_missing(&reg, 10).await.must("sweep rest");
    assert_eq!(rest, 1);
    for id in [queued, expired] {
        let r = fx.run(id).await;
        assert_eq!(r.status, RunStatus::VersionMissing);
        assert_eq!(r.next_wake_at_ms, None);
        assert_eq!((r.lease_worker_id, r.lease_expires_at_ms), (None, None));
        assert_eq!(r.block_detail, Some(json!({"reason": "version_missing"})));
    }
    assert_eq!(fx.status(waiting).await, RunStatus::Waiting, "not due yet");
    assert_eq!(fx.status(ok).await, RunStatus::Queued);
    assert_eq!(s.mark_version_missing(&reg, 10).await.must("again"), 0);
}

/// A `version_missing` run is never claimed, even by a worker that registers its key, until requeued.
pub async fn version_missing_not_replayed(env: &dyn ContractEnv) {
    let fx = Fx::new(env);
    let id = version_missing_run(&fx).await;
    fx.advance(3_600_000).await;
    let got = fx
        .store
        .claim(&worker(1), &[wf_unregistered()], 10, LEASE_MS)
        .await
        .must("claim");
    assert!(got.is_empty());
    assert_eq!(fx.status(id).await, RunStatus::VersionMissing);
}

/// At worker start, `version_missing` runs whose key is now registered are requeued.
pub async fn requeue_version_missing_on_register(env: &dyn ContractEnv) {
    let fx = Fx::new(env);
    let id = version_missing_run(&fx).await;
    assert_eq!(
        fx.store
            .requeue_version_missing(&registered())
            .await
            .must("other keys"),
        0
    );
    let now = fx.now().await;
    assert_eq!(
        fx.store
            .requeue_version_missing(&[wf_unregistered()])
            .await
            .must("requeue"),
        1
    );
    let r = fx.run(id).await;
    assert_eq!(
        (r.status, r.next_wake_at_ms, r.block_detail),
        (RunStatus::Queued, Some(now), None)
    );
    let c = fx
        .store
        .claim(&worker(1), &[wf_unregistered()], 10, LEASE_MS)
        .await
        .must("claim");
    assert_eq!(c.len(), 1);
}

/// `block` parks a run `nondeterministic` with the violation; operator `requeue` makes it claimable again.
pub async fn requeue_blocked_nondeterministic(env: &dyn ContractEnv) {
    let fx = Fx::new(env);
    let (id, lease) = fx.running(json!(1)).await;
    let reason = BlockReason::DeterminismViolation(Box::new(DeterminismViolation {
        run_id: id,
        seq: 2,
        recorded: Some(EntryFingerprint {
            kind: EntryKind::Step,
            name: "a".to_owned(),
            input_hash: [1; 32],
        }),
        requested: Some(EntryFingerprint {
            kind: EntryKind::Step,
            name: "b".to_owned(),
            input_hash: [2; 32],
        }),
    }));
    fx.store.block(&lease, &reason).await.must("block");
    let r = fx.run(id).await;
    assert_eq!(r.status, RunStatus::Nondeterministic);
    assert_eq!(r.block_reason(), Some(reason));
    assert_eq!((r.next_wake_at_ms, r.lease_worker_id), (None, None));
    assert!(fx.claim_max(1, 5).await.is_empty());
    let now = fx.now().await;
    fx.store.requeue_blocked(&id).await.must("requeue");
    let r = fx.run(id).await;
    assert_eq!(
        (r.status, r.block_detail, r.next_wake_at_ms),
        (RunStatus::Queued, None, Some(now))
    );
    fx.claim_only(id, 1).await;
    assert_err(
        fx.store.requeue_blocked(&id).await,
        &ZaaminError::InvalidTransition {
            from: RunStatus::Running,
            event: "requeue",
        },
        "requeue of a running run",
    );
    let ghost = RunId(uuid::Uuid::from_u128(5));
    assert_err(
        fx.store.requeue_blocked(&ghost).await,
        &ZaaminError::RunNotFound { run_id: ghost },
        "requeue of a missing run",
    );
    // Operator requeue also accepts version_missing runs.
    let vm = version_missing_run(&fx).await;
    fx.store.requeue_blocked(&vm).await.must("requeue vm");
    assert_eq!(fx.status(vm).await, RunStatus::Queued);
}
