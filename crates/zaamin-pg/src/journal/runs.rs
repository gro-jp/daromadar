//! Run rows: enqueue (spec 01 §10.9), claim and lease (§10.3), requeue, block, inspection.

use std::collections::BTreeSet;

use sqlx::Row;
use zaamin_core::state::{
    EnqueueDecision, ExistingRun, RunEvent, RunState, decide_enqueue_identity, run_transition,
};
use zaamin_core::{
    BlockReason, ClaimedRun, EnqueueOutcome, EnqueueRequest, EntryKind, JournalEntry, LeaseToken,
    NewEntry, RenewOutcome, RunFilter, RunId, RunRecord, RunStatus, ScheduleId, ScheduledTick,
    WorkerId, WorkflowKey, ZaaminError, limits, run_input_digest,
};

use super::common::{
    EntryExtra, RowLock, check_fence, fence, fence_and_locals, fence_shared, insert_entry,
    lock_runs, read_fence_row, store_now,
};
use super::promises::expect_kind;
use crate::error::TxError;
use crate::rows::{self, ENTRY_COLS, RUN_COLS, from_i32, key_arrays, to_i32};
use crate::tx::Tx;

/// Checks the external limits of an enqueue request (spec 01 §3, §8): names, the input size against
/// `payload_max`, and no U+0000 in the input or the labels.
pub(crate) fn validate_request(req: &EnqueueRequest, payload_max: u32) -> Result<(), ZaaminError> {
    req.workflow.validate()?;
    if let Some(id) = &req.run_id {
        id.validate()?;
    }
    if let Some(k) = &req.idempotency_key {
        limits::validate_idempotency_key(k)?;
    }
    limits::check_payload("input", &req.input, payload_max)?;
    limits::check_storable("labels", &req.labels)
}

/// The insert-or-identify statements of spec 01 §10.9 inside an open transaction. `run_id` is the caller's id
/// (`generated = false`) or a fresh one from the store's `IdGen` (`generated = true`, then only the key is
/// compared). Returns `Created` (with a hint), `Existing`, or `IdempotencyConflict`.
pub(crate) async fn enqueue_in_tx(
    tx: &mut Tx,
    req: &EnqueueRequest,
    run_id: RunId,
    generated: bool,
) -> Result<EnqueueOutcome, TxError> {
    let digest = run_input_digest(&req.workflow.name, &req.input);
    let parent = req.parent.as_ref();
    let inserted: Option<uuid::Uuid> = sqlx::query_scalar(
        "INSERT INTO zaamin.runs (run_id, workflow_name, workflow_version, status, priority, idempotency_key, \
         input, input_digest, labels, parent_run_id, parent_promise, cancel_with_parent, schedule_id, \
         scheduled_for_ms, next_wake_at_ms, created_at_ms, updated_at_ms) \
         SELECT $1, $2, $3, 'queued', $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, \
                GREATEST(n.ms, COALESCE($14, n.ms)), n.ms, n.ms \
         FROM (SELECT zaamin.now_ms() AS ms) n \
         ON CONFLICT DO NOTHING RETURNING run_id",
    )
    .bind(run_id.0)
    .bind(&req.workflow.name)
    .bind(to_i32("workflow_version", req.workflow.version)?)
    .bind(req.priority)
    .bind(&req.idempotency_key)
    .bind(&req.input)
    .bind(digest.to_vec())
    .bind(&req.labels)
    .bind(parent.map(|p| p.parent_run_id.0))
    .bind(parent.map(|p| p.promise_name.as_str()))
    .bind(parent.is_none_or(|p| p.cancel_with_parent))
    .bind(req.schedule.map(|s| s.schedule_id.0))
    .bind(req.schedule.map(|s| s.tick_ms))
    .bind(req.not_before_ms)
    .fetch_optional(tx.conn())
    .await?;
    if inserted.is_some() {
        tx.notify(Some(run_id)).await?;
        return Ok(EnqueueOutcome::Created(run_id));
    }
    let found = sqlx::query(
        "SELECT run_id, workflow_name, input_digest, idempotency_key, status FROM zaamin.runs \
         WHERE run_id = $1 OR idempotency_key = $2",
    )
    .bind(run_id.0)
    .bind(&req.idempotency_key)
    .fetch_all(tx.conn())
    .await?;
    let mut existing = Vec::with_capacity(found.len());
    for r in &found {
        existing.push(ExistingRun {
            run_id: RunId(r.try_get("run_id")?),
            workflow_name: r.try_get("workflow_name")?,
            input_digest: rows::digest32(
                "input_digest",
                &r.try_get::<Vec<u8>, _>("input_digest")?,
            )?,
            idempotency_key: r.try_get("idempotency_key")?,
            status: RunStatus::parse(&r.try_get::<String, _>("status")?)?,
        });
    }
    let by_id = existing.iter().find(|e| !generated && e.run_id == run_id);
    let by_key = existing
        .iter()
        .find(|e| req.idempotency_key.is_some() && e.idempotency_key == req.idempotency_key);
    let req_id = (!generated).then_some(run_id);
    match decide_enqueue_identity(
        req_id,
        req.idempotency_key.as_deref(),
        &req.workflow.name,
        &digest,
        by_id,
        by_key,
    ) {
        // The conflicting row was deleted (retention) or the generated id collided: run again.
        EnqueueDecision::Insert => Err(TxError::Restart),
        EnqueueDecision::Existing { run_id, status } => {
            Ok(EnqueueOutcome::Existing { run_id, status })
        }
        EnqueueDecision::Conflict { existing } => {
            Err(ZaaminError::IdempotencyConflict { existing }.into())
        }
    }
}

