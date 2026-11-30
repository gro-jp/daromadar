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

// Schedules whose rows another session holds do not use up the batch: the pass fires the unlocked ones behind them
// (agy M1 review Part 1 #6).
pg_test!(locked_schedules_do_not_starve_unlocked, |env| {
    let s = env.store.as_ref();
    let mut ids = Vec::new();
    for name in ["s1", "s2", "s3"] {
        ids.push(s.upsert_schedule(spec(name)).await.unwrap());
        // Distinct due times: s1 is the oldest.
        env.advance(60_000).await;
    }
    let raw: Vec<uuid::Uuid> = ids[..2].iter().map(|i| i.0).collect();
    let mut holder = env.owner.begin().await.unwrap();
    sqlx::query("SELECT 1 FROM zaamin.schedules WHERE schedule_id = ANY($1) FOR UPDATE")
        .bind(&raw)
        .fetch_all(&mut *holder)
        .await
        .unwrap();
    let reports = s.materialize_due_ticks(&registered(), 2).await.unwrap();
    let fired: Vec<ScheduleId> = reports.iter().map(|r| r.schedule_id).collect();
    assert_eq!(fired, vec![ids[2]]);
    holder.rollback().await.unwrap();
    // Unlocked again: the oldest two due ones, in due order.
    let reports = s.materialize_due_ticks(&registered(), 2).await.unwrap();
    let fired: Vec<ScheduleId> = reports.iter().map(|r| r.schedule_id).collect();
    assert_eq!(fired, vec![ids[0], ids[1]]);
    env.advance(60_000).await;
    let reports = s.materialize_due_ticks(&registered(), 2).await.unwrap();
    assert_eq!(reports.len(), 2, "the limit holds");
});

// A tick whose run exists already is fired by that run; a run that has the tick's key without being its run blocks
// the schedule: its transaction (with the runs of the ticks before) is rolled back and the cursor stays, and the other
// schedules go on (codex M1 review Part 1 #10). Neither can be written through the store, so the rows are edited.
pg_test!(existing_runs_of_a_tick_are_checked, |env| {
    let s = env.store.as_ref();
    let all = |name: &str| ScheduleSpec {
        misfire_policy: MisfirePolicy::RunAll,
        ..spec(name)
    };
    let a = s.upsert_schedule(all("a")).await.unwrap();
    env.advance(60_000).await;
    let first = s.materialize_due_ticks(&registered(), 10).await.unwrap();
    let run = first[0].fired[0].run_id;
    let rewind = || async {
        sqlx::query("UPDATE zaamin.schedules SET next_tick_ms = $1 WHERE schedule_id = $2")
            .bind(START_MS + 60_000)
            .bind(a.0)
            .execute(&env.owner)
            .await
            .unwrap();
    };
    rewind().await;
    let changed = ScheduleSpec {
        input: json!("changed"),
        ..all("a")
    };
    s.upsert_schedule(changed).await.unwrap();
    env.advance(60_000).await;
    let again = s.materialize_due_ticks(&registered(), 10).await.unwrap();
    let fired: Vec<_> = again[0]
        .fired
        .iter()
        .map(|f| (f.tick_ms, f.created))
        .collect();
    assert_eq!(
        fired,
        vec![(START_MS + 60_000, false), (START_MS + 120_000, true)]
    );
    assert_eq!(again[0].fired[0].run_id, run);

    // The key of the third tick, a later one than the ticks to fire before it, belongs to another run.
    let key = zaamin_core::cron::tick_idempotency_key(&a, START_MS + 240_000);
    for (schedule_id, tick_ms) in [
        (Some(a.0), Some(1_i64)),
        (Some(uuid::Uuid::from_u128(99)), Some(START_MS + 240_000)),
        (None, None),
    ] {
        sqlx::query(
            "UPDATE zaamin.runs SET idempotency_key = $2, schedule_id = $3, scheduled_for_ms = $4 \
             WHERE run_id = $1",
        )
        .bind(run.0)
        .bind(&key)
        .bind(schedule_id)
        .bind(tick_ms)
        .execute(&env.owner)
        .await
        .unwrap();
        let b = s.upsert_schedule(all("b")).await.unwrap();
        env.advance(120_000).await;
        let before = s.list_runs(&RunFilter::default()).await.unwrap().len();
        let rec = s.list_schedules().await.unwrap().remove(0);
        let reports = s.materialize_due_ticks(&registered(), 1).await.unwrap();
        assert_eq!(
            reports.len(),
            2,
            "a blocked schedule does not use up the limit"
        );
        assert_eq!(reports[0].schedule_id, a);
        assert_eq!(reports[0].blocked_by, Some(run));
        assert!(reports[0].left_due && reports[0].fired.is_empty());
        assert_eq!(reports[0].next_tick_ms, rec.next_tick_ms);
        assert_eq!(reports[1].schedule_id, b);
        assert_eq!((reports[1].blocked_by, reports[1].fired.len()), (None, 2));
        assert_eq!(
            s.list_runs(&RunFilter::default()).await.unwrap().len(),
            before + 2,
            "the blocked schedule's earlier tick is rolled back"
        );
        assert_eq!(s.list_schedules().await.unwrap().remove(0), rec);
        s.delete_schedule(&b).await.unwrap();
    }
});

