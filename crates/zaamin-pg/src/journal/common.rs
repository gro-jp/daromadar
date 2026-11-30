//! Statements shared by the fenced writes (spec 01 §10.4): the fence, local entries, entry writes, parking, and
//! the canonical lock order of spec 01 §10.2 (advisory locks on keys, then run rows by `run_id`).

use std::collections::BTreeSet;

use sqlx::Row;
use zaamin_core::{
    EntryState, JournalEntry, LeaseLostReason, LeaseToken, NewEntry, RunId, RunStatus, StepFailure,
    WaitKind, ZaaminError,
};

use crate::error::TxError;
use crate::rows::{self, ENTRY_COLS, to_i32};
use crate::tx::Tx;

/// What the fence read under the run row lock.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Fenced {
    /// `zaamin.now_ms()` at the fence; every later statement of the transaction uses this value.
    pub(crate) now: i64,
    /// `cancel_requested_at_ms IS NOT NULL`.
    pub(crate) cancel_requested: bool,
}

/// The run columns the fence compares.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct FenceRow {
    pub(crate) status: String,
    pub(crate) epoch: i64,
    pub(crate) incarnation: i64,
    pub(crate) worker: Option<String>,
    pub(crate) expires_at_ms: Option<i64>,
}

/// The fence rule of spec 01 §8: `running`, same epoch, incarnation and worker, lease not expired by the store
/// clock.
pub(crate) fn check_fence(
    row: Option<&FenceRow>,
    lease: &LeaseToken,
    now_ms: i64,
) -> Result<(), LeaseLostReason> {
    let Some(r) = row else {
        return Err(LeaseLostReason::NotRunning);
    };
    if r.status != RunStatus::Running.as_str() {
        return Err(LeaseLostReason::NotRunning);
    }
    if r.epoch != lease.epoch
        || r.incarnation != lease.incarnation
        || r.worker.as_deref() != Some(lease.worker_id.as_str())
    {
        return Err(LeaseLostReason::EpochMismatch);
    }
    if r.expires_at_ms.is_none_or(|e| e <= now_ms) {
        return Err(LeaseLostReason::Expired);
    }
    Ok(())
}

/// Row lock taken by the fence read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RowLock {
    /// `FOR SHARE` (fenced reads).
    Share,
    /// `FOR UPDATE` (fenced writes).
    Update,
}

macro_rules! fence_sql {
    ($suffix:literal) => {
        concat!(
            "SELECT status, lease_epoch, incarnation, lease_worker_id, lease_expires_at_ms, ",
            "(cancel_requested_at_ms IS NOT NULL) AS cancel_requested ",
            "FROM zaamin.runs WHERE run_id = $1",
            $suffix
        )
    };
}

/// Locks the run row and reads its fence columns, then reads the store clock in a later statement: (row, cancel
/// requested, now).
///
/// The clock is never read in the locking statement. PostgreSQL evaluates a statement's expressions before it
/// waits for a row lock and does not evaluate them again when the holder released the row unchanged, so a clock
/// read there could predate a wait across the lease expiry and accept a dead lease (codex M1 review Part 1 #1).
async fn read_fence_row(
    tx: &mut Tx,
    run: RunId,
    lock: RowLock,
) -> Result<(Option<FenceRow>, bool, i64), TxError> {
    let sql = match lock {
        RowLock::Share => fence_sql!(" FOR SHARE"),
        RowLock::Update => fence_sql!(" FOR UPDATE"),
    };
    let row = sqlx::query(sql)
        .bind(run.0)
        .fetch_optional(tx.conn())
        .await?;
    let now = store_now(tx).await?;
    match row {
        None => Ok((None, false, now)),
        Some(r) => Ok((
            Some(FenceRow {
                status: r.try_get("status")?,
                epoch: r.try_get("lease_epoch")?,
                incarnation: r.try_get("incarnation")?,
                worker: r.try_get("lease_worker_id")?,
                expires_at_ms: r.try_get("lease_expires_at_ms")?,
            }),
            r.try_get("cancel_requested")?,
            now,
        )),
    }
}

/// The fence of every fenced write: locks the run row `FOR UPDATE`, reads the store clock and checks the lease;
/// nothing is written when it fails (`LeaseLost`).
pub(crate) async fn fence(tx: &mut Tx, lease: &LeaseToken) -> Result<Fenced, TxError> {
    fence_with(tx, lease, RowLock::Update).await
}

