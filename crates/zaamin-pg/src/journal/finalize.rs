//! Terminal transitions and `cancel_run` (spec 01 §7.1 finalize list, §10.7).
//!
//! A terminal transition touches lock keys (hand-off), other runs (waiters that receive a key, the parent whose
//! `child:{name}` promise settles, running children that get a cancel request) and finalizes its queued, waiting
//! and blocked `cancel_with_parent` children (and theirs) in the same transaction. Everything involved is first read
//! without locks into a [`Plan`]; then the advisory locks of all its keys are taken in hash order and the plan is read
//! again, now with waiters that cannot change; then all its run rows are locked in `run_id` order (spec 01 §10.2) and
//! the plan is read once more. A key that came or went before the first locks, or any difference after the second,
//! restarts the transaction.

use std::collections::BTreeSet;

use sqlx::Row;
use zaamin_core::state::RunPresence;
use zaamin_core::{
    CancelOutcome, LeaseToken, NewEntry, PromiseSettlement, RunFailure, RunId, RunStatus,
    ZaaminError, child_settlement,
};

use super::common::{fence, fence_then, insert_locals, lock_keys, lock_runs, store_now};
use super::locks::release_key;
use super::promises::{BY_CHILD, BY_TERMINAL, settle};
use crate::error::TxError;
use crate::rows;
use crate::tx::Tx;

/// `cancel_reason` of children cancelled because their parent reached a terminal state.
pub(crate) const PARENT_TERMINAL: &str = "parent_terminal";

/// The terminal status a run moves to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Terminal {
    /// `completed` with the output.
    Completed(serde_json::Value),
    /// `failed` with the failure.
    Failed(RunFailure),
    /// `cancelled`.
    Cancelled,
}

impl Terminal {
    fn status(&self) -> RunStatus {
        match self {
            Self::Completed(_) => RunStatus::Completed,
            Self::Failed(_) => RunStatus::Failed,
            Self::Cancelled => RunStatus::Cancelled,
        }
    }

    /// The settlement of the parent's `child:{name}` promise (spec 01 §5.7).
    pub(crate) fn child_settlement(&self) -> PromiseSettlement {
        match self {
            Self::Completed(v) => child_settlement(RunStatus::Completed, Some(v), None),
            Self::Failed(f) => child_settlement(RunStatus::Failed, None, Some(f)),
            Self::Cancelled => child_settlement(RunStatus::Cancelled, None, None),
        }
    }
}

/// Everything a terminal transition of `finalize[0]` touches.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct Plan {
    /// Runs finalized by this transaction: the root, then its non-running `cancel_with_parent` descendants.
    pub(crate) finalize: Vec<RunId>,
    /// Keys held or waited for by those runs.
    pub(crate) keys: BTreeSet<String>,
    /// Run rows to lock: the finalized runs, waiters of their keys, their parents and their children.
    pub(crate) rows: BTreeSet<RunId>,
}

async fn strings(tx: &mut Tx, sql: &'static str, bind: uuid::Uuid) -> Result<Vec<String>, TxError> {
    Ok(sqlx::query_scalar(sql)
        .bind(bind)
        .fetch_all(tx.conn())
        .await?)
}

