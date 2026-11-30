//! Fenced step and timer writes (spec 01 §5.1, §5.3, §10.4).

use zaamin_core::state::{require_entry, require_step_result, validate_entry_transition};
use zaamin_core::{
    EntryKind, EntryState, JournalEntry, LeaseToken, NewEntry, RetryOutcome, StartOutcome,
    StepFailure, TimerOutcome, WaitKind, ZaaminError, limits,
};

use super::common::{
    EntryExtra, fence_and_locals, forbid_locks, get_entry, insert_entry, park, prior_entry,
    update_entry,
};
use crate::error::TxError;
use crate::tx::Tx;

/// Writes `entry` at its seq: inserted if absent, else moved from the existing state when spec 01 §7.4 allows it.
/// An identical existing row is an idempotent retry. Another identity or a disallowed move is `JournalConflict`.
async fn write_step_state(
    tx: &mut Tx,
    lease: &LeaseToken,
    entry: &NewEntry,
    extra: &EntryExtra,
    now: i64,
) -> Result<(), TxError> {
    let run = lease.run_id;
    let conflict = || TxError::from(ZaaminError::JournalConflict { seq: entry.seq });
    match get_entry(tx, run, entry.seq).await? {
        None => {
            validate_entry_transition(entry.kind, None, entry.state).map_err(|_| conflict())?;
            insert_entry(tx, run, lease.epoch, now, entry, extra).await
        }
        Some(existing) if same_row(entry, extra, &existing) => Ok(()),
        Some(existing) => {
            if existing.fingerprint() != entry.fingerprint() {
                return Err(conflict());
            }
            validate_entry_transition(entry.kind, Some(existing.state), entry.state)
                .map_err(|_| conflict())?;
            update_entry(
                tx,
                run,
                entry.seq,
                entry.state,
                entry.output.as_ref(),
                entry.attempt,
                extra,
                lease.epoch,
                now,
            )
            .await
        }
    }
}

/// An existing row that already holds exactly this write (retry after an ambiguous commit).
fn same_row(entry: &NewEntry, extra: &EntryExtra, existing: &JournalEntry) -> bool {
    entry.matches(existing)
        && existing.failure == extra.failure
        && (extra.retry_at_ms.is_none() || existing.retry_at_ms == extra.retry_at_ms)
}

/// `commit_entries`: fence and locals only.
pub(crate) async fn commit_entries(
    tx: &mut Tx,
    lease: &LeaseToken,
    locals: &[NewEntry],
) -> Result<(), TxError> {
    fence_and_locals(tx, lease, locals, Ok(()))
        .await
        .map(|_| ())
}

/// `record_step_started`: the `step_amo` start marker, unless a cancel was requested.
pub(crate) async fn record_started(
    tx: &mut Tx,
    lease: &LeaseToken,
    locals: &[NewEntry],
    entry: &NewEntry,
) -> Result<StartOutcome, TxError> {
    let args = require_entry(
        entry.kind,
        entry.state,
        EntryKind::StepAmo,
        &[EntryState::Started],
    );
    let f = fence_and_locals(tx, lease, locals, args).await?;
    if f.cancel_requested {
        return Ok(StartOutcome::Cancelled);
    }
    let marker = NewEntry {
        output: None,
        ..entry.clone()
    };
    match get_entry(tx, lease.run_id, entry.seq).await? {
        // Only the call that inserts the marker may invoke the closure (G3, codex M1 review Part 1 #3).
        Some(existing) if marker.matches(&existing) => return Ok(StartOutcome::AlreadyStarted),
        Some(_) => return Err(ZaaminError::JournalConflict { seq: entry.seq }.into()),
        None => {}
    }
    let extra = EntryExtra {
        started_at_ms: Some(f.now),
        ..EntryExtra::default()
    };
    insert_entry(tx, lease.run_id, lease.epoch, f.now, &marker, &extra).await?;
    Ok(StartOutcome::Started)
}

/// `record_step_result`: `completed` or `failed` for `step` (insert or replace `retry_wait`) and `step_amo`
/// (update of the `started` row).
pub(crate) async fn record_result(
    tx: &mut Tx,
    lease: &LeaseToken,
    locals: &[NewEntry],
    entry: &NewEntry,
    failure: Option<StepFailure>,
) -> Result<(), TxError> {
    let args = require_step_result(entry.kind, entry.state, failure.is_some()).and_then(|()| {
        entry
            .output
            .as_ref()
            .map_or(Ok(()), |out| limits::check_storable("step_output", out))
    });
    let f = fence_and_locals(tx, lease, locals, args).await?;
    let extra = EntryExtra {
        failure,
        ..EntryExtra::default()
    };
    write_step_state(tx, lease, entry, &extra, f.now).await
}