/// Fenced `enqueue_child`: the `child` entry and the child run in one transaction.
pub(crate) async fn enqueue_child(
    tx: &mut Tx,
    lease: &LeaseToken,
    locals: &[NewEntry],
    entry: &NewEntry,
    req: &EnqueueRequest,
    child_id: RunId,
    generated: bool,
) -> Result<RunId, TxError> {
    expect_kind(entry, EntryKind::Child)?;
    let f = fence_and_locals(tx, lease, locals).await?;
    insert_entry(
        tx,
        lease.run_id,
        lease.epoch,
        f.now,
        entry,
        &EntryExtra::default(),
    )
    .await?;
    Ok(enqueue_in_tx(tx, req, child_id, generated).await?.run_id())
}

/// `get_run`.
pub(crate) async fn get_run(tx: &mut Tx, run: RunId) -> Result<Option<RunRecord>, TxError> {
    let sql = format!("SELECT {RUN_COLS} FROM zaamin.runs WHERE run_id = $1");
    let row = sqlx::query(sqlx::AssertSqlSafe(sql))
        .bind(run.0)
        .fetch_optional(tx.conn())
        .await?;
    row.as_ref().map(rows::run_record).transpose()
}

/// `list_runs`, ordered by `(created_at_ms, run_id)`.
pub(crate) async fn list_runs(tx: &mut Tx, filter: &RunFilter) -> Result<Vec<RunRecord>, TxError> {
    let statuses: Vec<&str> = filter.statuses.iter().map(RunStatus::as_str).collect();
    let sql = format!(
        "SELECT {RUN_COLS} FROM zaamin.runs \
         WHERE (cardinality($1::text[]) = 0 OR status = ANY($1)) \
           AND ($2::text IS NULL OR workflow_name = $2) \
           AND ($3::uuid IS NULL OR parent_run_id = $3) \
           AND ($4::uuid IS NULL OR schedule_id = $4) \
         ORDER BY created_at_ms, run_id LIMIT $5"
    );
    let rows = sqlx::query(sqlx::AssertSqlSafe(sql))
        .bind(&statuses)
        .bind(&filter.workflow_name)
        .bind(filter.parent_run_id.map(|r| r.0))
        .bind(filter.schedule_id.map(|s: ScheduleId| s.0))
        .bind(filter.limit.map(i64::from))
        .fetch_all(tx.conn())
        .await?;
    rows.iter().map(rows::run_record).collect()
}

/// The journal of `run` ordered by `seq`.
pub(crate) async fn journal(tx: &mut Tx, run: RunId) -> Result<Vec<JournalEntry>, TxError> {
    let sql = format!("SELECT {ENTRY_COLS} FROM zaamin.steps WHERE run_id = $1 ORDER BY seq");
    let rows = sqlx::query(sqlx::AssertSqlSafe(sql))
        .bind(run.0)
        .fetch_all(tx.conn())
        .await?;
    rows.iter().map(rows::journal_entry).collect()
}

/// Fenced `load_journal`.
pub(crate) async fn load_journal(
    tx: &mut Tx,
    lease: &LeaseToken,
) -> Result<Vec<JournalEntry>, TxError> {
    fence_shared(tx, lease).await?;
    journal(tx, lease.run_id).await
}

/// `requeue_blocked`: operator requeue of a `nondeterministic` or `version_missing` run.
pub(crate) async fn requeue_blocked(tx: &mut Tx, run: RunId) -> Result<(), TxError> {
    let locked = lock_runs(tx, &BTreeSet::from([run])).await?;
    let Some((_, status)) = locked.first() else {
        return Err(ZaaminError::RunNotFound { run_id: run }.into());
    };
    run_transition(&RunState::new(*status), &RunEvent::Requeue)?;
    let now = store_now(tx).await?;
    sqlx::query(
        "UPDATE zaamin.runs SET status = 'queued', next_wake_at_ms = $2, block_detail = NULL, updated_at_ms = $2 \
         WHERE run_id = $1",
    )
    .bind(run.0)
    .bind(now)
    .execute(tx.conn())
    .await?;
    tx.notify(Some(run)).await?;
    Ok(())
}

