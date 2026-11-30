//! Cron schedules (spec 01 §12): upsert by name, enable/disable, delete, and tick materialization.

use sqlx::Row;
use sqlx::postgres::PgRow;
use zaamin_core::cron::{
    CronExpr, FiredTick, ScheduleRecord, TickReport, plan_ticks, tick_idempotency_key,
};
use zaamin_core::{
    EnqueueOutcome, EnqueueRequest, IdGen, RunId, ScheduleId, ScheduleSpec, ScheduledTick,
    WorkflowKey, ZaaminError,
};

use super::common::store_now;
use super::runs::enqueue_in_tx;
use crate::error::TxError;
use crate::rows::{self, SCHEDULE_COLS, to_i32, to_i64};
use crate::tx::Tx;

/// `upsert_schedule`: keyed by name; `new_id` is used only when the name is new. `next_tick_ms` is recomputed
/// from now when the expression, zone or `enabled` changes (and on insert).
pub(crate) async fn upsert(
    tx: &mut Tx,
    spec: &ScheduleSpec,
    new_id: ScheduleId,
) -> Result<ScheduleId, TxError> {
    let expr = CronExpr::parse(&spec.cron_expr, &spec.time_zone)?;
    let existing = sqlx::query(
        "SELECT schedule_id, cron_expr, time_zone, enabled, next_tick_ms FROM zaamin.schedules \
         WHERE name = $1 FOR UPDATE",
    )
    .bind(&spec.name)
    .fetch_optional(tx.conn())
    .await?;
    // After the row lock: a wait for it must not make `now` (and so the next tick) old.
    let now = store_now(tx).await?;
    let (id, next_tick) = match &existing {
        None => (new_id, expr.next_after(now)),
        Some(r) => {
            let changed = r.try_get::<String, _>("cron_expr")? != spec.cron_expr
                || r.try_get::<String, _>("time_zone")? != spec.time_zone
                || r.try_get::<bool, _>("enabled")? != spec.enabled;
            let next = if changed {
                expr.next_after(now)
            } else {
                r.try_get("next_tick_ms")?
            };
            (ScheduleId(r.try_get("schedule_id")?), next)
        }
    };
    let version = spec
        .workflow_version
        .map(|v| to_i32("workflow_version", v))
        .transpose()?;
    let grace = to_i64("misfire_grace_ms", spec.misfire_grace_ms)?;
    let max_catchup = to_i32("max_catchup", spec.max_catchup)?;
    let written = sqlx::query(
        "INSERT INTO zaamin.schedules (schedule_id, name, cron_expr, time_zone, workflow_name, workflow_version, \
         input, priority, misfire_policy, misfire_grace_ms, max_catchup, enabled, next_tick_ms, labels, \
         created_at_ms, updated_at_ms) \
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14, $15, $15) \
         ON CONFLICT (schedule_id) DO UPDATE SET cron_expr = EXCLUDED.cron_expr, time_zone = EXCLUDED.time_zone, \
         workflow_name = EXCLUDED.workflow_name, workflow_version = EXCLUDED.workflow_version, \
         input = EXCLUDED.input, priority = EXCLUDED.priority, misfire_policy = EXCLUDED.misfire_policy, \
         misfire_grace_ms = EXCLUDED.misfire_grace_ms, max_catchup = EXCLUDED.max_catchup, \
         enabled = EXCLUDED.enabled, next_tick_ms = EXCLUDED.next_tick_ms, labels = EXCLUDED.labels, \
         updated_at_ms = EXCLUDED.updated_at_ms \
         WHERE zaamin.schedules.name = EXCLUDED.name \
         RETURNING schedule_id",
    )
    .bind(id.0)
    .bind(&spec.name)
    .bind(&spec.cron_expr)
    .bind(&spec.time_zone)
    .bind(&spec.workflow_name)
    .bind(version)
    .bind(&spec.input)
    .bind(spec.priority)
    .bind(spec.misfire_policy.as_str())
    .bind(grace)
    .bind(max_catchup)
    .bind(spec.enabled)
    .bind(next_tick)
    .bind(&spec.labels)
    .bind(now)
    .fetch_optional(tx.conn())
    .await;
    match written {
        Ok(Some(_)) => {
            if spec.enabled {
                tx.notify(None).await?;
            }
            Ok(id)
        }
        // The generated id belongs to a schedule with another name: run again with a new id.
        Ok(None) => Err(TxError::Restart),
        // A concurrent upsert inserted the same name first: run again, which takes the update path.
        Err(e) if crate::error::sqlstate(&e).as_deref() == Some("23505") => Err(TxError::Restart),
        Err(e) => Err(e.into()),
    }
}

