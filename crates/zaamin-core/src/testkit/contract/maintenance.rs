//! Contract cases: retention and the due index (spec 01 §9.2, §10.7).

use serde_json::json;

use super::ContractEnv;
use super::fixture::{Fx, LEASE_MS, Must, acquire, child_entry, req};
use crate::cron::ScheduleSpec;
use crate::handles::child_idempotency_key;
use crate::ids::RunId;
use crate::state::RunStatus;
use crate::store::{EnqueueOutcome, EnqueueRequest, ParentLink};

/// Retention deletes only terminal runs finished strictly before the cutoff, up to the limit; their ids and keys
/// can then be enqueued again.
pub async fn retention_deletes_only_old_terminal(env: &dyn ContractEnv) {
    let fx = Fx::new(env);
    let keyed = |input: serde_json::Value, key: &str| EnqueueRequest {
        idempotency_key: Some(key.to_owned()),
        ..req(input)
    };
    let a = fx.start_req(keyed(json!("a"), "ka")).await;
    let la = fx.claim_only(a, 1).await.lease;
    fx.store.complete(&la, &[], json!(1)).await.must("a");
    let b = fx.start(json!("b")).await;
    fx.store.cancel_run(&b, "x").await.must("b");
    fx.advance(1_000).await;
    let cutoff = fx.now().await;
    let (c, lc) = fx.running(json!("c")).await;
    fx.store
        .complete(&lc, &[], json!(3))
        .await
        .must("c at the cutoff");
    let queued = fx.start(json!("old but queued")).await;
    assert_eq!(
        fx.store
            .delete_terminal_before(cutoff, 1)
            .await
            .must("limit 1"),
        1
    );
    assert_eq!(
        fx.store
            .delete_terminal_before(cutoff, 10)
            .await
            .must("rest"),
        1
    );
    assert_eq!(
        fx.store
            .delete_terminal_before(cutoff, 10)
            .await
            .must("none"),
        0
    );
    for gone in [a, b] {
        assert_eq!(fx.store.get_run(&gone).await.must("get"), None);
        assert!(fx.journal(gone).await.is_empty());
    }
    assert_eq!(fx.status(c).await, RunStatus::Completed);
    assert_eq!(fx.status(queued).await, RunStatus::Queued);
    // The dedupe window ends with retention.
    assert!(matches!(
        fx.store.enqueue(keyed(json!("a"), "ka")).await.must("reuse key"),
        EnqueueOutcome::Created(id) if id != a
    ));
    let again = EnqueueRequest {
        run_id: Some(b),
        ..req(json!("b"))
    };
    assert_eq!(
        fx.store.enqueue(again).await.must("reuse id"),
        EnqueueOutcome::Created(b)
    );
}

/// Deleting a parent detaches its children, which keep running.
pub async fn retention_detaches_children(env: &dyn ContractEnv) {
    let fx = Fx::new(env);
    let (p, lp) = fx.running(json!("parent")).await;
    let c = RunId(uuid::Uuid::from_u128(
        0xC1D0_0000_0000_4000_8000_0000_0000_0200,
    ));
    let creq = EnqueueRequest {
        run_id: Some(c),
        idempotency_key: Some(child_idempotency_key(&p, "c")),
        parent: Some(ParentLink {
            parent_run_id: p,
            promise_name: "child:c".to_owned(),
            cancel_with_parent: false,
        }),
        ..req(json!("child"))
    };
    fx.store
        .enqueue_child(&lp, &[], child_entry(0, "c", c), creq)
        .await
        .must("child");
    let lc = fx.claim_only(c, 2).await.lease;
    fx.store
        .complete(&lp, &[], json!("p"))
        .await
        .must("parent completes");
    fx.advance(1).await;
    let cutoff = fx.now().await;
    assert_eq!(
        fx.store
            .delete_terminal_before(cutoff, 10)
            .await
            .must("delete"),
        1
    );
    let r = fx.run(c).await;
    assert_eq!((r.status, r.parent_run_id), (RunStatus::Running, None));
    fx.store
        .complete(&lc, &[], json!("c"))
        .await
        .must("orphan completes");
    assert_eq!(fx.status(c).await, RunStatus::Completed);
}

/// `next_due_at` is the smallest `next_wake_at_ms` (queued not-before, running lease expiry, timer/retry due);
/// lock waiters have none.
pub async fn next_due_at_reports_min(env: &dyn ContractEnv) {
    let fx = Fx::new(env);
    assert_eq!(fx.store.next_due_at(None).await.must("empty"), None);
    let now = fx.now().await;
    let later = |ms: i64| EnqueueRequest {
        not_before_ms: Some(now + ms),
        ..req(json!(ms))
    };
    fx.start_req(later(50_000)).await;
    let soon = fx.start_req(later(3_000)).await;
    assert_eq!(
        fx.store.next_due_at(None).await.must("min"),
        Some(now + 3_000)
    );
    fx.advance(3_000).await;
    let lease = i64::try_from(LEASE_MS).unwrap_or(0);
    let ls = fx.claim_only(soon, 1).await.lease;
    assert_eq!(
        fx.store.next_due_at(None).await.must("lease expiry"),
        Some(now + 3_000 + lease)
    );
    fx.store
        .lock_acquire(&ls, &[], acquire(0, "k"), "k")
        .await
        .must("lock");
    let (w, lw) = fx.running(json!("waiter")).await;
    fx.store
        .lock_acquire(&lw, &[], acquire(0, "k"), "k")
        .await
        .must("wait");
    assert_eq!(fx.run(w).await.next_wake_at_ms, None);
    assert_eq!(
        fx.store.next_due_at(None).await.must("waiter adds nothing"),
        Some(now + 3_000 + lease)
    );
    fx.store
        .complete(&ls, &[], json!(1))
        .await
        .must("holder completes");
    assert_eq!(
        fx.store.next_due_at(None).await.must("hand-off"),
        Some(now + 3_000)
    );
    assert_eq!(fx.store.store_now_ms().await.must("store now"), now + 3_000);
}

/// `next_due_at` also covers the next tick of every enabled schedule.
pub async fn next_due_at_includes_schedules(env: &dyn ContractEnv) {
    let fx = Fx::new(env);
    let s = &fx.store;
    let now = fx.now().await;
    let spec = ScheduleSpec::new("s", "* * * * *", "UTC", "contract.w", json!(1));
    let disabled = ScheduleSpec {
        enabled: false,
        ..spec.clone()
    };
    let id = s.upsert_schedule(disabled).await.must("disabled");
    assert_eq!(s.next_due_at(None).await.must("disabled"), None);
    s.set_schedule_enabled(&id, true).await.must("enable");
    let tick = now + 60_000;
    assert_eq!(s.next_due_at(None).await.must("tick"), Some(tick));
    let later = EnqueueRequest {
        not_before_ms: Some(now + 90_000),
        ..req(json!(1))
    };
    fx.start_req(later).await;
    assert_eq!(s.next_due_at(None).await.must("tick first"), Some(tick));
    let sooner = EnqueueRequest {
        not_before_ms: Some(now + 30_000),
        ..req(json!(2))
    };
    let sooner = fx.start_req(sooner).await;
    assert_eq!(
        s.next_due_at(None).await.must("run first"),
        Some(now + 30_000)
    );
    s.cancel_run(&sooner, "x").await.must("cancel");
    s.set_schedule_enabled(&id, false).await.must("disable");
    assert_eq!(s.next_due_at(None).await.must("off"), Some(now + 90_000));
}
