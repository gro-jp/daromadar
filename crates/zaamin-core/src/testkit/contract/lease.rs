//! Contract cases: claim and lease (spec 01 §7.1, §8, §9.5, §10.3).

use std::collections::BTreeSet;

use serde_json::json;

use super::ContractEnv;
use super::fixture::{
    Fx, LEASE_MS, Must, assert_err, caller_id, registered, req, wf, wf_other, worker,
};
use crate::error::{LeaseLostReason, ZaaminError};
use crate::state::RunStatus;
use crate::store::EnqueueRequest;

/// A claim sets `running`, increments the epoch and claim count and sets the lease from the store clock.
pub async fn claim_increments_epoch(env: &dyn ContractEnv) {
    let fx = Fx::new(env);
    let id = fx
        .start_req(EnqueueRequest {
            labels: json!({"k": 1}),
            ..req(json!({"x": 1}))
        })
        .await;
    let now = fx.now().await;
    let c = fx.claim_only(id, 1).await;
    assert_eq!(c.lease.epoch, 1);
    assert_eq!(c.lease.worker_id, worker(1));
    assert_eq!(c.workflow, wf());
    assert_eq!(c.input, json!({"x": 1}));
    assert_eq!(c.labels, json!({"k": 1}));
    assert_eq!(c.db_now_ms, now);
    assert_eq!(c.lease_expires_at_ms, now + 30_000);
    assert_eq!((c.claim_count, c.reclaim_count), (1, 0));
    assert!(!c.cancel_requested);
    assert_eq!(c.schedule, None);
    let r = fx.run(id).await;
    assert_eq!(r.status, RunStatus::Running);
    assert_eq!(r.lease_epoch, 1);
    assert_eq!(r.lease_worker_id, Some(worker(1)));
    assert_eq!(r.lease_expires_at_ms, Some(now + 30_000));
    assert_eq!(r.next_wake_at_ms, Some(now + 30_000));
    assert_eq!(r.started_at_ms, Some(now));
    fx.store.release_lease(&c.lease).await.must("release");
    fx.advance(5).await;
    let c2 = fx.claim_only(id, 2).await;
    assert_eq!(
        (c2.lease.epoch, c2.claim_count, c2.reclaim_count),
        (2, 2, 0)
    );
    assert_eq!(
        fx.run(id).await.started_at_ms,
        Some(now),
        "first claim time kept"
    );
}

/// Only runs whose exact (name, version) is registered are claimed.
pub async fn claim_respects_registered_keys(env: &dyn ContractEnv) {
    let fx = Fx::new(env);
    let other = fx
        .start_req(EnqueueRequest {
            workflow: wf_other(),
            ..req(json!(1))
        })
        .await;
    let v2 = fx
        .start_req(EnqueueRequest {
            workflow: crate::ids::WorkflowKey {
                name: "contract.w".to_owned(),
                version: 2,
            },
            ..req(json!(1))
        })
        .await;
    let only_wf = fx
        .store
        .claim(&worker(1), &[wf()], 10, LEASE_MS)
        .await
        .must("claim");
    assert!(only_wf.is_empty());
    let got = fx
        .store
        .claim(&worker(1), &[wf_other()], 10, LEASE_MS)
        .await
        .must("claim other");
    assert_eq!(got.len(), 1);
    assert_eq!(got[0].lease.run_id, other);
    assert_eq!(fx.status(v2).await, RunStatus::Queued);
    assert!(
        fx.claim_max(1, 0).await.is_empty(),
        "max = 0 claims nothing"
    );
}

/// Two concurrent claimers get disjoint runs.
pub async fn concurrent_claims_disjoint(env: &dyn ContractEnv) {
    let fx = Fx::new(env);
    let mut ids = BTreeSet::new();
    for i in 0..6 {
        ids.insert(fx.start(json!(i)).await);
    }
    let (a, b) = futures::future::join(fx.claim_max(1, 4), fx.claim_max(2, 4)).await;
    let got_a: BTreeSet<_> = a.iter().map(|c| c.lease.run_id).collect();
    let got_b: BTreeSet<_> = b.iter().map(|c| c.lease.run_id).collect();
    assert!(got_a.is_disjoint(&got_b));
    assert_eq!(got_a.len() + got_b.len(), 6);
    let all: BTreeSet<_> = got_a.union(&got_b).copied().collect();
    assert_eq!(all, ids);
    for c in a.iter().chain(&b) {
        assert_eq!(c.lease.epoch, 1);
    }
}

