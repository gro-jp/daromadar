//! Contract cases: cron schedules and misfire policies (G9, spec 01 §12).
//!
//! The environment's clock starts at [`CONTRACT_START_MS`] (2026-01-01T00:00:00Z), so minutely and hourly ticks
//! fall on round times relative to it.

use serde_json::json;

use super::fixture::{Fx, Must, assert_err, wf};
use super::{CONTRACT_START_MS, ContractEnv};
use crate::cron::{MisfirePolicy, ScheduleRecord, ScheduleSpec, TickReport};
use crate::error::ZaaminError;
use crate::ids::{RunId, ScheduleId, WorkflowKey};
use crate::limits::DEFAULT_PAYLOAD_MAX_BYTES;
use crate::store::RunFilter;
use crate::wake::{WakeEvent, WakeHint, WakeSubscription};

const MIN: i64 = 60_000;
const HOUR: i64 = 3_600_000;

fn spec(name: &str, expr: &str) -> ScheduleSpec {
    ScheduleSpec::new(name, expr, "UTC", "contract.w", json!({"tick": true}))
}

/// Upserts `s`.
async fn upsert(fx: &Fx<'_>, s: ScheduleSpec) -> ScheduleId {
    fx.store.upsert_schedule(s).await.must("upsert_schedule")
}

async fn record(fx: &Fx<'_>, id: ScheduleId) -> ScheduleRecord {
    fx.store
        .list_schedules()
        .await
        .must("list_schedules")
        .into_iter()
        .find(|s| s.schedule_id == id)
        .must("schedule row")
}

async fn materialize(fx: &Fx<'_>, current: &[WorkflowKey]) -> Vec<TickReport> {
    fx.store
        .materialize_due_ticks(current, 10)
        .await
        .must("materialize_due_ticks")
}

/// Moves the store clock to `t` (ms since the epoch), which must not be in the past.
async fn advance_to(fx: &Fx<'_>, t: i64) {
    let now = fx.now().await;
    assert!(
        t >= now,
        "the contract clock must start at or before CONTRACT_START_MS"
    );
    fx.advance(u64::try_from(t - now).unwrap_or(0)).await;
}

fn fired_ticks(r: &TickReport) -> Vec<i64> {
    r.fired.iter().map(|f| f.tick_ms).collect()
}

/// The single report of one materialization pass.
fn only(mut reports: Vec<TickReport>) -> TickReport {
    assert_eq!(reports.len(), 1, "one due schedule");
    reports.remove(0)
}

/// Upserting by name keeps the schedule id; unknown ids are `ScheduleNotFound`.
pub async fn upsert_same_name_returns_same_id(env: &dyn ContractEnv) {
    let fx = Fx::new(env);
    advance_to(&fx, CONTRACT_START_MS).await;
    let a = upsert(&fx, spec("a", "* * * * *")).await;
    let changed = ScheduleSpec {
        input: json!({"v": 2}),
        ..spec("a", "* * * * *")
    };
    assert_eq!(upsert(&fx, changed).await, a);
    let b = upsert(&fx, spec("b", "0 * * * *")).await;
    assert_ne!(a, b);
    let all = fx.store.list_schedules().await.must("list");
    assert_eq!(
        all.iter().map(|s| s.spec.name.as_str()).collect::<Vec<_>>(),
        vec!["a", "b"]
    );
    let ra = record(&fx, a).await;
    assert_eq!(ra.spec.input, json!({"v": 2}));
    assert_eq!(ra.next_tick_ms, Some(CONTRACT_START_MS + MIN));
    assert_eq!(
        record(&fx, b).await.next_tick_ms,
        Some(CONTRACT_START_MS + HOUR)
    );
    // A changed expression recomputes the next tick from now; the id stays.
    advance_to(&fx, CONTRACT_START_MS + 90_000).await;
    assert_eq!(upsert(&fx, spec("a", "0 * * * *")).await, a);
    assert_eq!(
        record(&fx, a).await.next_tick_ms,
        Some(CONTRACT_START_MS + HOUR)
    );
    let ghost = ScheduleId(uuid::Uuid::from_u128(1));
    assert_err(
        fx.store.set_schedule_enabled(&ghost, false).await,
        &ZaaminError::ScheduleNotFound,
        "enable unknown",
    );
    assert_err(
        fx.store.delete_schedule(&ghost).await,
        &ZaaminError::ScheduleNotFound,
        "delete unknown",
    );
    fx.store.delete_schedule(&b).await.must("delete");
    assert_eq!(fx.store.list_schedules().await.must("list").len(), 1);
}