/// `requeue_version_missing` (spec 01 §10.7).
pub(crate) async fn requeue_version_missing(
    tx: &mut Tx,
    registered: &[WorkflowKey],
) -> Result<u64, TxError> {
    let (names, versions) = key_arrays(registered)?;
    let ids: Vec<uuid::Uuid> = sqlx::query_scalar(
        "UPDATE zaamin.runs SET status = 'queued', next_wake_at_ms = zaamin.now_ms(), block_detail = NULL, \
         updated_at_ms = zaamin.now_ms() \
         WHERE status = 'version_missing' \
           AND (workflow_name, workflow_version) IN (SELECT * FROM unnest($1::text[], $2::int[])) \
         RETURNING run_id",
    )
    .bind(&names)
    .bind(&versions)
    .fetch_all(tx.conn())
    .await?;
    for id in &ids {
        tx.notify(Some(RunId(*id))).await?;
    }
    Ok(ids.len() as u64)
}

/// Fenced `block`: `nondeterministic` with `block_detail`; locks are kept.
pub(crate) async fn block(
    tx: &mut Tx,
    lease: &LeaseToken,
    reason: &BlockReason,
) -> Result<(), TxError> {
    let f = fence(tx, lease).await?;
    let detail = rows::to_json("block_detail", reason)?;
    sqlx::query(
        "UPDATE zaamin.runs SET status = 'nondeterministic', block_detail = $2, wait_kind = NULL, wait_ref = NULL, \
         next_wake_at_ms = NULL, lease_worker_id = NULL, lease_expires_at_ms = NULL, updated_at_ms = $3 \
         WHERE run_id = $1",
    )
    .bind(lease.run_id.0)
    .bind(detail)
    .bind(f.now)
    .execute(tx.conn())
    .await?;
    Ok(())
}

/// `claim` (spec 01 §10.3), with the extra `ClaimedRun` columns; results in claim order.
pub(crate) async fn claim(
    tx: &mut Tx,
    worker: &WorkerId,
    registered: &[WorkflowKey],
    max: u32,
    lease_ms: i64,
) -> Result<Vec<ClaimedRun>, TxError> {
    let (names, versions) = key_arrays(registered)?;
    let rows = sqlx::query(
        "WITH now AS (SELECT zaamin.now_ms() AS ms), \
         due AS ( \
           SELECT r.run_id, r.next_wake_at_ms AS due_at \
           FROM zaamin.runs r, now \
           WHERE r.next_wake_at_ms IS NOT NULL \
             AND r.next_wake_at_ms <= now.ms \
             AND r.status IN ('queued','waiting','running') \
             AND (r.workflow_name, r.workflow_version) IN (SELECT * FROM unnest($1::text[], $2::int[])) \
           ORDER BY r.priority DESC, r.next_wake_at_ms ASC, r.run_id ASC \
           LIMIT $3 \
           FOR UPDATE OF r SKIP LOCKED \
         ) \
         UPDATE zaamin.runs r \
         SET status              = 'running', \
             reclaim_count       = r.reclaim_count + CASE WHEN r.status = 'running' THEN 1 ELSE 0 END, \
             claim_count         = r.claim_count + 1, \
             lease_epoch         = r.lease_epoch + 1, \
             lease_worker_id     = $4, \
             lease_expires_at_ms = now.ms + $5, \
             next_wake_at_ms     = now.ms + $5, \
             wait_kind           = NULL, \
             wait_ref            = NULL, \
             started_at_ms       = COALESCE(r.started_at_ms, now.ms), \
             updated_at_ms       = now.ms \
         FROM due, now \
         WHERE r.run_id = due.run_id \
         RETURNING r.run_id, r.workflow_name, r.workflow_version, r.input, r.lease_epoch, \
                   r.lease_expires_at_ms, r.reclaim_count, (r.cancel_requested_at_ms IS NOT NULL) AS cancel_requested, \
                   now.ms AS db_now_ms, r.claim_count, r.labels, r.schedule_id, r.scheduled_for_ms, \
                   r.priority, due.due_at",
    )
    .bind(&names)
    .bind(&versions)
    .bind(i64::from(max))
    .bind(worker.as_str())
    .bind(lease_ms)
    .fetch_all(tx.conn())
    .await?;
    let mut out = Vec::with_capacity(rows.len());
    for r in &rows {
        let run_id = RunId(r.try_get("run_id")?);
        let schedule = match (
            r.try_get::<Option<uuid::Uuid>, _>("schedule_id")?,
            r.try_get::<Option<i64>, _>("scheduled_for_ms")?,
        ) {
            (Some(s), Some(t)) => Some(ScheduledTick {
                schedule_id: ScheduleId(s),
                tick_ms: t,
            }),
            _ => None,
        };
        let priority: i16 = r.try_get("priority")?;
        let due_at: i64 = r.try_get("due_at")?;
        out.push((
            (std::cmp::Reverse(priority), due_at, run_id),
            ClaimedRun {
                lease: LeaseToken {
                    run_id,
                    worker_id: worker.clone(),
                    epoch: r.try_get("lease_epoch")?,
                },
                workflow: WorkflowKey {
                    name: r.try_get("workflow_name")?,
                    version: from_i32("workflow_version", r.try_get("workflow_version")?)?,
                },
                input: r.try_get("input")?,
                lease_expires_at_ms: r.try_get("lease_expires_at_ms")?,
                db_now_ms: r.try_get("db_now_ms")?,
                reclaim_count: from_i32("reclaim_count", r.try_get("reclaim_count")?)?,
                cancel_requested: r.try_get("cancel_requested")?,
                claim_count: from_i32("claim_count", r.try_get("claim_count")?)?,
                labels: r.try_get("labels")?,
                schedule,
            },
        ));
    }
    out.sort_by_key(|(k, _)| *k);
    Ok(out.into_iter().map(|(_, c)| c).collect())
}