/// The fence for fenced reads (`load_journal`): `FOR SHARE`.
pub(crate) async fn fence_shared(tx: &mut Tx, lease: &LeaseToken) -> Result<Fenced, TxError> {
    fence_with(tx, lease, RowLock::Share).await
}

async fn fence_with(tx: &mut Tx, lease: &LeaseToken, lock: RowLock) -> Result<Fenced, TxError> {
    let (row, cancel_requested, now) = read_fence_row(tx, lease.run_id, lock).await?;
    check_fence(row.as_ref(), lease, now).map_err(|reason| ZaaminError::LeaseLost { reason })?;
    Ok(Fenced {
        now,
        cancel_requested,
    })
}

/// [`fence`], then the method's argument checks: `args` is computed by the caller from its arguments alone and
/// reported only under a valid lease, so a stale lease is `LeaseLost` whatever the arguments (spec 01 §8, agy M1
/// review Part 1 #3).
pub(crate) async fn fence_then(
    tx: &mut Tx,
    lease: &LeaseToken,
    args: Result<(), ZaaminError>,
) -> Result<Fenced, TxError> {
    let f = fence(tx, lease).await?;
    args?;
    Ok(f)
}

/// `zaamin.now_ms()`.
pub(crate) async fn store_now(tx: &mut Tx) -> Result<i64, TxError> {
    Ok(sqlx::query_scalar("SELECT zaamin.now_ms()")
        .fetch_one(tx.conn())
        .await?)
}

/// Columns of a journal row beyond [`NewEntry`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct EntryExtra {
    pub(crate) failure: Option<StepFailure>,
    pub(crate) retry_at_ms: Option<i64>,
    pub(crate) wake_at_ms: Option<i64>,
    pub(crate) started_at_ms: Option<i64>,
}

/// The journal row at `seq`, locked.
pub(crate) async fn get_entry(
    tx: &mut Tx,
    run: RunId,
    seq: u32,
) -> Result<Option<JournalEntry>, TxError> {
    let sql =
        format!("SELECT {ENTRY_COLS} FROM zaamin.steps WHERE run_id = $1 AND seq = $2 FOR UPDATE");
    let row = sqlx::query(sqlx::AssertSqlSafe(sql))
        .bind(run.0)
        .bind(to_i32("seq", seq)?)
        .fetch_optional(tx.conn())
        .await?;
    row.as_ref().map(rows::journal_entry).transpose()
}

/// The journal row at `entry.seq` if it has the same (kind, name, input hash); a row with another identity is
/// `JournalConflict`. Used by operations whose entry output is filled in by the store.
pub(crate) async fn prior_entry(
    tx: &mut Tx,
    run: RunId,
    entry: &NewEntry,
) -> Result<Option<JournalEntry>, TxError> {
    let prior = get_entry(tx, run, entry.seq).await?;
    match prior {
        Some(p) if p.fingerprint() != entry.fingerprint() => {
            Err(ZaaminError::JournalConflict { seq: entry.seq }.into())
        }
        p => Ok(p),
    }
}

/// Inserts a journal row. An existing row at the same seq is accepted only if identical
/// ([`NewEntry::matches`]), else `JournalConflict`.
pub(crate) async fn insert_entry(
    tx: &mut Tx,
    run: RunId,
    epoch: i64,
    now: i64,
    e: &NewEntry,
    extra: &EntryExtra,
) -> Result<(), TxError> {
    let failure = extra
        .failure
        .as_ref()
        .map(|f| rows::to_json("failure", f))
        .transpose()?;
    let inserted = sqlx::query(
        "INSERT INTO zaamin.steps (run_id, seq, kind, name, input_hash, state, attempt, output, failure, \
         retry_at_ms, wake_at_ms, started_at_ms, recorded_at_ms, lease_epoch) \
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14) \
         ON CONFLICT (run_id, seq) DO NOTHING RETURNING seq",
    )
    .bind(run.0)
    .bind(to_i32("seq", e.seq)?)
    .bind(e.kind.as_str())
    .bind(&e.name)
    .bind(e.input_hash.to_vec())
    .bind(e.state.as_str())
    .bind(to_i32("attempt", e.attempt)?)
    .bind(&e.output)
    .bind(failure)
    .bind(extra.retry_at_ms)
    .bind(extra.wake_at_ms)
    .bind(extra.started_at_ms)
    .bind(now)
    .bind(epoch)
    .fetch_optional(tx.conn())
    .await?;
    if inserted.is_some() {
        return Ok(());
    }
    match get_entry(tx, run, e.seq).await? {
        Some(existing) if e.matches(&existing) => Ok(()),
        _ => Err(ZaaminError::JournalConflict { seq: e.seq }.into()),
    }
}