/// `record_step_retry`: `retry_wait` with the attempt counter, last error and `retry_at_ms`; parks if asked.
pub(crate) async fn record_retry(
    tx: &mut Tx,
    lease: &LeaseToken,
    locals: &[NewEntry],
    entry: &NewEntry,
    last_error: StepFailure,
    retry_at_ms: i64,
    park_run: bool,
) -> Result<RetryOutcome, TxError> {
    let args = require_entry(
        entry.kind,
        entry.state,
        EntryKind::Step,
        &[EntryState::RetryWait],
    );
    let f = fence_and_locals(tx, lease, locals, args).await?;
    let extra = EntryExtra {
        failure: Some(last_error),
        retry_at_ms: Some(retry_at_ms),
        ..EntryExtra::default()
    };
    let entry = NewEntry {
        output: None,
        ..entry.clone()
    };
    write_step_state(tx, lease, &entry, &extra, f.now).await?;
    if !park_run {
        return Ok(RetryOutcome::Recorded);
    }
    if f.cancel_requested {
        return Ok(RetryOutcome::Cancelled);
    }
    park(tx, lease, WaitKind::Retry, None, Some(retry_at_ms), f.now).await?;
    Ok(RetryOutcome::Parked)
}

/// `mark_indeterminate`: the `started` marker at `seq` becomes `indeterminate`; any other row (including one that
/// is already `indeterminate`) is `JournalConflict`.
pub(crate) async fn mark_indeterminate(
    tx: &mut Tx,
    lease: &LeaseToken,
    locals: &[NewEntry],
    seq: u32,
) -> Result<(), TxError> {
    let f = fence_and_locals(tx, lease, locals, Ok(())).await?;
    let conflict = || TxError::from(ZaaminError::JournalConflict { seq });
    let existing = get_entry(tx, lease.run_id, seq)
        .await?
        .ok_or_else(conflict)?;
    if existing.kind != EntryKind::StepAmo {
        return Err(conflict());
    }
    match existing.state {
        EntryState::Started => {
            update_entry(
                tx,
                lease.run_id,
                seq,
                EntryState::Indeterminate,
                None,
                existing.attempt,
                &EntryExtra::default(),
                lease.epoch,
                f.now,
            )
            .await
        }
        _ => Err(conflict()),
    }
}

/// `park_timer`: writes the timer entry with its wake time (first entry only) and fires it, parks the run, or
/// applies the cancellation fence.
pub(crate) async fn park_timer(
    tx: &mut Tx,
    lease: &LeaseToken,
    locals: &[NewEntry],
    entry: &NewEntry,
    wake_at_ms: i64,
) -> Result<TimerOutcome, TxError> {
    let args = require_entry(entry.kind, entry.state, EntryKind::Timer, &[])
        .and_then(|()| limits::validate_op_name("timer_name", &entry.name));
    let f = fence_and_locals(tx, lease, locals, args).await?;
    let run = lease.run_id;
    forbid_locks(tx, run).await?;
    let wake_at = match prior_entry(tx, run, entry).await? {
        Some(p) if p.state == EntryState::Fired => return Ok(TimerOutcome::Elapsed),
        // Replay: the journaled wake time is authoritative (G7).
        Some(p) => p.wake_at_ms.unwrap_or(wake_at_ms),
        None => {
            let e = NewEntry {
                state: EntryState::Waiting,
                output: None,
                ..entry.clone()
            };
            let extra = EntryExtra {
                wake_at_ms: Some(wake_at_ms),
                ..EntryExtra::default()
            };
            insert_entry(tx, run, lease.epoch, f.now, &e, &extra).await?;
            wake_at_ms
        }
    };
    if f.now >= wake_at {
        update_entry(
            tx,
            run,
            entry.seq,
            EntryState::Fired,
            None,
            entry.attempt,
            &EntryExtra::default(),
            lease.epoch,
            f.now,
        )
        .await?;
        return Ok(TimerOutcome::Elapsed);
    }
    if f.cancel_requested {
        return Ok(TimerOutcome::Cancelled);
    }
    park(tx, lease, WaitKind::Timer, None, Some(wake_at), f.now).await?;
    Ok(TimerOutcome::Parked)
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn entry() -> NewEntry {
        NewEntry {
            seq: 2,
            kind: EntryKind::Step,
            name: "s".into(),
            input_hash: [7; 32],
            state: EntryState::RetryWait,
            output: None,
            attempt: 1,
        }
    }

    fn stored(e: &NewEntry, failure: Option<StepFailure>, retry_at: Option<i64>) -> JournalEntry {
        JournalEntry {
            seq: e.seq,
            kind: e.kind,
            name: e.name.clone(),
            input_hash: e.input_hash,
            state: e.state,
            output: e.output.clone(),
            attempt: e.attempt,
            failure,
            retry_at_ms: retry_at,
            wake_at_ms: None,
            started_at_ms: None,
            recorded_at_ms: 0,
            lease_epoch: 1,
        }
    }

    #[test]
    fn identical_rows() {
        let e = entry();
        let f = StepFailure {
            code: "x".into(),
            message: "m".into(),
            attempts: 1,
        };
        let extra = EntryExtra {
            failure: Some(f.clone()),
            retry_at_ms: Some(9),
            ..EntryExtra::default()
        };
        assert!(same_row(&e, &extra, &stored(&e, Some(f.clone()), Some(9))));
        assert!(!same_row(
            &e,
            &extra,
            &stored(&e, Some(f.clone()), Some(10))
        ));
        assert!(!same_row(&e, &extra, &stored(&e, None, Some(9))));
        let mut other = e.clone();
        other.output = Some(json!(1));
        assert!(!same_row(&other, &extra, &stored(&e, Some(f), Some(9))));
    }
}
