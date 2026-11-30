//! Maintenance statements: version sweep, retention, due times, workers (spec 01 §9.4, §9.5, §10.7).

use zaamin_core::{RunId, WorkerId, WorkerInfo, WorkflowKey};

use crate::error::TxError;
use crate::rows::{key_arrays, to_json};
use crate::tx::Tx;

/// `mark_version_missing` (spec 01 §9.4, §10.7): due runs without a cancel request whose key neither
/// `registered` nor a live worker row (not stopped, `last_seen_at_ms > now − ttl`) lists.
pub(crate) async fn mark_version_missing(
    tx: &mut Tx,
    registered: &[WorkflowKey],
    worker_ttl_ms: i64,
    limit: u32,
) -> Result<u64, TxError> {
    let (names, versions) = key_arrays(registered)?;
    let n = sqlx::query(
        "WITH n AS (SELECT zaamin.now_ms() AS ms), \
         served AS ( \
           SELECT k.name, k.version FROM unnest($1::text[], $2::int[]) AS k(name, version) \
           UNION \
           SELECT e->>'name', (e->>'version')::int \
           FROM zaamin.workers w, n, jsonb_array_elements(w.registered) AS e \
           WHERE w.stopped_at_ms IS NULL AND w.last_seen_at_ms::numeric > n.ms::numeric - $3::numeric \
         ) \
         UPDATE zaamin.runs SET status = 'version_missing', next_wake_at_ms = NULL, wait_kind = NULL, \
         wait_ref = NULL, lease_worker_id = NULL, lease_expires_at_ms = NULL, \
         block_detail = jsonb_build_object('reason', 'version_missing'), updated_at_ms = n.ms \
         FROM n \
         WHERE run_id IN ( \
           SELECT r.run_id FROM zaamin.runs r, n \
           WHERE r.next_wake_at_ms <= n.ms AND r.status IN ('queued','waiting','running') \
             AND r.cancel_requested_at_ms IS NULL \
             AND NOT EXISTS (SELECT 1 FROM served s \
                             WHERE s.name = r.workflow_name AND s.version = r.workflow_version) \
           ORDER BY r.next_wake_at_ms LIMIT $4 FOR UPDATE OF r SKIP LOCKED)",
    )
    .bind(&names)
    .bind(&versions)
    .bind(worker_ttl_ms)
    .bind(i64::from(limit))
    .execute(tx.conn())
    .await?
    .rows_affected();
    Ok(n)
}

/// Candidates of the deadline sweep: pending promises past their deadline, oldest first.
pub(crate) async fn expired_promises(
    tx: &mut Tx,
    limit: u32,
) -> Result<Vec<(RunId, String)>, TxError> {
    let rows: Vec<(uuid::Uuid, String)> = sqlx::query_as(
        "SELECT run_id, name FROM zaamin.promises WHERE state = 'pending' AND deadline_at_ms <= zaamin.now_ms() \
         ORDER BY deadline_at_ms LIMIT $1",
    )
    .bind(i64::from(limit))
    .fetch_all(tx.conn())
    .await?;
    Ok(rows.into_iter().map(|(r, n)| (RunId(r), n)).collect())
}

/// `next_due_at`: the smallest due time after `after_ms`, of runs (`next_wake_at_ms`) and enabled schedules
/// (`next_tick_ms`).
pub(crate) async fn next_due_at(
    tx: &mut Tx,
    after_ms: Option<i64>,
) -> Result<Option<i64>, TxError> {
    Ok(sqlx::query_scalar(
        "SELECT LEAST( \
           (SELECT min(next_wake_at_ms) FROM zaamin.runs \
             WHERE next_wake_at_ms IS NOT NULL AND ($1::bigint IS NULL OR next_wake_at_ms > $1)), \
           (SELECT min(next_tick_ms) FROM zaamin.schedules \
             WHERE enabled AND next_tick_ms IS NOT NULL AND ($1::bigint IS NULL OR next_tick_ms > $1)))",
    )
    .bind(after_ms)
    .fetch_one(tx.conn())
    .await?)
}

/// `delete_terminal_before` (retention; steps, promises and waiters cascade, children are detached).
pub(crate) async fn delete_terminal_before(
    tx: &mut Tx,
    cutoff_ms: i64,
    limit: u32,
) -> Result<u64, TxError> {
    Ok(sqlx::query(
        "DELETE FROM zaamin.runs WHERE run_id IN ( \
           SELECT run_id FROM zaamin.runs WHERE status IN ('completed','failed','cancelled') \
             AND finished_at_ms < $1 ORDER BY finished_at_ms LIMIT $2)",
    )
    .bind(cutoff_ms)
    .bind(i64::from(limit))
    .execute(tx.conn())
    .await?
    .rows_affected())
}

/// `heartbeat_worker`: upsert, `last_seen_at_ms = now`, `stopped_at_ms` cleared.
pub(crate) async fn heartbeat(tx: &mut Tx, info: &WorkerInfo) -> Result<(), TxError> {
    info.worker_id.validate()?;
    zaamin_core::validate_keys(&info.registered)?;
    let registered = to_json("registered", &info.registered)?;
    let pid = i32::try_from(info.pid)
        .map_err(|_| zaamin_core::ZaaminError::InvalidName { what: "pid" })?;
    sqlx::query(
        "INSERT INTO zaamin.workers (worker_id, host, pid, registered, started_at_ms, last_seen_at_ms) \
         VALUES ($1, $2, $3, $4, zaamin.now_ms(), zaamin.now_ms()) \
         ON CONFLICT (worker_id) DO UPDATE SET host = EXCLUDED.host, pid = EXCLUDED.pid, \
         registered = EXCLUDED.registered, last_seen_at_ms = EXCLUDED.last_seen_at_ms, stopped_at_ms = NULL",
    )
    .bind(info.worker_id.as_str())
    .bind(&info.host)
    .bind(pid)
    .bind(registered)
    .execute(tx.conn())
    .await?;
    Ok(())
}

/// `stop_worker`: `stopped_at_ms = now` (a missing row is not an error).
pub(crate) async fn stop_worker(tx: &mut Tx, worker: &WorkerId) -> Result<(), TxError> {
    sqlx::query("UPDATE zaamin.workers SET stopped_at_ms = zaamin.now_ms() WHERE worker_id = $1")
        .bind(worker.as_str())
        .execute(tx.conn())
        .await?;
    Ok(())
}
