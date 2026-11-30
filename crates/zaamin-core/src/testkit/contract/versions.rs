//! Contract cases: version sweeping and blocked runs (G10, G11, spec 01 §4, §9.4, §10.7).

use serde_json::json;

use super::ContractEnv;
use super::fixture::{
    Fx, LEASE_MS, Must, acquire, assert_err, registered, req, timer, wf, wf_unregistered, worker,
};
use crate::cron::ScheduleSpec;
use crate::error::ZaaminError;
use crate::ids::{LeaseToken, RunId, WorkflowKey};
use crate::interrupt::{BlockReason, DeterminismViolation, EntryFingerprint};
use crate::state::{EntryKind, RunStatus};
use crate::store::{CancelOutcome, EnqueueRequest, LockOutcome, WorkerInfo};

/// Liveness window of worker rows passed to the version sweep.
const TTL_MS: u64 = 30_000;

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
            .mark_version_missing(&registered(), TTL_MS, 10)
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
    let limited = s
        .mark_version_missing(&reg, TTL_MS, 1)
        .await
        .must("sweep limited");
    assert_eq!(limited, 1);
    let rest = s
        .mark_version_missing(&reg, TTL_MS, 10)
        .await
        .must("sweep rest");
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
    assert_eq!(
        s.mark_version_missing(&reg, TTL_MS, 10).await.must("again"),
        0
    );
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

/// A determinism violation at seq 2 of `run`.
fn violation(run: RunId) -> BlockReason {
    BlockReason::DeterminismViolation(Box::new(DeterminismViolation {
        run_id: run,
        seq: 2,
        recorded: None,
        requested: None,
    }))
}

/// Runs `id` (already claimed with `lease`) holding key `k`, plus a second run parked as the key's waiter.
async fn holder_and_waiter(fx: &Fx<'_>, lease: &LeaseToken) -> RunId {
    assert_eq!(
        fx.store
            .lock_acquire(lease, &[], acquire(0, "k"), "k")
            .await
            .must("holder locks"),
        LockOutcome::Granted
    );
    let (w, lw) = fx.running(json!("waiter")).await;
    assert_eq!(
        fx.store
            .lock_acquire(&lw, &[], acquire(0, "k"), "k")
            .await
            .must("waiter parks"),
        LockOutcome::Parked
    );
    w
}

/// A cancel request on a run whose worker died is never swept to `version_missing`: any worker claims it
/// whatever its version (spec 01 §5.6, §9.4), finalizes it without a handler, and the run's locks are handed
/// on (codex M1 review Part 1 #5, agy Part 1 #2).
pub async fn cancel_requested_run_claimed_whatever_its_version(env: &dyn ContractEnv) {
    let fx = Fx::new(env);
    let s = &fx.store;
    let id = fx.start_req(unregistered_req(json!("old"))).await;
    let mut got = s
        .claim(&worker(1), &[wf_unregistered()], 1, LEASE_MS)
        .await
        .must("old worker claims");
    let old = got.pop().must("claimed");
    let waiter = holder_and_waiter(&fx, &old.lease).await;
    assert_eq!(
        s.cancel_run(&id, "stop").await.must("cancel"),
        CancelOutcome::Requested
    );
    // The old worker dies; a worker without the run's version comes up after the lease expired.
    fx.advance(LEASE_MS).await;
    assert_eq!(
        s.mark_version_missing(&registered(), TTL_MS, 10)
            .await
            .must("sweep"),
        0,
        "a cancel request is not parked"
    );
    assert_eq!(fx.status(id).await, RunStatus::Running);
    let got = fx.claim_max(2, 10).await;
    assert_eq!(got.len(), 1, "claimed without its version being registered");
    let c = &got[0];
    assert_eq!(
        (c.lease.run_id, c.cancel_requested, &c.workflow),
        (id, true, &wf_unregistered())
    );
    s.finish_cancelled(&c.lease, &[]).await.must("finalize");
    assert_eq!(fx.status(id).await, RunStatus::Cancelled);
    // The key went to the waiter.
    assert_eq!(fx.status(waiter).await, RunStatus::Queued);
}

