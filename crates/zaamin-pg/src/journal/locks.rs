//! Keyed locks (spec 01 §5.5, §10.7): acquire with FIFO waiters, release with hand-off.
//!
//! Every statement that touches `zaamin.locks` or `zaamin.lock_waiters` for key `k` runs while the transaction
//! holds `pg_advisory_xact_lock(zaamin.key_hash(k))`, so per-key state is serialized and waiter order follows the
//! commit order of `nextval` calls (spec 01 §10.7).

use std::collections::BTreeSet;

use sqlx::Row;
use zaamin_core::state::{AcquireDecision, ReleaseDecision, decide_acquire, decide_release};
use zaamin_core::{
    EntryKind, EntryState, LeaseToken, LockOutcome, NewEntry, RunId, WaitKind, ZaaminError,
};

use super::common::{
    EntryExtra, fence, fence_then, insert_entry, insert_locals, lock_keys, lock_runs, park,
    prior_entry, requeue_if_parked, update_entry,
};
use super::promises::expect_kind;
use crate::error::TxError;
use crate::rows::{from_i32, to_i32};
use crate::tx::Tx;

/// `(holder_run_id, acquire_seq)` of the key's lock row.
async fn holder(tx: &mut Tx, key: &str) -> Result<Option<(RunId, u32)>, TxError> {
    let row =
        sqlx::query("SELECT holder_run_id, acquire_seq FROM zaamin.locks WHERE lock_key = $1")
            .bind(key)
            .fetch_optional(tx.conn())
            .await?;
    row.map(|r| {
        Ok((
            RunId(r.try_get("holder_run_id")?),
            from_i32("acquire_seq", r.try_get("acquire_seq")?)?,
        ))
    })
    .transpose()
}

/// The oldest waiter `(run, acquire_seq)` of `key`, ignoring `except`.
pub(crate) async fn first_waiter(
    tx: &mut Tx,
    key: &str,
    except: Option<RunId>,
) -> Result<Option<(RunId, u32)>, TxError> {
    let row = sqlx::query(
        "SELECT waiter_run_id, acquire_seq FROM zaamin.lock_waiters \
         WHERE lock_key = $1 AND ($2::uuid IS NULL OR waiter_run_id <> $2) ORDER BY waiter_order LIMIT 1",
    )
    .bind(key)
    .bind(except.map(|r| r.0))
    .fetch_optional(tx.conn())
    .await?;
    row.map(|r| {
        Ok((
            RunId(r.try_get("waiter_run_id")?),
            from_i32("acquire_seq", r.try_get("acquire_seq")?)?,
        ))
    })
    .transpose()
}

/// Releases `key` held by `me`: frees it, or hands it to the oldest waiter (lock row rewritten, waiter row
/// deleted, waiter requeued with a hint). The caller holds the key's advisory lock and the row locks of `me` and
/// the waiter. Not held by `me` → `LockNotHeld`.
pub(crate) async fn release_key(
    tx: &mut Tx,
    key: &str,
    me: RunId,
    now: i64,
) -> Result<ReleaseDecision, TxError> {
    let h = holder(tx, key).await?.map(|(h, _)| h);
    let first = first_waiter(tx, key, None).await?;
    let d = decide_release(h, me, first)?;
    match d {
        ReleaseDecision::Free => {
            sqlx::query("DELETE FROM zaamin.locks WHERE lock_key = $1 AND holder_run_id = $2")
                .bind(key)
                .bind(me.0)
                .execute(tx.conn())
                .await?;
        }
        ReleaseDecision::HandOff { to, acquire_seq } => {
            sqlx::query(
                "UPDATE zaamin.locks SET holder_run_id = $2, acquire_seq = $3, acquired_at_ms = $4 \
                 WHERE lock_key = $1",
            )
            .bind(key)
            .bind(to.0)
            .bind(to_i32("acquire_seq", acquire_seq)?)
            .bind(now)
            .execute(tx.conn())
            .await?;
            sqlx::query(
                "DELETE FROM zaamin.lock_waiters WHERE lock_key = $1 AND waiter_run_id = $2",
            )
            .bind(key)
            .bind(to.0)
            .execute(tx.conn())
            .await?;
            requeue_if_parked(tx, to, WaitKind::Lock, key, now).await?;
        }
    }
    Ok(d)
}

/// Ends a call with refused arguments before any other lock is taken: the fence first, then the refusal.
async fn refuse(
    tx: &mut Tx,
    lease: &LeaseToken,
    args: Result<(), ZaaminError>,
) -> Result<(), TxError> {
    if args.is_err() {
        fence_then(tx, lease, args).await?;
    }
    Ok(())
}