/// Claim order: priority DESC, then `next_wake_at_ms` ASC, then run id ASC.
pub async fn claim_order_priority_then_due(env: &dyn ContractEnv) {
    let fx = Fx::new(env);
    let early = fx.start(json!("early")).await;
    fx.advance(10).await;
    // Same due time: ordered by run id.
    let (lo, hi) = (caller_id(10), caller_id(11));
    for id in [hi, lo] {
        fx.start_req(EnqueueRequest {
            run_id: Some(id),
            ..req(json!("tie"))
        })
        .await;
    }
    fx.advance(10).await;
    let urgent = fx
        .start_req(EnqueueRequest {
            priority: 5,
            ..req(json!("urgent"))
        })
        .await;
    let mut order = Vec::new();
    for _ in 0..4 {
        let c = fx.claim_max(1, 1).await;
        assert_eq!(c.len(), 1);
        order.push(c[0].lease.run_id);
    }
    assert_eq!(order, vec![urgent, early, lo, hi]);
}

/// A running run whose lease expired by the store clock is reclaimed and counted.
pub async fn expired_lease_reclaimed_counts_reclaim(env: &dyn ContractEnv) {
    let fx = Fx::new(env);
    let id = fx.start(json!(1)).await;
    let first = fx
        .store
        .claim(&worker(1), &registered(), 1, 1_000)
        .await
        .must("claim");
    assert_eq!(first.len(), 1);
    fx.advance(999).await;
    assert!(fx.claim_max(2, 1).await.is_empty(), "lease still valid");
    fx.advance(1).await;
    let c = fx.claim_only(id, 2).await;
    assert_eq!((c.lease.epoch, c.claim_count, c.reclaim_count), (2, 2, 1));
    let r = fx.run(id).await;
    assert_eq!((r.reclaim_count, r.lease_worker_id), (1, Some(worker(2))));
}

/// `renew` extends the lease (and `next_wake_at_ms`) from the store clock.
pub async fn renew_extends_lease(env: &dyn ContractEnv) {
    let fx = Fx::new(env);
    let id = fx.start(json!(1)).await;
    let c = fx
        .store
        .claim(&worker(1), &registered(), 1, 1_000)
        .await
        .must("claim")
        .remove(0);
    fx.advance(600).await;
    let now = fx.now().await;
    let out = fx.store.renew(&c.lease, 1_000).await.must("renew");
    assert_eq!(out.lease_expires_at_ms, now + 1_000);
    assert!(!out.cancel_requested);
    let r = fx.run(id).await;
    assert_eq!(r.lease_expires_at_ms, Some(now + 1_000));
    assert_eq!(r.next_wake_at_ms, Some(now + 1_000));
    assert_eq!(r.lease_epoch, 1, "renew keeps the epoch");
    fx.advance(900).await;
    assert!(
        fx.claim_max(2, 1).await.is_empty(),
        "renewed lease still valid"
    );
    fx.store.renew(&c.lease, 1_000).await.must("renew again");
}

/// A lease length up to `i64::MAX` ms saturates the expiry at `i64::MAX` in `claim` and `renew` instead of
/// overflowing (agy M1 review Part 1 #5d: PostgreSQL's `BIGINT` sum used to fail); a longer one is refused.
pub async fn huge_lease_ms_saturates(env: &dyn ContractEnv) {
    let fx = Fx::new(env);
    let id = fx.start(json!(1)).await;
    let max = i64::MAX.unsigned_abs();
    let too_long = ZaaminError::InvalidConfig { field: "lease_ms" };
    for ms in [max + 1, u64::MAX] {
        assert_err(
            fx.store.claim(&worker(1), &registered(), 1, ms).await,
            &too_long,
            "claim with a lease longer than i64::MAX",
        );
    }
    assert_eq!(fx.status(id).await, RunStatus::Queued);
    let c = fx
        .store
        .claim(&worker(1), &registered(), 1, max)
        .await
        .must("claim");
    assert_eq!(c.len(), 1);
    assert_eq!(c[0].lease_expires_at_ms, i64::MAX);
    let r = fx.run(id).await;
    assert_eq!(
        (r.lease_expires_at_ms, r.next_wake_at_ms),
        (Some(i64::MAX), Some(i64::MAX))
    );
    let out = fx.store.renew(&c[0].lease, max).await.must("renew");
    assert_eq!(out.lease_expires_at_ms, i64::MAX);
    assert_err(
        fx.store.renew(&c[0].lease, max + 1).await,
        &too_long,
        "renew with a lease longer than i64::MAX",
    );
    let out = fx
        .store
        .renew(&c[0].lease, LEASE_MS)
        .await
        .must("renew back to a normal lease");
    assert_eq!(out.lease_expires_at_ms, fx.now().await + 30_000);
}