/// Reads the [`Plan`] of finalizing `root` (no locks).
pub(crate) async fn plan(tx: &mut Tx, root: RunId) -> Result<Plan, TxError> {
    let mut p = Plan::default();
    let mut queue = vec![root];
    p.finalize.push(root);
    while let Some(r) = queue.pop() {
        p.rows.insert(r);
        let held = strings(
            tx,
            "SELECT lock_key FROM zaamin.locks WHERE holder_run_id = $1 ORDER BY lock_key",
            r.0,
        )
        .await?;
        let waited = strings(
            tx,
            "SELECT lock_key FROM zaamin.lock_waiters WHERE waiter_run_id = $1 ORDER BY lock_key",
            r.0,
        )
        .await?;
        if !held.is_empty() {
            let waiters: Vec<uuid::Uuid> = sqlx::query_scalar(
                "SELECT waiter_run_id FROM zaamin.lock_waiters WHERE lock_key = ANY($1)",
            )
            .bind(&held)
            .fetch_all(tx.conn())
            .await?;
            p.rows.extend(waiters.into_iter().map(RunId));
        }
        p.keys.extend(held);
        p.keys.extend(waited);
        let parent: Option<Option<uuid::Uuid>> =
            sqlx::query_scalar("SELECT parent_run_id FROM zaamin.runs WHERE run_id = $1")
                .bind(r.0)
                .fetch_optional(tx.conn())
                .await?;
        p.rows.extend(parent.flatten().map(RunId));
        let children = sqlx::query(
            "SELECT run_id, status FROM zaamin.runs WHERE parent_run_id = $1 AND cancel_with_parent \
             AND status NOT IN ('completed','failed','cancelled') ORDER BY run_id",
        )
        .bind(r.0)
        .fetch_all(tx.conn())
        .await?;
        for c in &children {
            let id = RunId(c.try_get("run_id")?);
            let st = RunStatus::parse(&c.try_get::<String, _>("status")?)?;
            p.rows.insert(id);
            // Only a running child can still observe a cancel request; any other is finalized here, so that its
            // waiter rows go in this transaction (a requeued child would keep them and receive keys).
            if st != RunStatus::Running && !p.finalize.contains(&id) {
                p.finalize.push(id);
                queue.push(id);
            }
        }
    }
    Ok(p)
}

/// The plan of finalizing `root` with its locks taken in canonical order, and the status of each locked row. The
/// caller reads the plan again ([`unchanged`]) before it applies it.
///
/// Waiters of a held key come and go all the time under contention, and each of them is a row of the plan. They are
/// read under the keys' advisory locks, so they do not restart the transaction: without that second read a holder
/// of contended keys could use up every retry.
async fn locked_plan(tx: &mut Tx, root: RunId) -> Result<(Plan, Vec<(RunId, RunStatus)>), TxError> {
    let mut p = plan(tx, root).await?;
    if !p.keys.is_empty() {
        lock_keys(tx, &p.keys).await?;
        let keys = std::mem::take(&mut p.keys);
        p = plan(tx, root).await?;
        if p.keys != keys {
            return Err(TxError::Restart);
        }
    }
    let locked = lock_runs(tx, &p.rows).await?;
    Ok((p, locked))
}

/// Restarts the transaction unless the plan of `root` is still `p` (all locks held).
async fn unchanged(tx: &mut Tx, root: RunId, p: &Plan) -> Result<(), TxError> {
    if plan(tx, root).await? == *p {
        Ok(())
    } else {
        Err(TxError::Restart)
    }
}

/// Applies the finalize list to every run of `p` (all locks held). `root_cancel_reason` is set for a root that is
/// finalized by `cancel_run`.
async fn apply(
    tx: &mut Tx,
    p: &Plan,
    root: &Terminal,
    root_cancel_reason: Option<&str>,
    now: i64,
) -> Result<(), TxError> {
    for r in &p.finalize {
        sqlx::query("DELETE FROM zaamin.lock_waiters WHERE waiter_run_id = $1")
            .bind(r.0)
            .execute(tx.conn())
            .await?;
    }
    for (i, r) in p.finalize.iter().enumerate() {
        if i == 0 {
            finalize_one(tx, *r, root, root_cancel_reason, now).await?;
        } else {
            finalize_one(tx, *r, &Terminal::Cancelled, Some(PARENT_TERMINAL), now).await?;
        }
    }
    Ok(())
}