/// Inserts the buffered local entries (`now`, `random`, `new_id`) before the main write.
pub(crate) async fn insert_locals(
    tx: &mut Tx,
    run: RunId,
    epoch: i64,
    now: i64,
    locals: &[NewEntry],
) -> Result<(), TxError> {
    for e in locals {
        e.check_local()?;
        insert_entry(tx, run, epoch, now, e, &EntryExtra::default()).await?;
    }
    Ok(())
}

/// Fence, argument checks ([`fence_then`]) and locals: the prefix of every fenced write.
pub(crate) async fn fence_and_locals(
    tx: &mut Tx,
    lease: &LeaseToken,
    locals: &[NewEntry],
    args: Result<(), ZaaminError>,
) -> Result<Fenced, TxError> {
    let f = fence_then(tx, lease, args).await?;
    insert_locals(tx, lease.run_id, lease.epoch, f.now, locals).await?;
    Ok(f)
}

/// Rewrites the state-dependent columns of the row at `seq`.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn update_entry(
    tx: &mut Tx,
    run: RunId,
    seq: u32,
    new_state: EntryState,
    output: Option<&serde_json::Value>,
    attempt: u32,
    extra: &EntryExtra,
    epoch: i64,
    now: i64,
) -> Result<(), TxError> {
    let failure = extra
        .failure
        .as_ref()
        .map(|f| rows::to_json("failure", f))
        .transpose()?;
    sqlx::query(
        "UPDATE zaamin.steps SET state = $3, output = $4, attempt = $5, failure = $6, retry_at_ms = $7, \
         wake_at_ms = COALESCE($8, wake_at_ms), started_at_ms = COALESCE($9, started_at_ms), \
         recorded_at_ms = $10, lease_epoch = $11 WHERE run_id = $1 AND seq = $2",
    )
    .bind(run.0)
    .bind(to_i32("seq", seq)?)
    .bind(new_state.as_str())
    .bind(output)
    .bind(to_i32("attempt", attempt)?)
    .bind(failure)
    .bind(extra.retry_at_ms)
    .bind(extra.wake_at_ms)
    .bind(extra.started_at_ms)
    .bind(now)
    .bind(epoch)
    .execute(tx.conn())
    .await?;
    Ok(())
}

/// The parking UPDATE of spec 01 §10.4 (run → `waiting`, lease cleared).
pub(crate) async fn park(
    tx: &mut Tx,
    lease: &LeaseToken,
    kind: WaitKind,
    wait_ref: Option<&str>,
    due: Option<i64>,
    now: i64,
) -> Result<(), TxError> {
    sqlx::query(
        "UPDATE zaamin.runs SET status = 'waiting', wait_kind = $3, wait_ref = $4, next_wake_at_ms = $5, \
         lease_worker_id = NULL, lease_expires_at_ms = NULL, updated_at_ms = $6 \
         WHERE run_id = $1 AND lease_epoch = $2",
    )
    .bind(lease.run_id.0)
    .bind(lease.epoch)
    .bind(kind.as_str())
    .bind(wait_ref)
    .bind(due)
    .bind(now)
    .execute(tx.conn())
    .await?;
    Ok(())
}

/// True if the run holds any lock.
pub(crate) async fn holds_locks(tx: &mut Tx, run: RunId) -> Result<bool, TxError> {
    Ok(
        sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM zaamin.locks WHERE holder_run_id = $1)")
            .bind(run.0)
            .fetch_one(tx.conn())
            .await?,
    )
}

/// `LockHeldAcrossSuspend` if the run holds a lock.
pub(crate) async fn forbid_locks(tx: &mut Tx, run: RunId) -> Result<(), TxError> {
    if holds_locks(tx, run).await? {
        return Err(ZaaminError::LockHeldAcrossSuspend.into());
    }
    Ok(())
}