/// A disabled schedule fires nothing; re-enabling recomputes the next tick from now.
pub async fn set_enabled_false_stops_ticks(env: &dyn ContractEnv) {
    let fx = Fx::new(env);
    advance_to(&fx, CONTRACT_START_MS).await;
    let id = upsert(&fx, spec("s", "* * * * *")).await;
    fx.store
        .set_schedule_enabled(&id, false)
        .await
        .must("disable");
    assert!(!record(&fx, id).await.spec.enabled);
    advance_to(&fx, CONTRACT_START_MS + 5 * MIN + 30_000).await;
    assert!(materialize(&fx, &[wf()]).await.is_empty());
    fx.store
        .set_schedule_enabled(&id, true)
        .await
        .must("enable");
    assert_eq!(
        record(&fx, id).await.next_tick_ms,
        Some(CONTRACT_START_MS + 6 * MIN)
    );
    assert!(materialize(&fx, &[wf()]).await.is_empty());
    advance_to(&fx, CONTRACT_START_MS + 6 * MIN).await;
    let r = only(materialize(&fx, &[wf()]).await);
    assert_eq!(fired_ticks(&r), vec![CONTRACT_START_MS + 6 * MIN]);
}

/// A due tick is materialized once, as a run carrying the schedule and tick; the next tick is advanced.
pub async fn tick_materialized_once(env: &dyn ContractEnv) {
    let fx = Fx::new(env);
    advance_to(&fx, CONTRACT_START_MS).await;
    let id = upsert(&fx, spec("s", "* * * * *")).await;
    let tick = CONTRACT_START_MS + MIN;
    advance_to(&fx, tick).await;
    let r = only(materialize(&fx, &[wf()]).await);
    assert_eq!(fired_ticks(&r), vec![tick]);
    assert!(r.fired[0].created);
    assert_eq!(
        (r.skipped, r.next_tick_ms, r.left_due),
        (0, Some(tick + MIN), false)
    );
    assert!(materialize(&fx, &[wf()]).await.is_empty());
    let run = fx.run(r.fired[0].run_id).await;
    assert_eq!(run.schedule_id, Some(id));
    assert_eq!(run.scheduled_for_ms, Some(tick));
    assert_eq!(run.idempotency_key, Some(format!("cron:{id}:{tick}")));
    assert_eq!((run.workflow, run.input), (wf(), json!({"tick": true})));
    let c = fx.claim_only(run.run_id, 1).await;
    assert_eq!(
        c.schedule.map(|s| (s.schedule_id, s.tick_ms)),
        Some((id, tick))
    );
    let rec = record(&fx, id).await;
    assert_eq!(
        (rec.last_tick_ms, rec.next_tick_ms),
        (Some(tick), Some(tick + MIN))
    );
}

/// Two concurrent materializers create one run per tick.
pub async fn concurrent_materializers_one_run_per_tick(env: &dyn ContractEnv) {
    let fx = Fx::new(env);
    advance_to(&fx, CONTRACT_START_MS).await;
    let id = upsert(&fx, spec("s", "* * * * *")).await;
    advance_to(&fx, CONTRACT_START_MS + MIN).await;
    let (a, b) = futures::future::join(
        fx.store.materialize_due_ticks(&[wf()], 10),
        fx.store.materialize_due_ticks(&[wf()], 10),
    )
    .await;
    let created: usize = a
        .must("a")
        .iter()
        .chain(b.must("b").iter())
        .map(|r| r.fired.iter().filter(|f| f.created).count())
        .sum();
    assert_eq!(created, 1);
    let runs = fx
        .store
        .list_runs(&RunFilter {
            schedule_id: Some(id),
            ..RunFilter::default()
        })
        .await
        .must("list");
    assert_eq!(runs.len(), 1);
}

/// `Skip` fires the latest due tick when it is within the grace window and skips the stale ones.
pub async fn misfire_skip_within_grace(env: &dyn ContractEnv) {
    let fx = Fx::new(env);
    advance_to(&fx, CONTRACT_START_MS).await;
    let s = ScheduleSpec {
        misfire_policy: MisfirePolicy::Skip,
        misfire_grace_ms: 60_000,
        ..spec("s", "* * * * *")
    };
    let id = upsert(&fx, s).await;
    advance_to(&fx, CONTRACT_START_MS + 3 * MIN + 30_000).await;
    let r = only(materialize(&fx, &[wf()]).await);
    assert_eq!(fired_ticks(&r), vec![CONTRACT_START_MS + 3 * MIN]);
    assert_eq!(r.skipped, 2);
    let rec = record(&fx, id).await;
    assert_eq!(rec.last_tick_ms, Some(CONTRACT_START_MS + 3 * MIN));
    assert_eq!(rec.next_tick_ms, Some(CONTRACT_START_MS + 4 * MIN));
    assert_eq!(rec.skipped_ticks, 2);
}