/// The finalize list of spec 01 §7.1 for one run.
async fn finalize_one(
    tx: &mut Tx,
    run: RunId,
    t: &Terminal,
    cancel_reason: Option<&str>,
    now: i64,
) -> Result<(), TxError> {
    let (output, failure) = match t {
        Terminal::Completed(v) => (Some(v.clone()), None),
        Terminal::Failed(f) => (None, Some(rows::to_json("failure", f)?)),
        Terminal::Cancelled => (None, None),
    };
    let row = sqlx::query(
        "UPDATE zaamin.runs SET status = $2, output = $3, failure = $4, wait_kind = NULL, wait_ref = NULL, \
         next_wake_at_ms = NULL, lease_worker_id = NULL, lease_expires_at_ms = NULL, finished_at_ms = $5, \
         updated_at_ms = $5, \
         cancel_requested_at_ms = CASE WHEN $6::text IS NULL THEN cancel_requested_at_ms \
                                       ELSE COALESCE(cancel_requested_at_ms, $5) END, \
         cancel_reason = COALESCE(cancel_reason, $6) \
         WHERE run_id = $1 RETURNING parent_run_id, parent_promise",
    )
    .bind(run.0)
    .bind(t.status().as_str())
    .bind(output)
    .bind(failure)
    .bind(now)
    .bind(cancel_reason)
    .fetch_one(tx.conn())
    .await?;
    let parent: Option<uuid::Uuid> = row.try_get("parent_run_id")?;
    let parent_promise: Option<String> = row.try_get("parent_promise")?;

    // Release held keys with hand-off (the run's own waiter rows are already gone).
    let held = strings(
        tx,
        "SELECT lock_key FROM zaamin.locks WHERE holder_run_id = $1 ORDER BY lock_key",
        run.0,
    )
    .await?;
    for k in &held {
        release_key(tx, k, run, now).await?;
    }
    sqlx::query(
        "UPDATE zaamin.promises SET state = 'cancelled', settled_at_ms = $2, settled_by = $3, value_digest = $4 \
         WHERE run_id = $1 AND state = 'pending'",
    )
    .bind(run.0)
    .bind(now)
    .bind(BY_TERMINAL)
    .bind(PromiseSettlement::Cancelled.digest().to_vec())
    .execute(tx.conn())
    .await?;
    sqlx::query(
        "UPDATE zaamin.steps SET state = 'indeterminate', recorded_at_ms = $2 \
         WHERE run_id = $1 AND kind = 'step_amo' AND state = 'started'",
    )
    .bind(run.0)
    .bind(now)
    .execute(tx.conn())
    .await?;
    if let (Some(parent), Some(name)) = (parent, parent_promise) {
        let parent = RunId(parent);
        let status: Option<String> =
            sqlx::query_scalar("SELECT status FROM zaamin.runs WHERE run_id = $1")
                .bind(parent.0)
                .fetch_optional(tx.conn())
                .await?;
        let presence = match status {
            None => RunPresence::Absent,
            Some(s) if RunStatus::parse(&s)?.is_terminal() => RunPresence::Terminal,
            Some(_) => RunPresence::NonTerminal,
        };
        settle(
            tx,
            presence,
            parent,
            &name,
            &t.child_settlement(),
            BY_CHILD,
            now,
        )
        .await?;
    }
    // Cancel request for running `cancel_with_parent` children (seen at renewal or their next parking
    // transition, spec 01 §5.6). The other non-terminal ones are in the plan and finalized by the caller.
    let children: Vec<uuid::Uuid> = sqlx::query_scalar(
        "UPDATE zaamin.runs SET cancel_requested_at_ms = COALESCE(cancel_requested_at_ms, $2), \
         cancel_reason = COALESCE(cancel_reason, $3), updated_at_ms = $2 \
         WHERE parent_run_id = $1 AND cancel_with_parent AND status = 'running' \
         RETURNING run_id",
    )
    .bind(run.0)
    .bind(now)
    .bind(PARENT_TERMINAL)
    .fetch_all(tx.conn())
    .await?;
    for c in children {
        tx.notify(Some(RunId(c))).await?;
    }
    Ok(())
}

/// Fenced `complete` / `fail` / `finish_cancelled`. A `complete` output is checked against `payload_max` after the
/// fence.
pub(crate) async fn finish(
    tx: &mut Tx,
    lease: &LeaseToken,
    locals: &[NewEntry],
    t: &Terminal,
    payload_max: u32,
) -> Result<(), TxError> {
    let args = match t {
        Terminal::Completed(out) => zaamin_core::limits::check_payload("output", out, payload_max),
        Terminal::Failed(_) | Terminal::Cancelled => Ok(()),
    };
    let root = lease.run_id;
    let (p, _) = locked_plan(tx, root).await?;
    let f = fence_then(tx, lease, args).await?;
    unchanged(tx, root, &p).await?;
    insert_locals(tx, root, lease.epoch, f.now, locals).await?;
    apply(tx, &p, t, None, f.now).await
}

