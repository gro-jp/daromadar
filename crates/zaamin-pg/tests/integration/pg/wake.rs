//! LISTEN/NOTIFY wake signal (spec 01 §10.8, §Tests "LISTEN/NOTIFY").

use std::time::Duration;

use serde_json::json;
use zaamin_core::{JournalStore, WakeEvent, WakeSignal};
use zaamin_pg::{LISTENER_APPLICATION_NAME, PgWakeSignal};

use super::env::{PgEnv, req};
use super::store::pg_test;

async fn listener_pids(env: &PgEnv) -> Vec<i32> {
    sqlx::query_scalar(
        "SELECT pid FROM pg_stat_activity WHERE datname = current_database() AND application_name = $1",
    )
    .bind(LISTENER_APPLICATION_NAME)
    .fetch_all(&env.owner)
    .await
    .unwrap()
}

/// Waits until a hint arrives (other events are ignored), at most `ms`.
async fn hint_within(
    sub: &mut Box<dyn zaamin_core::WakeSubscription>,
    ms: u64,
) -> Option<WakeEvent> {
    let deadline = tokio::time::Instant::now() + Duration::from_millis(ms);
    loop {
        let left = deadline.saturating_duration_since(tokio::time::Instant::now());
        if left.is_zero() {
            return None;
        }
        let left_ms = u64::try_from(left.as_millis()).unwrap_or(u64::MAX);
        match sub.wait(left_ms).await {
            WakeEvent::Timeout => return None,
            e @ WakeEvent::Hint(_) => return Some(e),
            WakeEvent::Gap => {}
        }
    }
}

pg_test!(hint_after_commit_only, |env| {
    let signal = PgWakeSignal::from_pool(&env.app);
    let mut sub = signal.subscribe().await.unwrap();
    assert_eq!(sub.wait(50).await, WakeEvent::Timeout);
    // A NOTIFY inside an open transaction is not delivered before COMMIT.
    let mut tx = env.app.begin().await.unwrap();
    sqlx::query("SELECT pg_notify('zaamin_wake', 'x')")
        .execute(&mut *tx)
        .await
        .unwrap();
    assert_eq!(sub.wait(200).await, WakeEvent::Timeout);
    tx.rollback().await.unwrap();
    assert_eq!(
        sub.wait(200).await,
        WakeEvent::Timeout,
        "rolled back: never delivered"
    );
    // The store's enqueue notifies with the run id after commit.
    let id = env.store.enqueue(req(json!(1))).await.unwrap().run_id();
    match hint_within(&mut sub, 5_000).await {
        Some(WakeEvent::Hint(h)) => assert_eq!(h.run_id, Some(id)),
        other => panic!("expected a hint, got {other:?}"),
    }
    assert!(
        signal
            .publish(&zaamin_core::WakeHint::default())
            .await
            .is_ok()
    );
    drop(sub);
});

pg_test!(listener_restart_reports_gap_then_resumes, |env| {
    let signal = PgWakeSignal::from_pool(&env.app);
    let mut sub = signal.subscribe().await.unwrap();
    let pids = listener_pids(&env).await;
    assert_eq!(pids.len(), 1, "one dedicated listener connection");
    // Same role as the listener (no pg_signal_backend needed).
    sqlx::query("SELECT pg_terminate_backend($1)")
        .bind(pids[0])
        .execute(&env.app)
        .await
        .unwrap();
    let mut gap = false;
    for _ in 0..50 {
        match sub.wait(200).await {
            WakeEvent::Gap => {
                gap = true;
                break;
            }
            WakeEvent::Timeout => {}
            WakeEvent::Hint(h) => panic!("unexpected hint {h:?}"),
        }
    }
    assert!(gap, "a lost listener connection is reported as Gap");
    // After the gap the caller rescans: the run enqueued while disconnected is claimable from the due index.
    let id = env.store.enqueue(req(json!(2))).await.unwrap().run_id();
    match hint_within(&mut sub, 5_000).await {
        Some(WakeEvent::Hint(h)) => assert_eq!(h.run_id, Some(id)),
        other => panic!("expected a hint after reconnect, got {other:?}"),
    }
    assert_eq!(listener_pids(&env).await.len(), 1);
    drop(sub);
});

pg_test!(polling_alone_finds_due_runs, |env| {
    // Hints are only hints: with no subscription at all, a claim pass finds every due run.
    let ids: Vec<_> = enqueue_n(&env, 5).await;
    let claimed = env
        .store
        .claim(
            &super::env::worker(1),
            &super::env::registered(),
            10,
            super::env::LEASE_MS,
        )
        .await
        .unwrap();
    assert_eq!(claimed.len(), ids.len());
});

async fn enqueue_n(env: &PgEnv, n: usize) -> Vec<zaamin_core::RunId> {
    let mut out = Vec::with_capacity(n);
    for i in 0..n {
        out.push(env.store.enqueue(req(json!(i))).await.unwrap().run_id());
    }
    out
}