/// Fenced `lock_acquire`.
pub(crate) async fn acquire(
    tx: &mut Tx,
    lease: &LeaseToken,
    locals: &[NewEntry],
    entry: &NewEntry,
    key: &str,
) -> Result<LockOutcome, TxError> {
    let args = expect_kind(entry, EntryKind::LockAcquire)
        .and_then(|()| zaamin_core::limits::validate_lock_key(key));
    let run = lease.run_id;
    // An invalid key never reaches a statement (the server refuses U+0000), and the fence still comes first.
    refuse(tx, lease, args).await?;
    lock_keys(tx, &BTreeSet::from([key.to_owned()])).await?;
    let f = fence(tx, lease).await?;
    insert_locals(tx, run, lease.epoch, f.now, locals).await?;
    let prior = prior_entry(tx, run, entry).await?;
    if prior
        .as_ref()
        .is_some_and(|p| p.state == EntryState::Completed)
    {
        return Ok(LockOutcome::Granted);
    }
    let decision = decide_acquire(holder(tx, key).await?, run, entry.seq, f.cancel_requested);
    let entry_state = match decision {
        AcquireDecision::Grant => {
            sqlx::query(
                "INSERT INTO zaamin.locks (lock_key, holder_run_id, acquire_seq, acquired_at_ms) \
                 VALUES ($1, $2, $3, $4)",
            )
            .bind(key)
            .bind(run.0)
            .bind(to_i32("seq", entry.seq)?)
            .bind(f.now)
            .execute(tx.conn())
            .await?;
            EntryState::Completed
        }
        AcquireDecision::AlreadyGranted => EntryState::Completed,
        AcquireDecision::Reentry => return Err(ZaaminError::LockReentry.into()),
        AcquireDecision::CancelFenced => EntryState::Waiting,
        // A contended acquire while holding lower keys parks holding them (spec 01 §5.5).
        AcquireDecision::Wait => EntryState::Waiting,
    };
    let written = NewEntry {
        state: entry_state,
        output: None,
        ..entry.clone()
    };
    if prior.is_some() {
        update_entry(
            tx,
            run,
            entry.seq,
            entry_state,
            None,
            entry.attempt,
            &EntryExtra::default(),
            lease.epoch,
            f.now,
        )
        .await?;
    } else {
        insert_entry(
            tx,
            run,
            lease.epoch,
            f.now,
            &written,
            &EntryExtra::default(),
        )
        .await?;
    }
    Ok(match decision {
        AcquireDecision::Grant | AcquireDecision::AlreadyGranted => LockOutcome::Granted,
        AcquireDecision::CancelFenced => LockOutcome::Cancelled,
        AcquireDecision::Reentry => return Err(ZaaminError::LockReentry.into()),
        AcquireDecision::Wait => {
            sqlx::query(
                "INSERT INTO zaamin.lock_waiters (lock_key, waiter_run_id, waiter_order, acquire_seq, \
                 enqueued_at_ms) VALUES ($1, $2, nextval('zaamin.lock_waiter_order'), $3, $4) \
                 ON CONFLICT DO NOTHING",
            )
            .bind(key)
            .bind(run.0)
            .bind(to_i32("seq", entry.seq)?)
            .bind(f.now)
            .execute(tx.conn())
            .await?;
            park(tx, lease, WaitKind::Lock, Some(key), None, f.now).await?;
            LockOutcome::Parked
        }
    })
}

/// Fenced `lock_release` with hand-off.
pub(crate) async fn release(
    tx: &mut Tx,
    lease: &LeaseToken,
    locals: &[NewEntry],
    entry: &NewEntry,
    key: &str,
) -> Result<(), TxError> {
    let args = expect_kind(entry, EntryKind::LockRelease)
        .and_then(|()| zaamin_core::limits::validate_lock_key(key));
    let run = lease.run_id;
    refuse(tx, lease, args).await?;
    lock_keys(tx, &BTreeSet::from([key.to_owned()])).await?;
    // The waiter set of `key` cannot change while its advisory lock is held, so this read stays valid.
    let waiter = first_waiter(tx, key, Some(run)).await?;
    let mut rows = BTreeSet::from([run]);
    rows.extend(waiter.map(|(w, _)| w));
    lock_runs(tx, &rows).await?;
    let f = fence(tx, lease).await?;
    insert_locals(tx, run, lease.epoch, f.now, locals).await?;
    if prior_entry(tx, run, entry).await?.is_some() {
        return Ok(());
    }
    release_key(tx, key, run, f.now).await?;
    let written = NewEntry {
        state: EntryState::Completed,
        output: None,
        ..entry.clone()
    };
    insert_entry(
        tx,
        run,
        lease.epoch,
        f.now,
        &written,
        &EntryExtra::default(),
    )
    .await
}