/// Fenced `block` (spec 01 §5.6, §10.7): `nondeterministic` with `block_detail`, keeping the locks. Under the
/// cancellation fence the run is finalized `cancelled` instead, so the plan's locks are taken first.
pub(crate) async fn block(
    tx: &mut Tx,
    lease: &LeaseToken,
    reason: &zaamin_core::BlockReason,
) -> Result<(), TxError> {
    let root = lease.run_id;
    let (p, _) = locked_plan(tx, root).await?;
    let f = fence(tx, lease).await?;
    if f.cancel_requested {
        unchanged(tx, root, &p).await?;
        return apply(tx, &p, &Terminal::Cancelled, None, f.now).await;
    }
    let detail = rows::to_json("block_detail", reason)?;
    sqlx::query(
        "UPDATE zaamin.runs SET status = 'nondeterministic', block_detail = $2, wait_kind = NULL, wait_ref = NULL, \
         next_wake_at_ms = NULL, lease_worker_id = NULL, lease_expires_at_ms = NULL, updated_at_ms = $3 \
         WHERE run_id = $1",
    )
    .bind(root.0)
    .bind(detail)
    .bind(f.now)
    .execute(tx.conn())
    .await?;
    Ok(())
}

/// `cancel_run` (spec 01 §10.7).
pub(crate) async fn cancel(
    tx: &mut Tx,
    run: RunId,
    reason: &str,
) -> Result<CancelOutcome, TxError> {
    let status: Option<String> =
        sqlx::query_scalar("SELECT status FROM zaamin.runs WHERE run_id = $1")
            .bind(run.0)
            .fetch_optional(tx.conn())
            .await?;
    let Some(status) = status else {
        return Err(ZaaminError::RunNotFound { run_id: run }.into());
    };
    let status = RunStatus::parse(&status)?;
    if status.is_terminal() {
        return Ok(CancelOutcome::AlreadyTerminal(status));
    }
    if status == RunStatus::Running {
        let locked = lock_runs(tx, &BTreeSet::from([run])).await?;
        if locked.first().map(|(_, s)| *s) != Some(RunStatus::Running) {
            return Err(TxError::Restart);
        }
        let now = store_now(tx).await?;
        sqlx::query(
            "UPDATE zaamin.runs SET cancel_requested_at_ms = COALESCE(cancel_requested_at_ms, $2), \
             cancel_reason = COALESCE(cancel_reason, $3), updated_at_ms = $2 WHERE run_id = $1",
        )
        .bind(run.0)
        .bind(now)
        .bind(reason)
        .execute(tx.conn())
        .await?;
        tx.notify(Some(run)).await?;
        return Ok(CancelOutcome::Requested);
    }
    let (p, locked) = locked_plan(tx, run).await?;
    match locked.iter().find(|(r, _)| *r == run).map(|(_, s)| *s) {
        None => return Err(ZaaminError::RunNotFound { run_id: run }.into()),
        Some(s) if s.is_terminal() => return Ok(CancelOutcome::AlreadyTerminal(s)),
        Some(RunStatus::Running) => return Err(TxError::Restart),
        Some(_) => {}
    }
    unchanged(tx, run, &p).await?;
    let now = store_now(tx).await?;
    apply(tx, &p, &Terminal::Cancelled, Some(reason), now).await?;
    Ok(CancelOutcome::Finalized)
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn child_settlements() {
        assert_eq!(
            Terminal::Completed(json!(3)).child_settlement(),
            PromiseSettlement::Resolved(json!(3))
        );
        let f = RunFailure::new("boom", "x").unwrap();
        let PromiseSettlement::Rejected(r) = Terminal::Failed(f).child_settlement() else {
            panic!("rejection expected")
        };
        assert_eq!(r.code, "child_failed");
        let PromiseSettlement::Rejected(r) = Terminal::Cancelled.child_settlement() else {
            panic!("rejection expected")
        };
        assert_eq!(r.code, "child_cancelled");
        assert_eq!(Terminal::Cancelled.status(), RunStatus::Cancelled);
        assert_eq!(Terminal::Completed(json!(1)).status(), RunStatus::Completed);
    }
}