/// Step (1) of the lock order: `pg_advisory_xact_lock(zaamin.key_hash(k))` for every key, ascending by hash.
pub(crate) async fn lock_keys(tx: &mut Tx, keys: &BTreeSet<String>) -> Result<(), TxError> {
    if keys.is_empty() {
        return Ok(());
    }
    let keys: Vec<&str> = keys.iter().map(String::as_str).collect();
    let hashes: Vec<i64> = sqlx::query_scalar(
        "SELECT DISTINCT zaamin.key_hash(k) AS h FROM unnest($1::text[]) AS k ORDER BY h",
    )
    .bind(&keys)
    .fetch_all(tx.conn())
    .await?;
    for h in hashes {
        sqlx::query("SELECT pg_advisory_xact_lock($1)")
            .bind(h)
            .execute(tx.conn())
            .await?;
    }
    Ok(())
}

/// Step (2) of the lock order: the run rows `FOR UPDATE`, ascending by `run_id`. Returns the status of each row
/// that exists.
pub(crate) async fn lock_runs(
    tx: &mut Tx,
    ids: &BTreeSet<RunId>,
) -> Result<Vec<(RunId, RunStatus)>, TxError> {
    if ids.is_empty() {
        return Ok(Vec::new());
    }
    let ids: Vec<uuid::Uuid> = ids.iter().map(|r| r.0).collect();
    let rows = sqlx::query(
        "SELECT run_id, status FROM zaamin.runs WHERE run_id = ANY($1) ORDER BY run_id FOR UPDATE",
    )
    .bind(&ids)
    .fetch_all(tx.conn())
    .await?;
    rows.iter()
        .map(|r| {
            Ok((
                RunId(r.try_get("run_id")?),
                RunStatus::parse(&r.try_get::<String, _>("status")?)?,
            ))
        })
        .collect()
}

/// Requeues `run` if it is parked `waiting/<kind>` on `wait_ref` and emits a hint. Returns whether it was.
pub(crate) async fn requeue_if_parked(
    tx: &mut Tx,
    run: RunId,
    kind: WaitKind,
    wait_ref: &str,
    now: i64,
) -> Result<bool, TxError> {
    let done = sqlx::query(
        "UPDATE zaamin.runs SET status = 'queued', wait_kind = NULL, wait_ref = NULL, next_wake_at_ms = $4, \
         updated_at_ms = $4 WHERE run_id = $1 AND status = 'waiting' AND wait_kind = $2 AND wait_ref = $3",
    )
    .bind(run.0)
    .bind(kind.as_str())
    .bind(wait_ref)
    .bind(now)
    .execute(tx.conn())
    .await?
    .rows_affected()
        > 0;
    if done {
        tx.notify(Some(run)).await?;
    }
    Ok(done)
}

#[cfg(test)]
mod tests {
    use zaamin_core::WorkerId;

    use super::*;

    fn lease() -> LeaseToken {
        LeaseToken {
            run_id: RunId(uuid::Uuid::from_u128(1)),
            worker_id: WorkerId("w1".into()),
            epoch: 3,
            incarnation: 8,
        }
    }

    fn row() -> FenceRow {
        FenceRow {
            status: "running".into(),
            epoch: 3,
            incarnation: 8,
            worker: Some("w1".into()),
            expires_at_ms: Some(100),
        }
    }

    #[test]
    fn fence_rule() {
        let l = lease();
        assert_eq!(check_fence(Some(&row()), &l, 99), Ok(()));
        assert_eq!(check_fence(None, &l, 0), Err(LeaseLostReason::NotRunning));
        let mut r = row();
        r.status = "waiting".into();
        assert_eq!(
            check_fence(Some(&r), &l, 0),
            Err(LeaseLostReason::NotRunning)
        );
        let mut r = row();
        r.epoch = 4;
        assert_eq!(
            check_fence(Some(&r), &l, 0),
            Err(LeaseLostReason::EpochMismatch)
        );
        let mut r = row();
        r.incarnation = 9;
        assert_eq!(
            check_fence(Some(&r), &l, 0),
            Err(LeaseLostReason::EpochMismatch),
            "a run deleted by retention and enqueued again under the same id"
        );
        let mut r = row();
        r.worker = Some("w2".into());
        assert_eq!(
            check_fence(Some(&r), &l, 0),
            Err(LeaseLostReason::EpochMismatch)
        );
        assert_eq!(
            check_fence(Some(&row()), &l, 100),
            Err(LeaseLostReason::Expired)
        );
        let mut r = row();
        r.expires_at_ms = None;
        assert_eq!(check_fence(Some(&r), &l, 0), Err(LeaseLostReason::Expired));
    }
}
