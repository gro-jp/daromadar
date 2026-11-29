//! Cron schedules (spec 01 §12): upsert by name, enable/disable, delete, and tick materialization.

use sqlx::Row;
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
    let now = store_now(tx).await?;
    let existing = sqlx::query(
        "SELECT schedule_id, cron_expr, time_zone, enabled, next_tick_ms FROM zaamin.schedules \
         WHERE name = $1 FOR UPDATE",
    )
    .bind(&spec.name)
    .fetch_optional(tx.conn())
    .await?;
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
        Ok(Some(_)) => Ok(id),
        Ok(None) => Err(TxError::Restart),
        // A concurrent upsert inserted the same name first: run again, which takes the update path.
        Err(e) if crate::error::sqlstate(&e).as_deref() == Some("23505") => Err(TxError::Restart),
        Err(e) => Err(e.into()),
    }
}

/// `set_schedule_enabled`; a change recomputes `next_tick_ms` from now.
pub(crate) async fn set_enabled(tx: &mut Tx, id: ScheduleId, enabled: bool) -> Result<(), TxError> {
    let row = sqlx::query(
        "SELECT cron_expr, time_zone, enabled FROM zaamin.schedules WHERE schedule_id = $1 FOR UPDATE",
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
    )?;
    let now = store_now(tx).await?;
    sqlx::query(
        "UPDATE zaamin.schedules SET enabled = $2, next_tick_ms = $3, updated_at_ms = $4 WHERE schedule_id = $1",
    )
    .bind(id.0)
    .bind(enabled)
    .bind(expr.next_after(now))
    .bind(now)
    .execute(tx.conn())
    .await?;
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

/// `list_schedules`, ordered by name.
pub(crate) async fn list(tx: &mut Tx) -> Result<Vec<ScheduleRecord>, TxError> {
    let sql = format!("SELECT {SCHEDULE_COLS} FROM zaamin.schedules ORDER BY name");
    let rows = sqlx::query(sqlx::AssertSqlSafe(sql))
        .fetch_all(tx.conn())
        .await?;
    rows.iter().map(rows::schedule_record).collect()
}

/// Enabled schedules due by the store clock, oldest tick first, at most `limit` of each kind: ids of those whose
/// workflow is in `names` (candidates; each is re-checked under its row lock), and reports for those left due
/// because their workflow is not registered. Left-due schedules never advance, so they always have the oldest
/// ticks; a separate limit keeps them from crowding registered schedules out of the batch.
pub(crate) async fn due_candidates(
    tx: &mut Tx,
    names: &[String],
    limit: u32,
) -> Result<(Vec<ScheduleId>, Vec<TickReport>), TxError> {
    let ids: Vec<uuid::Uuid> = sqlx::query_scalar(
        "SELECT schedule_id FROM zaamin.schedules WHERE enabled AND next_tick_ms <= zaamin.now_ms() \
         AND workflow_name = ANY($2) ORDER BY next_tick_ms LIMIT $1",
    )
    .bind(i64::from(limit))
    .bind(names)
    .fetch_all(tx.conn())
    .await?;
    let left: Vec<(uuid::Uuid, i64)> = sqlx::query_as(
        "SELECT schedule_id, next_tick_ms FROM zaamin.schedules WHERE enabled \
         AND next_tick_ms <= zaamin.now_ms() AND workflow_name <> ALL($2) ORDER BY next_tick_ms LIMIT $1",
    )
    .bind(i64::from(limit))
    .bind(names)
    .fetch_all(tx.conn())
    .await?;
    let left = left
        .into_iter()
        .map(|(id, next)| {
            let schedule_id = ScheduleId(id);
            tracing::info!(schedule_id = %schedule_id, "zaamin schedule left due: workflow not registered");
            TickReport {
                schedule_id,
                fired: Vec::new(),
                skipped: 0,
                next_tick_ms: Some(next),
                saturated: false,
                left_due: true,
            }
        })
        .collect();
    Ok((ids.into_iter().map(ScheduleId).collect(), left))
}

/// One materialization transaction for schedule `id` (G9). `None` when the schedule is no longer due or another
/// materializer holds it. `ids` supplies the run id of each fired tick.
pub(crate) async fn materialize_one(
    tx: &mut Tx,
    id: ScheduleId,
    current: &[WorkflowKey],
    ids: &dyn IdGen,
) -> Result<Option<TickReport>, TxError> {
    let sql = format!(
        "SELECT {SCHEDULE_COLS} FROM zaamin.schedules WHERE schedule_id = $1 AND enabled \
         AND next_tick_ms <= zaamin.now_ms() FOR UPDATE SKIP LOCKED"
    );
    let Some(row) = sqlx::query(sqlx::AssertSqlSafe(sql))
        .bind(id.0)
        .fetch_optional(tx.conn())
        .await?
    else {
        return Ok(None);
    };
    let rec = rows::schedule_record(&row)?;
    let spec = &rec.spec;
    let Some(next_tick) = rec.next_tick_ms else {
        return Ok(None);
    };
    // `None` only when a concurrent upsert moved the schedule to an unregistered workflow after the candidate
    // query; the next pass reports it as left due.
    let Some(cur) = current.iter().find(|k| k.name == spec.workflow_name) else {
        return Ok(None);
    };
    let version = spec.workflow_version.unwrap_or(cur.version);
    let expr = CronExpr::parse(&spec.cron_expr, &spec.time_zone)?;
    let now = store_now(tx).await?;
    let plan = plan_ticks(
        &expr,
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
        let tick_run = match enqueue_in_tx(tx, &req, RunId(ids.new_uuid()), true).await {
            Ok(EnqueueOutcome::Created(run_id)) => FiredTick {
                tick_ms: tick,
                run_id,
                created: true,
            },
            Ok(EnqueueOutcome::Existing { run_id, .. })
            | Err(TxError::Zaamin(ZaaminError::IdempotencyConflict { existing: run_id })) => {
                FiredTick {
                    tick_ms: tick,
                    run_id,
                    created: false,
                }
            }
            Err(e) => return Err(e),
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
    Ok(Some(TickReport {
        schedule_id: id,
        fired,
        skipped: plan.skipped,
        next_tick_ms: plan.next_tick_ms,
        saturated: plan.saturated,
        left_due: false,
    }))
}
