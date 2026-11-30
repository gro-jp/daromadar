//! Named promises: fenced create / await / peek (spec 01 §10.5) and unfenced settlement (spec 01 §10.6).
//!
//! Every writer of a promise row first holds its run row lock (fence, or `FOR UPDATE` in the resolve path), so
//! the decision functions of `zaamin_core::state` run on rows nobody else can change (G4, G5).

use sqlx::Row;
use zaamin_core::state::{
    self, AwaitDecision, PromiseView, ResolveDecision, RunPresence, decide_await, decide_resolve,
};
use zaamin_core::{
    AwaitOutcome, EntryKind, EntryState, LeaseToken, NewEntry, PromiseCreated, PromiseSettlement,
    PromiseState, ResolveOutcome, RunId, RunStatus, WaitKind, ZaaminError,
};

use super::common::{
    self, EntryExtra, fence_and_locals, forbid_locks, insert_entry, prior_entry, requeue_if_parked,
    update_entry,
};
use crate::error::TxError;
use crate::rows;
use crate::tx::Tx;

/// `settled_by` of deadline timeouts.
pub(crate) const BY_DEADLINE: &str = "zaamin:deadline";
/// `settled_by` of promises cancelled at their run's terminal transition.
pub(crate) const BY_TERMINAL: &str = "zaamin:terminal";
/// `settled_by` of a parent's `child:{name}` promise settled by the child's terminal transition.
pub(crate) const BY_CHILD: &str = "zaamin:child";

/// A promise row as the state machine sees it, plus the stored value for `Conflict` answers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct PromiseRow {
    pub(crate) view: PromiseView,
    pub(crate) value: Option<serde_json::Value>,
}

impl PromiseRow {
    /// The stored settlement (`None` while pending).
    pub(crate) fn settlement(&self) -> Result<Option<PromiseSettlement>, ZaaminError> {
        PromiseSettlement::from_stored(self.view.state, self.value.clone())
    }
}

/// The promise row, locked.
pub(crate) async fn load_promise(
    tx: &mut Tx,
    run: RunId,
    name: &str,
) -> Result<Option<PromiseRow>, TxError> {
    let row = sqlx::query(
        "SELECT state, value, value_digest, deadline_at_ms FROM zaamin.promises \
         WHERE run_id = $1 AND name = $2 FOR UPDATE",
    )
    .bind(run.0)
    .bind(name)
    .fetch_optional(tx.conn())
    .await?;
    let Some(r) = row else { return Ok(None) };
    let digest: Option<Vec<u8>> = r.try_get("value_digest")?;
    Ok(Some(PromiseRow {
        view: PromiseView {
            state: PromiseState::parse(&r.try_get::<String, _>("state")?)?,
            value_digest: digest
                .map(|d| rows::digest32("value_digest", &d))
                .transpose()?,
            deadline_at_ms: r.try_get("deadline_at_ms")?,
        },
        value: r.try_get("value")?,
    }))
}

/// Inserts or overwrites the promise row with `settlement` (or `pending` when `None`).
#[allow(clippy::too_many_arguments)]
async fn write_promise(
    tx: &mut Tx,
    run: RunId,
    name: &str,
    settlement: Option<&PromiseSettlement>,
    deadline_at_ms: Option<i64>,
    created_by_run: bool,
    settled_by: Option<&str>,
    now: i64,
) -> Result<(), TxError> {
    let (st, value, digest, settled_at) = match settlement {
        None => (PromiseState::Pending, None, None, None),
        Some(s) => (
            s.state(),
            s.stored_value(),
            Some(s.digest().to_vec()),
            Some(now),
        ),
    };
    sqlx::query(
        "INSERT INTO zaamin.promises AS p (run_id, name, state, value, value_digest, deadline_at_ms, \
         created_by_run, created_at_ms, settled_at_ms, settled_by) \
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10) \
         ON CONFLICT (run_id, name) DO UPDATE SET state = EXCLUDED.state, value = EXCLUDED.value, \
         value_digest = EXCLUDED.value_digest, deadline_at_ms = EXCLUDED.deadline_at_ms, \
         created_by_run = p.created_by_run OR EXCLUDED.created_by_run, \
         settled_at_ms = EXCLUDED.settled_at_ms, settled_by = EXCLUDED.settled_by",
    )
    .bind(run.0)
    .bind(name)
    .bind(st.as_str())
    .bind(value)
    .bind(digest)
    .bind(deadline_at_ms)
    .bind(created_by_run)
    .bind(now)
    .bind(settled_at)
    .bind(if settlement.is_some() { settled_by } else { None })
    .execute(tx.conn())
    .await?;
    Ok(())
}