/// `renew` reports a cancel request.
pub async fn renew_reports_cancel(env: &dyn ContractEnv) {
    let fx = Fx::new(env);
    let (id, lease) = fx.running(json!(1)).await;
    assert!(
        !fx.store
            .renew(&lease, LEASE_MS)
            .await
            .must("renew")
            .cancel_requested
    );
    fx.store.cancel_run(&id, "stop").await.must("cancel");
    assert!(
        fx.store
            .renew(&lease, LEASE_MS)
            .await
            .must("renew")
            .cancel_requested
    );
    fx.store.release_lease(&lease).await.must("release");
    let c = fx.claim_only(id, 2).await;
    assert!(c.cancel_requested, "claim reports the cancel request");
}

/// `release_lease` requeues the run due now and clears the lease; the epoch is kept.
pub async fn release_lease_requeues(env: &dyn ContractEnv) {
    let fx = Fx::new(env);
    let (id, lease) = fx.running(json!(1)).await;
    fx.advance(7).await;
    let now = fx.now().await;
    fx.store.release_lease(&lease).await.must("release");
    let r = fx.run(id).await;
    assert_eq!(r.status, RunStatus::Queued);
    assert_eq!((r.lease_worker_id, r.lease_expires_at_ms), (None, None));
    assert_eq!(r.next_wake_at_ms, Some(now));
    assert_eq!(r.lease_epoch, 1);
    assert_err(
        fx.store.renew(&lease, LEASE_MS).await,
        &ZaaminError::LeaseLost {
            reason: LeaseLostReason::NotRunning,
        },
        "renew after release",
    );
    let c = fx.claim_only(id, 1).await;
    assert_eq!((c.lease.epoch, c.reclaim_count), (2, 0));
}

/// `expire_worker_leases` makes the runs of the named workers claimable at once without changing the epoch.
pub async fn expire_worker_leases_makes_claimable(env: &dyn ContractEnv) {
    let fx = Fx::new(env);
    let (a, _) = fx.running(json!("a")).await;
    let b = fx.start(json!("b")).await;
    fx.claim_only(b, 3).await;
    let n = fx
        .store
        .expire_worker_leases(&[worker(1), worker(9)])
        .await
        .must("expire");
    assert_eq!(n, 1);
    let now = fx.now().await;
    let r = fx.run(a).await;
    assert_eq!(r.lease_epoch, 1);
    assert_eq!(r.lease_expires_at_ms, Some(now));
    assert_eq!(r.next_wake_at_ms, Some(now));
    let c = fx.claim_only(a, 2).await;
    assert_eq!((c.lease.epoch, c.reclaim_count), (2, 1));
    assert_eq!(fx.run(b).await.lease_worker_id, Some(worker(3)));
}

/// An old due run is claimed within a bounded number of passes although new runs keep arriving.
pub async fn starvation_old_due_run_claimed_within_n_passes(env: &dyn ContractEnv) {
    let fx = Fx::new(env);
    let old = fx.start(json!("old")).await;
    fx.advance(1).await;
    let mut claimed_at = None;
    for pass in 0..5 {
        for i in 0..3 {
            fx.start(json!([pass, i])).await;
        }
        let got = fx.claim_max(1, 2).await;
        if got.iter().any(|c| c.lease.run_id == old) {
            claimed_at = Some(pass);
            break;
        }
        fx.advance(1).await;
    }
    assert_eq!(claimed_at, Some(0), "the oldest due run is claimed first");
}