// A schedule row that cannot be read (its expression, zone or policy does not parse, or its input is nested too deep:
// an older or newer build, or direct SQL) is left due and reported; the schedules behind it fire, and it does not use
// up the batch.
pg_test!(unreadable_schedules_do_not_block_the_others, |env| {
    let s = env.store.as_ref();
    let deep = format!("{}0{}", "[".repeat(300), "]".repeat(300));
    let broken = [
        ("b1", "cron_expr = 'every day'".to_owned(), "cron_expr"),
        ("b2", "time_zone = 'Mars/Olympus'".to_owned(), "cron_expr"),
        ("b3", format!("input = '{deep}'::jsonb"), "input"),
        ("b4", "workflow_version = 0".to_owned(), "workflow_version"),
    ];
    let mut ids = Vec::new();
    for name in ["b1", "b2", "b3", "b4", "c1", "c2"] {
        ids.push(s.upsert_schedule(spec(name)).await.unwrap());
        // Distinct due times: b1 is the oldest.
        env.advance(60_000).await;
    }
    for (name, set, _) in &broken {
        let sql = format!("UPDATE zaamin.schedules SET {set} WHERE name = $1");
        let sql = sqlx::query(sqlx::AssertSqlSafe(sql)).bind(*name);
        sql.execute(&env.owner).await.unwrap();
    }
    // A counter that makes no sense is no reason not to fire.
    sqlx::query("UPDATE zaamin.schedules SET skipped_ticks = -1 WHERE name = 'c2'")
        .execute(&env.owner)
        .await
        .unwrap();
    let reports = s.materialize_due_ticks(&registered(), 4).await.unwrap();
    let seen: Vec<(ScheduleId, bool, usize)> = reports
        .iter()
        .map(|r| (r.schedule_id, r.left_due, r.fired.len()))
        .collect();
    let want: Vec<(ScheduleId, bool, usize)> = ids
        .iter()
        .enumerate()
        .map(|(n, id)| (*id, n < 4, usize::from(n >= 4)))
        .collect();
    assert_eq!(seen, want);
    assert_eq!(reports[0].next_tick_ms, Some(START_MS + 60_000));
    // They stay where they were; nothing else is due.
    let reports = s.materialize_due_ticks(&registered(), 4).await.unwrap();
    assert!(reports.iter().all(|r| r.left_due), "{reports:?}");
    // The owner sees every one of them and what is wrong, and can switch them off, save them again or delete them.
    for (rec, name) in s
        .list_schedules()
        .await
        .unwrap()
        .iter()
        .zip(["b1", "b2", "b3", "b4", "c1", "c2"])
    {
        let bad = broken.iter().find(|b| b.0 == name).map(|b| b.2);
        let bad: Vec<&str> = bad.into_iter().collect();
        assert_eq!((rec.spec.name.as_str(), &rec.unreadable), (name, &bad));
    }
    s.set_schedule_enabled(&ids[0], false).await.unwrap();
    assert!(s.set_schedule_enabled(&ids[0], true).await.is_err());
    assert_eq!(s.upsert_schedule(spec("b2")).await.unwrap(), ids[1]);
    s.delete_schedule(&ids[2]).await.unwrap();
    assert_eq!(s.upsert_schedule(spec("b4")).await.unwrap(), ids[3]);
    env.advance(60_000).await;
    let reports = s.materialize_due_ticks(&registered(), 10).await.unwrap();
    let mut fired: Vec<ScheduleId> = reports
        .iter()
        .filter(|r| !r.fired.is_empty())
        .map(|r| r.schedule_id)
        .collect();
    fired.sort();
    let mut want = vec![ids[1], ids[3], ids[4], ids[5]];
    want.sort();
    assert_eq!(fired, want, "b2 and b4 were repaired");
});

// However many unreadable rows have older ticks, the readable ones behind them fire in the same call, up to the limit;
// and a row that is repaired behind the store's back, even without a new `updated_at_ms`, fires in the next one.
pg_test!(unreadable_schedules_do_not_use_up_the_batch, |env| {
    let s = env.store.as_ref();
    let mut bad = Vec::new();
    for n in 0..5 {
        bad.push(s.upsert_schedule(spec(&format!("bad{n}"))).await.unwrap());
    }
    env.advance(1).await;
    let mut good = Vec::new();
    for name in ["good0", "good1"] {
        good.push(s.upsert_schedule(spec(name)).await.unwrap());
    }
    sqlx::query(
        "UPDATE zaamin.schedules SET time_zone = 'Mars/Olympus', next_tick_ms = next_tick_ms - 1 \
         WHERE name LIKE 'bad%'",
    )
    .execute(&env.owner)
    .await
    .unwrap();
    env.advance(60_000).await;
    let fired = async |limit| -> Vec<ScheduleId> {
        let reports = s.materialize_due_ticks(&registered(), limit).await.unwrap();
        let fired = reports.iter().filter(|r| !r.fired.is_empty());
        fired.map(|r| r.schedule_id).collect()
    };
    let first = fired(1).await;
    assert_eq!(first.len(), 1);
    let second = fired(1).await;
    assert_eq!(second.len(), 1);
    let mut both = [first, second].concat();
    both.sort();
    good.sort();
    assert_eq!(both, good);
    assert!(fired(1).await.is_empty());
    sqlx::query("UPDATE zaamin.schedules SET time_zone = 'UTC' WHERE name = 'bad0'")
        .execute(&env.owner)
        .await
        .unwrap();
    assert_eq!(fired(1).await, vec![bad[0]]);
});