/// Settles `(run, name)` from outside the run's lease (resolver, deadline sweep, child completion). The caller
/// holds the run row lock and passes the run's presence read under it. Writes the settlement or timeout the
/// decision calls for, requeues the run if it is parked on the promise, and returns the decision with the
/// settlement that was stored before (for `Conflict`).
pub(crate) async fn settle(
    tx: &mut Tx,
    presence: RunPresence,
    run: RunId,
    name: &str,
    settlement: &PromiseSettlement,
    by: &str,
    now: i64,
) -> Result<(ResolveDecision, Option<PromiseSettlement>), TxError> {
    let existing = if presence == RunPresence::Absent {
        None
    } else {
        load_promise(tx, run, name).await?
    };
    let decision = decide_resolve(
        presence,
        existing.as_ref().map(|p| &p.view),
        &settlement.digest(),
        now,
    );
    let deadline = existing.as_ref().and_then(|p| p.view.deadline_at_ms);
    match decision {
        ResolveDecision::Insert | ResolveDecision::Settle => {
            write_promise(
                tx,
                run,
                name,
                Some(settlement),
                deadline,
                false,
                Some(by),
                now,
            )
            .await?;
        }
        ResolveDecision::TimeOut => {
            write_promise(
                tx,
                run,
                name,
                Some(&PromiseSettlement::TimedOut),
                deadline,
                false,
                Some(BY_DEADLINE),
                now,
            )
            .await?;
        }
        ResolveDecision::RunNotFound
        | ResolveDecision::RunTerminal
        | ResolveDecision::Duplicate
        | ResolveDecision::Conflict => {}
    }
    if decision.settles() {
        requeue_if_parked(tx, run, WaitKind::Promise, name, now).await?;
    }
    let before = existing.map(|p| p.settlement()).transpose()?.flatten();
    Ok((decision, before))
}

/// The run's presence under a `FOR UPDATE` lock of its row.
pub(crate) async fn lock_presence(tx: &mut Tx, run: RunId) -> Result<RunPresence, TxError> {
    let status: Option<String> =
        sqlx::query_scalar("SELECT status FROM zaamin.runs WHERE run_id = $1 FOR UPDATE")
            .bind(run.0)
            .fetch_optional(tx.conn())
            .await?;
    Ok(match status {
        None => RunPresence::Absent,
        Some(s) if RunStatus::parse(&s)?.is_terminal() => RunPresence::Terminal,
        Some(_) => RunPresence::NonTerminal,
    })
}

/// `resolve_promise` / `reject_promise` (spec 01 §10.6).
pub(crate) async fn resolve(
    tx: &mut Tx,
    run: RunId,
    name: &str,
    settlement: &PromiseSettlement,
    by: &str,
) -> Result<ResolveOutcome, TxError> {
    let presence = lock_presence(tx, run).await?;
    let now = common::store_now(tx).await?;
    let (decision, before) = settle(tx, presence, run, name, settlement, by, now).await?;
    Ok(match decision {
        ResolveDecision::RunNotFound => return Err(ZaaminError::RunNotFound { run_id: run }.into()),
        ResolveDecision::RunTerminal => return Err(ZaaminError::RunTerminal { run_id: run }.into()),
        ResolveDecision::Insert | ResolveDecision::Settle => ResolveOutcome::Settled,
        ResolveDecision::TimeOut => ResolveOutcome::Conflict(PromiseSettlement::TimedOut),
        ResolveDecision::Duplicate => ResolveOutcome::Duplicate,
        ResolveDecision::Conflict => {
            ResolveOutcome::Conflict(before.ok_or(ZaaminError::Corrupt {
                what: "promise_value",
            })?)
        }
    })
}

/// One row of the deadline sweep: times the promise out if it is still pending and due. Returns whether it did.
pub(crate) async fn sweep_one(tx: &mut Tx, run: RunId, name: &str) -> Result<bool, TxError> {
    let presence = lock_presence(tx, run).await?;
    if presence != RunPresence::NonTerminal {
        return Ok(false);
    }
    let now = common::store_now(tx).await?;
    let Some(p) = load_promise(tx, run, name).await? else {
        return Ok(false);
    };
    if !state::promise_expired(&p.view, now) {
        return Ok(false);
    }
    write_promise(
        tx,
        run,
        name,
        Some(&PromiseSettlement::TimedOut),
        p.view.deadline_at_ms,
        false,
        Some(BY_DEADLINE),
        now,
    )
    .await?;
    requeue_if_parked(tx, run, WaitKind::Promise, name, now).await?;
    Ok(true)
}