/// A cancel request committed just before a determinism `block`: the block finalizes the run `cancelled`
/// (handing its keys on) instead of parking it `nondeterministic` without a wake time (codex M1 review Part 1
/// #5).
pub async fn cancel_then_block_finalizes_cancelled(env: &dyn ContractEnv) {
    let fx = Fx::new(env);
    // Without a cancel request the block parks the run and it keeps its keys.
    let (b, lb) = fx.running(json!("plain")).await;
    fx.store.block(&lb, &violation(b)).await.must("block");
    assert_eq!(fx.status(b).await, RunStatus::Nondeterministic);
    let (id, lease) = fx.running(json!("blocked")).await;
    let waiter = holder_and_waiter(&fx, &lease).await;
    assert_eq!(
        fx.store.cancel_run(&id, "stop").await.must("cancel"),
        CancelOutcome::Requested
    );
    fx.store.block(&lease, &violation(id)).await.must("block");
    let r = fx.run(id).await;
    assert_eq!(
        (r.status, r.block_detail, r.next_wake_at_ms),
        (RunStatus::Cancelled, None, None)
    );
    assert!(r.finished_at_ms.is_some());
    assert_eq!(fx.status(waiter).await, RunStatus::Queued, "key handed on");
}

/// The version sweep treats a key as served while a live worker row lists it: a worker that is not stopped and
/// heartbeated within the TTL (codex M1 review Part 2). Recovery is `requeue_version_missing`.
pub async fn version_served_by_live_worker_not_marked_missing(env: &dyn ContractEnv) {
    let fx = Fx::new(env);
    let s = &fx.store;
    let other = WorkerInfo {
        worker_id: worker(7),
        host: "contract-host".to_owned(),
        pid: 7,
        registered: vec![wf_unregistered()],
    };
    s.heartbeat_worker(&other).await.must("heartbeat");
    let id = fx.start_req(unregistered_req(json!("served"))).await;
    let reg = registered();
    let sweep = || s.mark_version_missing(&reg, TTL_MS, 10);
    assert_eq!(sweep().await.must("live worker"), 0);
    assert_eq!(fx.status(id).await, RunStatus::Queued);
    // A stopped worker serves nothing.
    s.stop_worker(&worker(7)).await.must("stop");
    assert_eq!(sweep().await.must("stopped worker"), 1);
    assert_eq!(fx.status(id).await, RunStatus::VersionMissing);
    s.heartbeat_worker(&other).await.must("restart");
    assert_eq!(
        s.requeue_version_missing(&other.registered)
            .await
            .must("requeue"),
        1
    );
    assert_eq!(sweep().await.must("live again"), 0);
    // A worker whose last heartbeat is `ttl` old is no longer live.
    fx.advance(TTL_MS).await;
    assert_eq!(sweep().await.must("stale worker"), 1);
    assert_eq!(fx.status(id).await, RunStatus::VersionMissing);
}

/// Workflow versions above `i32::MAX` are refused by every store, at enqueue and in every registered-key list,
/// so a PostgreSQL `INTEGER` column holds every accepted version (codex M1 review Part 2).
pub async fn workflow_version_above_i32_max_rejected(env: &dyn ContractEnv) {
    let fx = Fx::new(env);
    let s = &fx.store;
    let big = WorkflowKey {
        name: wf().name,
        version: WorkflowKey::MAX_VERSION + 1,
    };
    let bad = ZaaminError::InvalidName {
        what: "workflow_version",
    };
    assert_err(
        s.enqueue(EnqueueRequest {
            workflow: big.clone(),
            ..req(json!(1))
        })
        .await,
        &bad,
        "enqueue",
    );
    let keys = [wf(), big.clone()];
    assert_err(s.claim(&worker(1), &keys, 1, LEASE_MS).await, &bad, "claim");
    assert_err(
        s.mark_version_missing(&keys, TTL_MS, 1).await,
        &bad,
        "sweep",
    );
    assert_err(s.requeue_version_missing(&keys).await, &bad, "requeue");
    assert_err(s.materialize_due_ticks(&keys, 1).await, &bad, "materialize");
    assert_err(
        s.heartbeat_worker(&WorkerInfo {
            worker_id: worker(1),
            host: "h".to_owned(),
            pid: 1,
            registered: keys.to_vec(),
        })
        .await,
        &bad,
        "heartbeat",
    );
    assert_err(
        s.upsert_schedule(ScheduleSpec {
            workflow_version: Some(big.version),
            ..ScheduleSpec::new("big", "0 * * * *", "UTC", "contract.w", json!({}))
        })
        .await,
        &ZaaminError::InvalidSchedule {
            field: "workflow_version",
        },
        "schedule",
    );
    // The largest accepted version round-trips.
    let max = WorkflowKey {
        name: wf().name,
        version: WorkflowKey::MAX_VERSION,
    };
    let id = fx
        .start_req(EnqueueRequest {
            workflow: max.clone(),
            ..req(json!(2))
        })
        .await;
    assert_eq!(fx.run(id).await.workflow, max);
    let got = s
        .claim(&worker(1), std::slice::from_ref(&max), 1, LEASE_MS)
        .await
        .must("claim max");
    assert_eq!(
        got.iter().map(|c| c.workflow.clone()).collect::<Vec<_>>(),
        vec![max]
    );
}