fn hourly_skip() -> ScheduleSpec {
    ScheduleSpec {
        misfire_policy: MisfirePolicy::Skip,
        misfire_grace_ms: 60_000,
        ..spec("h", "0 * * * *")
    }
}

/// `Skip` beyond the grace window fires nothing and advances the schedule.
pub async fn misfire_skip_beyond_grace(env: &dyn ContractEnv) {
    let fx = Fx::new(env);
    advance_to(&fx, CONTRACT_START_MS).await;
    let id = upsert(&fx, hourly_skip()).await;
    advance_to(&fx, CONTRACT_START_MS + HOUR + 30 * MIN).await;
    let r = only(materialize(&fx, &[wf()]).await);
    assert!(r.fired.is_empty());
    assert_eq!(
        (r.skipped, r.next_tick_ms),
        (1, Some(CONTRACT_START_MS + 2 * HOUR))
    );
    let rec = record(&fx, id).await;
    assert_eq!((rec.last_tick_ms, rec.skipped_ticks), (None, 1));
    assert!(fx.all_runs().await.is_empty());
}

/// `Skip` beyond grace keeps the previous `last_tick_ms`.
pub async fn misfire_skip_beyond_grace_keeps_last_tick_ms(env: &dyn ContractEnv) {
    let fx = Fx::new(env);
    advance_to(&fx, CONTRACT_START_MS).await;
    let id = upsert(&fx, hourly_skip()).await;
    advance_to(&fx, CONTRACT_START_MS + HOUR + 30_000).await;
    let r = only(materialize(&fx, &[wf()]).await);
    assert_eq!(fired_ticks(&r), vec![CONTRACT_START_MS + HOUR]);
    advance_to(&fx, CONTRACT_START_MS + 2 * HOUR + 30 * MIN).await;
    let r = only(materialize(&fx, &[wf()]).await);
    assert!(r.fired.is_empty());
    let rec = record(&fx, id).await;
    assert_eq!(rec.last_tick_ms, Some(CONTRACT_START_MS + HOUR));
    assert_eq!(rec.skipped_ticks, 1);
}

/// `RunOnce` fires only the latest due tick, never a stale one.
pub async fn misfire_run_once(env: &dyn ContractEnv) {
    let fx = Fx::new(env);
    advance_to(&fx, CONTRACT_START_MS).await;
    let id = upsert(&fx, spec("h", "0 * * * *")).await;
    advance_to(&fx, CONTRACT_START_MS + 5 * HOUR + 10 * MIN).await;
    let r = only(materialize(&fx, &[wf()]).await);
    assert_eq!(fired_ticks(&r), vec![CONTRACT_START_MS + 5 * HOUR]);
    assert_eq!(r.skipped, 4);
    assert_eq!(
        record(&fx, id).await.next_tick_ms,
        Some(CONTRACT_START_MS + 6 * HOUR)
    );
}

/// `RunAll` fires the first `max_catchup` due ticks and counts the rest as skipped.
pub async fn misfire_run_all_capped(env: &dyn ContractEnv) {
    let fx = Fx::new(env);
    advance_to(&fx, CONTRACT_START_MS).await;
    let s = ScheduleSpec {
        misfire_policy: MisfirePolicy::RunAll,
        max_catchup: 3,
        ..spec("s", "* * * * *")
    };
    let id = upsert(&fx, s).await;
    advance_to(&fx, CONTRACT_START_MS + 10 * MIN).await;
    let r = only(materialize(&fx, &[wf()]).await);
    assert_eq!(
        fired_ticks(&r),
        vec![
            CONTRACT_START_MS + MIN,
            CONTRACT_START_MS + 2 * MIN,
            CONTRACT_START_MS + 3 * MIN
        ]
    );
    assert_eq!(r.skipped, 7);
    let rec = record(&fx, id).await;
    assert_eq!(rec.next_tick_ms, Some(CONTRACT_START_MS + 11 * MIN));
    assert_eq!(rec.last_tick_ms, Some(CONTRACT_START_MS + 3 * MIN));
    assert_eq!(fx.all_runs().await.len(), 3);
}