/// The decided promise state of a context operation (create / await / peek), after writing the row.
async fn apply_context_decision(
    tx: &mut Tx,
    run: RunId,
    name: &str,
    requested: Option<i64>,
    create: bool,
    now: i64,
) -> Result<Option<PromiseSettlement>, TxError> {
    let existing = load_promise(tx, run, name).await?;
    if existing.is_none() && !create {
        return Ok(None);
    }
    match decide_await(existing.as_ref().map(|p| &p.view), requested, now) {
        AwaitDecision::Settled => {
            let p = existing.ok_or(ZaaminError::Corrupt {
                what: "promise_state",
            })?;
            if create {
                // Mark the row as known to the workflow (deadline of a settled row never changes).
                sqlx::query(
                    "UPDATE zaamin.promises SET created_by_run = TRUE WHERE run_id = $1 AND name = $2",
                )
                .bind(run.0)
                .bind(name)
                .execute(tx.conn())
                .await?;
            }
            Ok(p.settlement()?)
        }
        AwaitDecision::TimeOut { deadline_at_ms } => {
            write_promise(
                tx,
                run,
                name,
                Some(&PromiseSettlement::TimedOut),
                Some(deadline_at_ms),
                create,
                Some(BY_DEADLINE),
                now,
            )
            .await?;
            Ok(Some(PromiseSettlement::TimedOut))
        }
        AwaitDecision::Pending { deadline_at_ms } => {
            if create {
                write_promise(tx, run, name, None, deadline_at_ms, true, None, now).await?;
            }
            Ok(None)
        }
    }
}

/// Recorded output of a promise entry → settlement.
fn recorded<T: serde::de::DeserializeOwned>(
    output: Option<serde_json::Value>,
) -> Result<T, ZaaminError> {
    serde_json::from_value(output.unwrap_or(serde_json::Value::Null)).map_err(|_| {
        ZaaminError::Corrupt {
            what: "promise_entry",
        }
    })
}

/// Fenced `promise_create`: entry `completed` with `Option<PromiseSettlement>` as output and the effective deadline
/// in `wake_at_ms`; never parks. An existing entry answers what it recorded.
pub(crate) async fn create(
    tx: &mut Tx,
    lease: &LeaseToken,
    locals: &[NewEntry],
    entry: &NewEntry,
    deadline_at_ms: Option<i64>,
) -> Result<PromiseCreated, TxError> {
    let args = promise_args(entry, EntryKind::PromiseCreate);
    let f = fence_and_locals(tx, lease, locals, args).await?;
    let run = lease.run_id;
    if let Some(p) = prior_entry(tx, run, entry).await? {
        return Ok(PromiseCreated {
            settlement: recorded(p.output)?,
            deadline_at_ms: p.wake_at_ms,
        });
    }
    let stored = load_promise(tx, run, &entry.name)
        .await?
        .and_then(|p| p.view.deadline_at_ms);
    let deadline_at = state::merge_deadline(stored, deadline_at_ms);
    let settlement = apply_context_decision(tx, run, &entry.name, deadline_at, true, f.now).await?;
    let extra = EntryExtra {
        wake_at_ms: deadline_at,
        ..EntryExtra::default()
    };
    write_completed(tx, lease, entry, &settlement, &extra, f.now).await?;
    Ok(PromiseCreated {
        settlement,
        deadline_at_ms: deadline_at,
    })
}

/// Fenced `promise_peek`: entry `completed` with the current settlement; never parks, never creates.
pub(crate) async fn peek(
    tx: &mut Tx,
    lease: &LeaseToken,
    locals: &[NewEntry],
    entry: &NewEntry,
) -> Result<Option<PromiseSettlement>, TxError> {
    let args = promise_args(entry, EntryKind::PromisePeek);
    let f = fence_and_locals(tx, lease, locals, args).await?;
    let run = lease.run_id;
    if let Some(p) = prior_entry(tx, run, entry).await? {
        return Ok(recorded(p.output)?);
    }
    let s = apply_context_decision(tx, run, &entry.name, None, false, f.now).await?;
    write_completed(tx, lease, entry, &s, &EntryExtra::default(), f.now).await?;
    Ok(s)
}

