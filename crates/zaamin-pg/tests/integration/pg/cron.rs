//! Cron schedules on PostgreSQL (spec 01 §12): upsert by name, enable/disable, at-most-once materialization.

use serde_json::json;
use zaamin_core::{JournalStore, MisfirePolicy, RunFilter, ScheduleId, ScheduleSpec, ZaaminError};

use super::env::{PgEnv, START_MS, registered};
use super::store::pg_test;

fn spec(name: &str) -> ScheduleSpec {
    ScheduleSpec::new(name, "* * * * *", "UTC", "it.w", json!({"tick": true}))
}

pg_test!(schedule_upsert_enable_delete, |env| {
    let s = env.store.as_ref();
    let id = s.upsert_schedule(spec("minutely")).await.unwrap();
    assert_eq!(
        s.upsert_schedule(spec("minutely")).await.unwrap(),
        id,
        "same name, same id"
    );
    let list = s.list_schedules().await.unwrap();
    assert_eq!(list.len(), 1);
    assert_eq!(list[0].next_tick_ms, Some(START_MS + 60_000));
    assert_eq!(list[0].spec, spec("minutely"));
    s.set_schedule_enabled(&id, false).await.unwrap();
    env.advance(120_000).await;
    assert!(
        s.materialize_due_ticks(&registered(), 10)
            .await
            .unwrap()
            .is_empty()
    );
    s.set_schedule_enabled(&id, true).await.unwrap();
    assert_eq!(
        s.list_schedules().await.unwrap()[0].next_tick_ms,
        Some(START_MS + 180_000),
        "re-enabling recomputes from now"
    );
    s.delete_schedule(&id).await.unwrap();
    assert_eq!(
        s.delete_schedule(&id).await,
        Err(ZaaminError::ScheduleNotFound)
    );
    let ghost = ScheduleId(uuid::Uuid::from_u128(1));
    assert_eq!(
        s.set_schedule_enabled(&ghost, true).await,
        Err(ZaaminError::ScheduleNotFound)
    );
    let mut bad = spec("bad");
    bad.max_catchup = 0;
    assert!(s.upsert_schedule(bad).await.is_err());
});

pg_test!(ticks_materialize_once_with_misfire_policy, |env| {
    let s = env.store.clone();
    let once = s.upsert_schedule(spec("once")).await.unwrap();
    let mut all = spec("all");
    all.misfire_policy = MisfirePolicy::RunAll;
    all.max_catchup = 3;
    let all = s.upsert_schedule(all).await.unwrap();
    let mut other = spec("other");
    other.workflow_name = "it.unregistered".into();
    let other = s.upsert_schedule(other).await.unwrap();
    env.advance(5 * 60_000).await;
    // Two concurrent materializers: each tick still yields at most one run (G9).
    let keys = registered();
    let (a, b) = tokio::join!(
        s.materialize_due_ticks(&keys, 10),
        s.materialize_due_ticks(&keys, 10)
    );
    let reports: Vec<_> = a.unwrap().into_iter().chain(b.unwrap()).collect();
    let created = |id| {
        reports
            .iter()
            .filter(|r| r.schedule_id == id)
            .flat_map(|r| r.fired.iter().filter(|f| f.created))
            .count()
    };
    assert_eq!(created(once), 1, "RunOnce fires the latest due tick");
    assert_eq!(created(all), 3, "RunAll fires the first max_catchup ticks");
    assert!(reports.iter().any(|r| r.schedule_id == other && r.left_due));
    let runs = s
        .list_runs(&RunFilter {
            schedule_id: Some(once),
            ..RunFilter::default()
        })
        .await
        .unwrap();
    assert_eq!(runs.len(), 1);
    assert_eq!(runs[0].scheduled_for_ms, Some(START_MS + 5 * 60_000));
    let rec = s.list_schedules().await.unwrap();
    let once_rec = rec.iter().find(|r| r.schedule_id == once).unwrap();
    assert_eq!(
        (
            once_rec.last_tick_ms,
            once_rec.skipped_ticks,
            once_rec.next_tick_ms
        ),
        (Some(START_MS + 5 * 60_000), 4, Some(START_MS + 6 * 60_000))
    );
    let other_rec = rec.iter().find(|r| r.schedule_id == other).unwrap();
    assert_eq!(
        other_rec.next_tick_ms,
        Some(START_MS + 60_000),
        "left due, not advanced"
    );
    // Nothing more is due for the registered schedules.
    let again = s.materialize_due_ticks(&registered(), 10).await.unwrap();
    assert!(again.iter().all(|r| r.schedule_id == other));
    let claimed = s
        .claim(
            &super::env::worker(1),
            &registered(),
            100,
            super::env::LEASE_MS,
        )
        .await
        .unwrap();
    assert_eq!(claimed.len(), 4);
    assert!(claimed.iter().all(|c| c.schedule.is_some()));
});

pg_test!(concurrent_materializers_create_one_run_per_tick, |env| {
    // Three schedules, four materializers on four connections released at once, ten minutes of ticks.
    let s = env.store.as_ref();
    let mut ids = Vec::new();
    for name in ["a", "b", "c"] {
        let spec = ScheduleSpec {
            misfire_policy: MisfirePolicy::RunAll,
            ..spec(name)
        };
        ids.push(s.upsert_schedule(spec).await.unwrap());
    }
    for _ in 0..10 {
        env.advance(60_000).await;
        let barrier = std::sync::Arc::new(tokio::sync::Barrier::new(4));
        let mut tasks = Vec::new();
        for _ in 0..4 {
            let (store, b) = (env.store.clone(), std::sync::Arc::clone(&barrier));
            tasks.push(tokio::spawn(async move {
                b.wait().await;
                store
                    .materialize_due_ticks(&registered(), 10)
                    .await
                    .unwrap()
            }));
        }
        let mut created = 0;
        for t in tasks {
            created += t
                .await
                .unwrap()
                .iter()
                .flat_map(|r| &r.fired)
                .filter(|f| f.created)
                .count();
        }
        assert_eq!(created, ids.len(), "one new run per schedule and tick");
    }
    let dupes: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM (SELECT schedule_id, scheduled_for_ms FROM zaamin.runs \
         WHERE schedule_id IS NOT NULL GROUP BY 1, 2 HAVING count(*) > 1) d",
    )
    .fetch_one(&env.owner)
    .await
    .unwrap();
    assert_eq!(dupes, 0);
    for id in ids {
        let runs = s
            .list_runs(&RunFilter {
                schedule_id: Some(id),
                ..RunFilter::default()
            })
            .await
            .unwrap();
        assert_eq!(runs.len(), 10);
    }
});