/// A schedule created disabled is never fired.
pub async fn disabled_schedule_not_fired(env: &dyn ContractEnv) {
    let fx = Fx::new(env);
    advance_to(&fx, CONTRACT_START_MS).await;
    let s = ScheduleSpec {
        enabled: false,
        ..spec("s", "* * * * *")
    };
    upsert(&fx, s).await;
    advance_to(&fx, CONTRACT_START_MS + 10 * MIN).await;
    assert!(materialize(&fx, &[wf()]).await.is_empty());
    assert!(fx.all_runs().await.is_empty());
}

/// A schedule whose workflow is not registered is left due (not advanced) and fires once registered.
pub async fn unregistered_workflow_tick_left_due(env: &dyn ContractEnv) {
    let fx = Fx::new(env);
    advance_to(&fx, CONTRACT_START_MS).await;
    let s = ScheduleSpec {
        workflow_name: "contract.unreg".to_owned(),
        ..spec("s", "* * * * *")
    };
    let id = upsert(&fx, s).await;
    advance_to(&fx, CONTRACT_START_MS + 2 * MIN + 1).await;
    let r = only(materialize(&fx, &[wf()]).await);
    assert!(r.left_due && r.fired.is_empty());
    assert_eq!(
        record(&fx, id).await.next_tick_ms,
        Some(CONTRACT_START_MS + MIN)
    );
    assert!(fx.all_runs().await.is_empty());
    let unreg = WorkflowKey {
        name: "contract.unreg".to_owned(),
        version: 4,
    };
    let r = only(materialize(&fx, &[wf(), unreg.clone()]).await);
    assert_eq!(fired_ticks(&r), vec![CONTRACT_START_MS + 2 * MIN]);
    assert_eq!(
        fx.run(r.fired[0].run_id).await.workflow,
        unreg,
        "current version at tick time"
    );
}

/// Schedules left due (unregistered workflow, oldest ticks) do not use up the batch: with `limit` of them due
/// before a registered schedule, the registered one still fires in the same pass.
pub async fn left_due_schedules_do_not_starve_registered(env: &dyn ContractEnv) {
    let fx = Fx::new(env);
    advance_to(&fx, CONTRACT_START_MS).await;
    let limit = 3;
    let mut orphans = Vec::new();
    for n in 0..limit {
        let s = ScheduleSpec {
            workflow_name: "contract.gone".to_owned(),
            ..spec(&format!("orphan-{n}"), "* * * * *")
        };
        orphans.push(upsert(&fx, s).await);
    }
    let live = upsert(&fx, spec("live", "0 * * * *")).await;
    advance_to(&fx, CONTRACT_START_MS + HOUR + 1).await;
    let reports = fx
        .store
        .materialize_due_ticks(&[wf()], limit)
        .await
        .must("materialize_due_ticks");
    let live_report = reports
        .iter()
        .find(|r| r.schedule_id == live)
        .must("report of the registered schedule");
    assert_eq!(fired_ticks(live_report), vec![CONTRACT_START_MS + HOUR]);
    assert!(!live_report.left_due);
    assert_eq!(
        record(&fx, live).await.next_tick_ms,
        Some(CONTRACT_START_MS + 2 * HOUR)
    );
    let mut left: Vec<ScheduleId> = reports
        .iter()
        .filter(|r| r.left_due)
        .map(|r| r.schedule_id)
        .collect();
    left.sort();
    orphans.sort();
    assert_eq!(left, orphans, "every orphan is still reported left due");
    for o in orphans {
        assert_eq!(
            record(&fx, o).await.next_tick_ms,
            Some(CONTRACT_START_MS + MIN)
        );
    }
    assert_eq!(fx.all_runs().await.len(), 1);
}