/// The `LeaseLost` reason of a lease whose single-statement write matched no row.
async fn lost_reason(tx: &mut Tx, lease: &LeaseToken) -> Result<ZaaminError, TxError> {
    let (row, _, now) = read_fence_row(tx, lease.run_id, RowLock::None).await?;
    let reason = check_fence(row.as_ref(), lease, now)
        .err()
        .unwrap_or(zaamin_core::LeaseLostReason::Expired);
    Ok(ZaaminError::LeaseLost { reason })
}

/// Fenced `renew` (one statement; a miss reads the row for the reason).
pub(crate) async fn renew(
    tx: &mut Tx,
    lease: &LeaseToken,
    lease_ms: i64,
) -> Result<RenewOutcome, TxError> {
    let row = sqlx::query(
        "WITH n AS (SELECT zaamin.now_ms() AS ms) \
         UPDATE zaamin.runs SET lease_expires_at_ms = n.ms + $4, next_wake_at_ms = n.ms + $4, updated_at_ms = n.ms \
         FROM n \
         WHERE run_id = $1 AND status = 'running' AND lease_epoch = $2 AND lease_worker_id = $3 \
           AND lease_expires_at_ms > n.ms \
         RETURNING lease_expires_at_ms, (cancel_requested_at_ms IS NOT NULL) AS cancel_requested",
    )
    .bind(lease.run_id.0)
    .bind(lease.epoch)
    .bind(lease.worker_id.as_str())
    .bind(lease_ms)
    .fetch_optional(tx.conn())
    .await?;
    match row {
        Some(r) => Ok(RenewOutcome {
            lease_expires_at_ms: r.try_get("lease_expires_at_ms")?,
            cancel_requested: r.try_get("cancel_requested")?,
        }),
        None => Err(lost_reason(tx, lease).await?.into()),
    }
}

/// Fenced `release_lease` (graceful shutdown): `queued`, claimable now.
pub(crate) async fn release_lease(tx: &mut Tx, lease: &LeaseToken) -> Result<(), TxError> {
    let f = fence(tx, lease).await?;
    sqlx::query(
        "UPDATE zaamin.runs SET status = 'queued', lease_worker_id = NULL, lease_expires_at_ms = NULL, \
         next_wake_at_ms = $2, updated_at_ms = $2 WHERE run_id = $1",
    )
    .bind(lease.run_id.0)
    .bind(f.now)
    .execute(tx.conn())
    .await?;
    tx.notify(Some(lease.run_id)).await?;
    Ok(())
}

/// `expire_worker_leases` (spec 01 §9.5): expiry and due time set to now, epoch unchanged.
pub(crate) async fn expire_worker_leases(
    tx: &mut Tx,
    workers: &[WorkerId],
) -> Result<u64, TxError> {
    let ids: Vec<&str> = workers.iter().map(WorkerId::as_str).collect();
    let runs: Vec<uuid::Uuid> = sqlx::query_scalar(
        "UPDATE zaamin.runs SET lease_expires_at_ms = zaamin.now_ms(), next_wake_at_ms = zaamin.now_ms(), \
         updated_at_ms = zaamin.now_ms() WHERE status = 'running' AND lease_worker_id = ANY($1) RETURNING run_id",
    )
    .bind(&ids)
    .fetch_all(tx.conn())
    .await?;
    for r in &runs {
        tx.notify(Some(RunId(*r))).await?;
    }
    Ok(runs.len() as u64)
}