/// Fenced `promise_await` (spec 01 §10.5).
pub(crate) async fn await_promise(
    tx: &mut Tx,
    lease: &LeaseToken,
    locals: &[NewEntry],
    entry: &NewEntry,
    deadline_at_ms: Option<i64>,
) -> Result<AwaitOutcome, TxError> {
    let args = promise_args(entry, EntryKind::PromiseAwait);
    let f = fence_and_locals(tx, lease, locals, args).await?;
    let run = lease.run_id;
    forbid_locks(tx, run).await?;
    let prior = prior_entry(tx, run, entry).await?;
    match &prior {
        Some(p) if p.state == EntryState::Completed => {
            return Ok(AwaitOutcome::Settled(recorded(p.output.clone())?));
        }
        Some(_) => {}
        None => {
            let waiting = NewEntry {
                state: EntryState::Waiting,
                output: None,
                ..entry.clone()
            };
            insert_entry(
                tx,
                run,
                lease.epoch,
                f.now,
                &waiting,
                &EntryExtra::default(),
            )
            .await?;
        }
    }
    match apply_context_decision(tx, run, &entry.name, deadline_at_ms, true, f.now).await? {
        Some(s) => {
            let out = rows::to_json("promise_entry", &s)?;
            update_entry(
                tx,
                run,
                entry.seq,
                EntryState::Completed,
                Some(&out),
                entry.attempt,
                &EntryExtra::default(),
                lease.epoch,
                f.now,
            )
            .await?;
            Ok(AwaitOutcome::Settled(s))
        }
        None if f.cancel_requested => Ok(AwaitOutcome::Cancelled),
        None => {
            let p = load_promise(tx, run, &entry.name).await?;
            let due = p.and_then(|p| p.view.deadline_at_ms);
            common::park(tx, lease, WaitKind::Promise, Some(&entry.name), due, f.now).await?;
            Ok(AwaitOutcome::Parked)
        }
    }
}

async fn write_completed(
    tx: &mut Tx,
    lease: &LeaseToken,
    entry: &NewEntry,
    s: &Option<PromiseSettlement>,
    extra: &EntryExtra,
    now: i64,
) -> Result<(), TxError> {
    let e = NewEntry {
        state: EntryState::Completed,
        output: Some(rows::to_json("promise_entry", s)?),
        ..entry.clone()
    };
    insert_entry(tx, lease.run_id, lease.epoch, now, &e, extra).await
}

/// `InvalidEntryTransition` when an entry of the wrong kind is handed to a kind-specific method (the rule
/// `MemJournal` applies too, [`zaamin_core::state::require_entry`]).
pub(crate) fn expect_kind(entry: &NewEntry, kind: EntryKind) -> Result<(), ZaaminError> {
    zaamin_core::state::require_entry(entry.kind, entry.state, kind, &[])
}

/// The argument checks of the fenced promise methods: the entry kind and the promise name.
fn promise_args(entry: &NewEntry, kind: EntryKind) -> Result<(), ZaaminError> {
    expect_kind(entry, kind)?;
    zaamin_core::limits::validate_op_name("promise_name", &entry.name)
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn recorded_outputs() {
        let s = Some(PromiseSettlement::Resolved(json!(1)));
        let v = serde_json::to_value(&s).unwrap();
        assert_eq!(recorded::<Option<PromiseSettlement>>(Some(v)).unwrap(), s);
        assert_eq!(recorded::<Option<PromiseSettlement>>(None).unwrap(), None);
        assert!(recorded::<PromiseSettlement>(None).is_err());
    }

    #[test]
    fn kind_check() {
        let e = NewEntry {
            seq: 4,
            kind: EntryKind::PromiseAwait,
            name: "p".into(),
            input_hash: [0; 32],
            state: EntryState::Waiting,
            output: None,
            attempt: 0,
        };
        assert!(expect_kind(&e, EntryKind::PromiseAwait).is_ok());
        assert_eq!(
            expect_kind(&e, EntryKind::PromiseCreate),
            Err(ZaaminError::InvalidEntryTransition)
        );
        assert_eq!(promise_args(&e, EntryKind::PromiseAwait), Ok(()));
        let unnamed = NewEntry {
            name: String::new(),
            ..e.clone()
        };
        assert_eq!(
            promise_args(&unnamed, EntryKind::PromiseAwait),
            Err(ZaaminError::InvalidName {
                what: "promise_name"
            })
        );
        let row = PromiseRow {
            view: PromiseView {
                state: PromiseState::TimedOut,
                value_digest: None,
                deadline_at_ms: None,
            },
            value: None,
        };
        assert_eq!(row.settlement().unwrap(), Some(PromiseSettlement::TimedOut));
    }
}