/// `set_schedule_enabled`; a change recomputes `next_tick_ms` from now.
pub(crate) async fn set_enabled(tx: &mut Tx, id: ScheduleId, enabled: bool) -> Result<(), TxError> {
    let row = sqlx::query(
        "SELECT cron_expr, time_zone, enabled, next_tick_ms FROM zaamin.schedules WHERE schedule_id = $1 FOR UPDATE",
    )
    .bind(id.0)
    .fetch_optional(tx.conn())
    .await?
    .ok_or(ZaaminError::ScheduleNotFound)?;
    if row.try_get::<bool, _>("enabled")? == enabled {
        return Ok(());
    }
    let expr = CronExpr::parse(
        &row.try_get::<String, _>("cron_expr")?,
        &row.try_get::<String, _>("time_zone")?,
    );
    let now = store_now(tx).await?;
    let next = match expr {
        Ok(e) => e.next_after(now),
        // A schedule that cannot be read can still be switched off (its next tick stays); not on.
        Err(_) if !enabled => row.try_get("next_tick_ms")?,
        Err(e) => return Err(e.into()),
    };
    sqlx::query(
        "UPDATE zaamin.schedules SET enabled = $2, next_tick_ms = $3, updated_at_ms = $4 WHERE schedule_id = $1",
    )
    .bind(id.0)
    .bind(enabled)
    .bind(next)
    .bind(now)
    .execute(tx.conn())
    .await?;
    if enabled {
        tx.notify(None).await?;
    }
    Ok(())
}

/// `delete_schedule`.
pub(crate) async fn delete(tx: &mut Tx, id: ScheduleId) -> Result<(), TxError> {
    let n = sqlx::query("DELETE FROM zaamin.schedules WHERE schedule_id = $1")
        .bind(id.0)
        .execute(tx.conn())
        .await?
        .rows_affected();
    if n == 0 {
        return Err(ZaaminError::ScheduleNotFound.into());
    }
    Ok(())
}

/// `list_schedules`, ordered by name. A row that cannot be read is left out and logged.
pub(crate) async fn list(tx: &mut Tx) -> Result<Vec<ScheduleRecord>, TxError> {
    let sql = format!("SELECT {SCHEDULE_COLS} FROM zaamin.schedules ORDER BY name");
    let rows = sqlx::query(sqlx::AssertSqlSafe(sql))
        .fetch_all(tx.conn())
        .await?;
    let mut out = Vec::with_capacity(rows.len());
    for row in &rows {
        match rows::schedule_record(row) {
            Ok(rec) => out.push(rec),
            Err(e) => {
                let id = ScheduleId(row.try_get("schedule_id")?);
                zaamin_core::cron::log_unreadable(&id, &e.into_zaamin("list_schedules"));
            }
        }
    }
    Ok(out)
}

/// A due schedule that [`take_due`] locked.
pub(crate) struct Due {
    pub(crate) id: ScheduleId,
    pub(crate) next_tick_ms: Option<i64>,
    pub(crate) updated_at_ms: i64,
    /// The record with its parsed expression; an error when the row cannot be read. That is this schedule's problem
    /// only: the others go on (spec 01 §12).
    pub(crate) schedule: Result<(ScheduleRecord, CronExpr), TxError>,
}

fn readable(row: &PgRow) -> Result<(ScheduleRecord, CronExpr), TxError> {
    let rec = rows::schedule_record(row)?;
    let expr = CronExpr::parse(&rec.spec.cron_expr, &rec.spec.time_zone)?;
    Ok((rec, expr))
}

/// Locks and reads the oldest enabled schedule that is due by the store clock, whose workflow is in `names`, that no
/// other transaction holds, that is not in `seen` and that is not a row of `unreadable` unchanged since (its id and
/// `updated_at_ms`).
pub(crate) async fn take_due(
    tx: &mut Tx,
    names: &[String],
    seen: &[uuid::Uuid],
    unreadable: &[(uuid::Uuid, i64)],
) -> Result<Option<Due>, TxError> {
    let (ids, updated): (Vec<uuid::Uuid>, Vec<i64>) = unreadable.iter().copied().unzip();
    let sql = format!(
        "SELECT {SCHEDULE_COLS} FROM zaamin.schedules WHERE enabled AND next_tick_ms <= zaamin.now_ms() \
         AND workflow_name = ANY($1) AND schedule_id <> ALL($2) \
         AND (schedule_id, updated_at_ms) NOT IN (SELECT * FROM unnest($3::uuid[], $4::bigint[])) \
         ORDER BY next_tick_ms, schedule_id LIMIT 1 FOR UPDATE SKIP LOCKED"
    );
    let row = sqlx::query(sqlx::AssertSqlSafe(sql))
        .bind(names)
        .bind(seen)
        .bind(&ids)
        .bind(&updated)
        .fetch_optional(tx.conn())
        .await?;
    let Some(row) = row else {
        return Ok(None);
    };
    Ok(Some(Due {
        id: ScheduleId(row.try_get("schedule_id")?),
        next_tick_ms: row.try_get("next_tick_ms")?,
        updated_at_ms: row.try_get("updated_at_ms")?,
        schedule: readable(&row),
    }))
}