/// America/New_York: the spring gap fires at the first instant after it; the autumn overlap fires once.
pub async fn dst_gap_and_overlap(env: &dyn ContractEnv) {
    let fx = Fx::new(env);
    let ny = |name: &str, expr: &str| ScheduleSpec {
        time_zone: "America/New_York".to_owned(),
        ..spec(name, expr)
    };
    // 2026-03-07T12:00Z; 02:30 local does not exist on 2026-03-08.
    advance_to(&fx, 1_772_884_800_000).await;
    let gap = upsert(&fx, ny("gap", "30 2 * * *")).await;
    let first_after_gap = 1_772_953_200_000; // 2026-03-08T07:00Z = 03:00 EDT
    assert_eq!(record(&fx, gap).await.next_tick_ms, Some(first_after_gap));
    advance_to(&fx, first_after_gap).await;
    let r = only(materialize(&fx, &[wf()]).await);
    assert_eq!(fired_ticks(&r), vec![first_after_gap]);
    assert_eq!(r.next_tick_ms, Some(1_773_037_800_000)); // 2026-03-09T06:30Z = 02:30 EDT
    fx.store.delete_schedule(&gap).await.must("delete gap");
    // 2026-10-31T12:00Z; 01:30 local happens twice on 2026-11-01.
    advance_to(&fx, 1_793_448_000_000).await;
    let overlap = upsert(&fx, ny("overlap", "30 1 * * *")).await;
    let first = 1_793_511_000_000; // 2026-11-01T05:30Z = 01:30 EDT
    assert_eq!(record(&fx, overlap).await.next_tick_ms, Some(first));
    advance_to(&fx, first).await;
    let r = only(materialize(&fx, &[wf()]).await);
    assert_eq!(fired_ticks(&r), vec![first]);
    assert_eq!(
        r.next_tick_ms,
        Some(1_793_601_000_000),
        "2026-11-02T06:30Z, not 06:30Z on 11-01"
    );
}

/// A schedule's input is the input of every run it creates, so it has their size limit, when the schedule is
/// created and when it is updated.
pub async fn schedule_input_payload_limit(env: &dyn ContractEnv) {
    let fx = Fx::new(env);
    let max = usize::try_from(DEFAULT_PAYLOAD_MAX_BYTES).unwrap_or(usize::MAX);
    let sized = |n: usize| ScheduleSpec {
        input: json!("x".repeat(n - 2)), // two quotes
        ..spec("s", "* * * * *")
    };
    let too_large = ZaaminError::PayloadTooLarge {
        what: "input",
        size: u64::from(DEFAULT_PAYLOAD_MAX_BYTES) + 1,
        max: u64::from(DEFAULT_PAYLOAD_MAX_BYTES),
    };
    assert_err(
        fx.store.upsert_schedule(sized(max + 1)).await,
        &too_large,
        "new schedule",
    );
    assert!(fx.store.list_schedules().await.must("list").is_empty());
    let id = upsert(&fx, sized(max)).await;
    assert_err(
        fx.store.upsert_schedule(sized(max + 1)).await,
        &too_large,
        "existing schedule",
    );
    assert_eq!(record(&fx, id).await.spec, sized(max));
}

/// The hints without a run id that arrive before the one of `marker`.
async fn hints_until(sub: &mut dyn WakeSubscription, marker: RunId) -> u32 {
    let mut n = 0;
    loop {
        match sub.wait(10_000).await {
            WakeEvent::Hint(WakeHint { run_id: None }) => n += 1,
            WakeEvent::Hint(WakeHint { run_id: Some(id) }) if id == marker => return n,
            other => panic!("unexpected wake event {other:?}"),
        }
    }
}

/// Creating, changing or enabling an enabled schedule publishes a wake hint, so that an idle worker reads its next
/// due time again; a schedule that is (or gets) disabled publishes none.
pub async fn schedule_changes_publish_a_hint(env: &dyn ContractEnv) {
    let fx = Fx::new(env);
    let mut sub = env.wake().subscribe().await.must("subscribe");
    let off = |name: &str| ScheduleSpec {
        enabled: false,
        ..spec(name, "* * * * *")
    };
    let a = upsert(&fx, off("a")).await;
    fx.store
        .set_schedule_enabled(&a, false)
        .await
        .must("already off");
    // A run enqueued at the end marks the end of a block of changes: its hint is the last one.
    let quiet = fx.start(json!("quiet")).await;
    assert_eq!(hints_until(&mut *sub, quiet).await, 0, "disabled schedule");
    fx.store.set_schedule_enabled(&a, true).await.must("on");
    let marker = fx.start(json!("enabled")).await;
    assert_eq!(hints_until(&mut *sub, marker).await, 1, "enabled");
    upsert(&fx, spec("b", "* * * * *")).await;
    upsert(&fx, spec("b", "0 * * * *")).await;
    let marker = fx.start(json!("created, changed")).await;
    assert_eq!(hints_until(&mut *sub, marker).await, 2, "created, changed");
    fx.store.set_schedule_enabled(&a, false).await.must("off");
    upsert(&fx, off("b")).await;
    let marker = fx.start(json!("disabled")).await;
    assert_eq!(hints_until(&mut *sub, marker).await, 0, "disabled");
}