/// Up to `limit` due schedules, oldest tick first, that are left due because their workflow is not in `names`.
/// They never advance, so they always have the oldest ticks; a separate limit keeps them from crowding registered
/// schedules out of the batch.
pub(crate) async fn left_due(
    tx: &mut Tx,
    names: &[String],
    limit: u32,
) -> Result<Vec<(ScheduleId, i64)>, TxError> {
    let rows: Vec<(uuid::Uuid, i64)> = sqlx::query_as(
        "SELECT schedule_id, next_tick_ms FROM zaamin.schedules WHERE enabled \
         AND next_tick_ms <= zaamin.now_ms() AND workflow_name <> ALL($2) \
         ORDER BY next_tick_ms, schedule_id LIMIT $1",
    )
    .bind(i64::from(limit))
    .bind(names)
    .fetch_all(tx.conn())
    .await?;
    Ok(rows
        .into_iter()
        .map(|(id, next)| (ScheduleId(id), next))
        .collect())
}

/// Whether run `run_id` is the run of tick (`id`, `tick`).
async fn is_tick_run(
    tx: &mut Tx,
    run_id: RunId,
    id: ScheduleId,
    tick: i64,
) -> Result<bool, TxError> {
    Ok(sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM zaamin.runs WHERE run_id = $1 AND schedule_id = $2 \
         AND scheduled_for_ms = $3)",
    )
    .bind(run_id.0)
    .bind(id.0)
    .bind(tick)
    .fetch_one(tx.conn())
    .await?)
}

/// One materialization transaction for the locked schedule `rec` (G9). `ids` supplies the run id of each fired tick.
/// `IdempotencyConflict` names a run that has the key of a tick to fire without being that tick's run; the
/// transaction must be rolled back.
pub(crate) async fn materialize(
    tx: &mut Tx,
    rec: &ScheduleRecord,
    expr: &CronExpr,
    current: &[WorkflowKey],
    ids: &dyn IdGen,
) -> Result<TickReport, TxError> {
    let id = rec.schedule_id;
    let spec = &rec.spec;
    // `take_due` selected on both.
    let corrupt = |what| ZaaminError::Corrupt { what };
    let next_tick = rec.next_tick_ms.ok_or(corrupt("schedule_due"))?;
    let cur = current
        .iter()
        .find(|k| k.name == spec.workflow_name)
        .ok_or(corrupt("schedule_workflow"))?;
    let version = spec.workflow_version.unwrap_or(cur.version);
    let now = store_now(tx).await?;
    let plan = plan_ticks(
        expr,
        next_tick,
        now,
        spec.misfire_policy,
        spec.misfire_grace_ms,
        spec.max_catchup,
    );
    let mut fired = Vec::with_capacity(plan.fire.len());
    for &tick in &plan.fire {
        let req = EnqueueRequest {
            workflow: WorkflowKey {
                name: spec.workflow_name.clone(),
                version,
            },
            input: spec.input.clone(),
            run_id: None,
            idempotency_key: Some(tick_idempotency_key(&id, tick)),
            priority: spec.priority,
            not_before_ms: None,
            labels: spec.labels.clone(),
            parent: None,
            schedule: Some(ScheduledTick {
                schedule_id: id,
                tick_ms: tick,
            }),
        };
        let (run_id, created) = match enqueue_in_tx(tx, &req, RunId(ids.new_uuid()), true).await {
            Ok(EnqueueOutcome::Created(run_id)) => (run_id, true),
            // The key decides, not the input: an upsert may have changed it since that run was created.
            Ok(EnqueueOutcome::Existing { run_id, .. })
            | Err(TxError::Zaamin(ZaaminError::IdempotencyConflict { existing: run_id })) => {
                if !is_tick_run(tx, run_id, id, tick).await? {
                    return Err(ZaaminError::IdempotencyConflict { existing: run_id }.into());
                }
                (run_id, false)
            }
            Err(e) => return Err(e),
        };
        let tick_run = FiredTick {
            tick_ms: tick,
            run_id,
            created,
        };
        fired.push(tick_run);
    }
    let latest_fired = plan.latest_fired();
    let skipped = i64::try_from(plan.skipped).unwrap_or(i64::MAX);
    sqlx::query(
        "UPDATE zaamin.schedules SET next_tick_ms = $2, last_tick_ms = COALESCE($3, last_tick_ms), \
         skipped_ticks = skipped_ticks + $4, updated_at_ms = $5 WHERE schedule_id = $1",
    )
    .bind(id.0)
    .bind(plan.next_tick_ms)
    .bind(latest_fired)
    .bind(skipped)
    .bind(now)
    .execute(tx.conn())
    .await?;
    Ok(TickReport {
        schedule_id: id,
        fired,
        skipped: plan.skipped,
        next_tick_ms: plan.next_tick_ms,
        saturated: plan.saturated,
        left_due: false,
        blocked_by: None,
    })
}
