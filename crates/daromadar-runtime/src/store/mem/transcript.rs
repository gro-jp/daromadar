//! Spec 13's `TranscriptStore` methods on [`MemControlStore`] (spec 13 §6.3, §9.2, §12, §13; spec 12 §11.5, §12).
//!
//! Each method has its trait's signature and runs as an inherent method until the `impl TranscriptStore for
//! MemControlStore` block lands (the table in [`super::control`]). Every write runs in [`MemControlStore::transact`].
//!
//! Rules:
//! - `seq` is gapless per run: a write takes the next numbers after `runs.last_message_seq` and raises it, under the
//!   state lock (the run lock of spec 13 §9.2). [`message_row`] checks a new row as PostgreSQL does: its `CHECK`s by
//!   name, then its unique keys (`AlreadyExists { entity: "messages" }`), then its foreign keys. An empty
//!   `append_messages` writes no row and still commits its `Emit`: spec 13 §13 appends the `Emit` of every method
//!   that has one, and only a replay skips it.
//! - `put_turn_input` stores one `turn_input` row per `(run, turn_no)`: the message must be of kind `turn_input` and,
//!   if it names a turn, of `turn_no` (else the input rule `Constraint { name: "put_turn_input" }`,
//!   [`PUT_TURN_INPUT_RULE`]). In the same
//!   transaction it reports the listed receipts: each listed call of the run that still owes its receipt
//!   (`receipt_required AND receipt_turn_no IS NULL`) gets `receipt_turn_no = turn_no` and a new `change_seq` (spec
//!   13 §13); other ids are left as they are. A replay returns the first row without its `Emit`; when the newest
//!   attempt of `turn_no` ended `not_started`, it reports that row's own receipts again: those of its content's
//!   [`TURN_INPUT_RECEIPTS_KEY`] list that still owe and carry no owner annotation later than the row (spec 13 §12).
//! - `put_summary` stores one `summary` row per covered range; a replay returns it without its `Emit`. The message
//!   must be of kind `summary` (else `Constraint { name: "put_summary" }`, [`PUT_SUMMARY_RULE`]).
//! - `redact_message` replaces the content with [`redacted_content`], sets `redacted_at_ms` and `redaction_reason`
//!   and raises `redaction_no` by one; it can be repeated, and `content_digest` stays. It is the only path that
//!   changes a stored row's content, so every content change takes `redaction_no + 1` (spec 13 §6.3's guard).

use std::collections::BTreeSet;

use daromadar_types::{CallId, EpochMs, RunId};
use serde_json::Value;

use super::control::Planned;
use super::runs::bump;
use super::tenancy::{chars_in, check, constraint, not_found};
use super::{MemControlStore, MemState};
use crate::store::conventions::{
    PUT_SUMMARY_RULE, PUT_TURN_INPUT_RULE, TURN_INPUT_RECEIPTS_KEY, redacted_content,
};
use crate::store::{
    AttemptOutcome, AttemptState, Created, Emit, MessageKind, MessageRecord, MessageRef,
    NewMessage, RunRecord, StoreError, StoreResult,
};

/// The `messages` row `m` becomes at `seq` of `run`, checked as PostgreSQL checks the insert: first the `CHECK`s in
/// constraint-name order, then the unique keys against the stored rows and the rows of the same write already
/// accepted (`accepted`), then the foreign keys in the order the migrations create them. `covers` is the summary
/// range (`put_summary` only). The role is the kind's ([`MessageKind::role`]), so `messages_check2` always holds.
pub(crate) fn message_row(
    st: &MemState,
    run: &RunRecord,
    accepted: &[MessageRecord],
    seq: u64,
    m: NewMessage,
    covers: Option<(u32, u32)>,
) -> StoreResult<MessageRecord> {
    let (from, to) = (covers.map(|c| c.0), covers.map(|c| c.1));
    check(&[
        (
            !matches!(m.kind, MessageKind::Question | MessageKind::Answer) || m.call_id.is_some(),
            "messages_check3",
        ),
        (
            m.kind != MessageKind::TurnInput || (m.turn_no.is_some() && m.turn_id.is_none()),
            "messages_check4",
        ),
        (
            (m.kind == MessageKind::Summary) == from.is_some(),
            "messages_check5",
        ),
        (covers.is_none_or(|(f, t)| f <= t), "messages_check7"),
        (
            !m.is_final || m.kind == MessageKind::AssistantText,
            "messages_check8",
        ),
        (m.content.is_object(), "messages_content_check"),
        (
            from.is_none_or(|f| f >= 1),
            "messages_covers_from_turn_check",
        ),
        (to.is_none_or(|t| t >= 1), "messages_covers_to_turn_check"),
        (m.turn_no.is_none_or(|n| n >= 1), "messages_turn_no_check"),
    ])?;
    let row = MessageRecord {
        workspace_id: run.workspace_id,
        run_id: run.run_id,
        seq,
        message_id: m.message_id,
        turn_no: m.turn_no,
        turn_id: m.turn_id,
        call_id: m.call_id,
        kind: m.kind,
        role: m.kind.role(),
        trust: m.trust,
        taint: m.taint,
        content: m.content,
        content_digest: m.content_digest,
        artifact_id: m.artifact_id,
        provider_id: m.provider_id,
        is_final: m.is_final,
        covers_from_turn: from,
        covers_to_turn: to,
        provider_visible: m.provider_visible,
        created_at_ms: m.created_at_ms,
        redacted_at_ms: None,
        redaction_reason: None,
        redaction_no: 0,
    };
    let clash = |o: &MessageRecord| {
        let same_run = o.run_id == row.run_id;
        (same_run && o.seq == row.seq)
            || o.message_id == row.message_id
            || (same_run
                && o.kind == row.kind
                && match row.kind {
                    MessageKind::TurnInput => o.turn_no == row.turn_no,
                    MessageKind::Summary => (o.covers_from_turn, o.covers_to_turn) == (from, to),
                    _ => false,
                })
            || (o.kind == row.kind
                && matches!(row.kind, MessageKind::Question | MessageKind::Answer)
                && o.call_id == row.call_id)
    };
    if st.messages.values().chain(accepted).any(clash) {
        return Err(StoreError::AlreadyExists { entity: "messages" });
    }
    let ws = row.workspace_id;
    if row.turn_id.is_some_and(|t| {
        !st.turns
            .get(&t)
            .is_some_and(|t| t.workspace_id == ws && t.run_id == row.run_id)
    }) {
        return Err(constraint("messages_workspace_id_run_id_turn_id_fkey"));
    }
    if row
        .artifact_id
        .is_some_and(|a| !st.artifacts.get(&a).is_some_and(|a| a.workspace_id == ws))
    {
        return Err(constraint("messages_workspace_id_artifact_id_fkey"));
    }
    if row
        .call_id
        .is_some_and(|c| !st.calls.get(&c).is_some_and(|c| c.workspace_id == ws))
    {
        return Err(constraint("messages_workspace_id_call_id_fkey"));
    }
    Ok(row)
}

/// The calls of `run` among `ids` (first occurrence of each) that still owe their receipt and pass `extra`, each with
/// the `change_seq` it takes from the run's counter (spec 13 §9.2), and the counter after them.
fn owed_receipts_to_report(
    st: &MemState,
    run: &RunRecord,
    ids: impl IntoIterator<Item = CallId>,
    extra: impl Fn(&crate::store::CallRecord) -> bool,
) -> StoreResult<(Vec<(CallId, u64)>, u64)> {
    let mut seen = BTreeSet::new();
    let mut marked = Vec::new();
    let mut change_seq = run.last_change_seq;
    for id in ids {
        if !seen.insert(id) {
            continue;
        }
        let owed = st.calls.get(&id).is_some_and(|c| {
            c.run_id == run.run_id && c.receipt_required && c.receipt_turn_no.is_none() && extra(c)
        });
        if owed {
            change_seq = bump(change_seq, 1)?;
            marked.push((id, change_seq));
        }
    }
    Ok((marked, change_seq))
}

/// The call ids of a stored `turn_input` row's reported receipts ([`TURN_INPUT_RECEIPTS_KEY`]).
fn reported_receipts(row: &MessageRecord) -> Vec<CallId> {
    row.content
        .get(TURN_INPUT_RECEIPTS_KEY)
        .and_then(Value::as_array)
        .map(|list| {
            list.iter()
                .filter_map(|r| r.get("call_id")?.as_str()?.parse().ok())
                .collect()
        })
        .unwrap_or_default()
}

/// Writes the receipt marks of [`owed_receipts_to_report`] and the run's new `last_change_seq`.
fn apply_receipts(
    st: &mut MemState,
    run: RunId,
    turn_no: u32,
    marked: &[(CallId, u64)],
    last: u64,
) {
    for (id, change_seq) in marked {
        if let Some(c) = st.calls.get_mut(id) {
            c.receipt_turn_no = Some(turn_no);
            c.change_seq = *change_seq;
        }
    }
    if let Some(r) = st.runs.get_mut(&run) {
        r.last_change_seq = last;
    }
}

#[allow(
    dead_code,
    reason = "inherent `TranscriptStore` methods; the trait impl that calls them lands with P13' (module docs)"
)]
impl MemControlStore {
    /// `TranscriptStore::append_messages`: gapless `seq` after `runs.last_message_seq`, one transaction; an empty
    /// list writes no row and commits its `Emit` (module docs).
    pub(crate) async fn append_messages(
        &self,
        run: RunId,
        m: Vec<NewMessage>,
        emit: Emit,
    ) -> StoreResult<Vec<MessageRef>> {
        let ws = self.run_ws(run)?;
        self.transact(ws, move |st| {
            let r = st.runs.get(&run).ok_or_else(|| not_found("run"))?;
            let mut rows: Vec<MessageRecord> = Vec::with_capacity(m.len());
            for msg in m {
                let seq = bump(r.last_message_seq, 1 + rows.len() as u64)?;
                let row = message_row(st, r, &rows, seq, msg, None)?;
                rows.push(row);
            }
            let refs = rows.iter().map(MessageRecord::message_ref).collect();
            let last = bump(r.last_message_seq, rows.len() as u64)?;
            Ok(Planned::write(refs, emit, move |st: &mut MemState| {
                for row in rows {
                    st.messages.insert((row.run_id, row.seq), row);
                }
                if let Some(r) = st.runs.get_mut(&run) {
                    r.last_message_seq = last;
                }
            }))
        })
    }

    /// `TranscriptStore::put_turn_input`: one `turn_input` row per `(run, turn_no)` and its receipts reported, one
    /// transaction (module docs).
    pub(crate) async fn put_turn_input(
        &self,
        run: RunId,
        turn_no: u32,
        m: NewMessage,
        receipts: Vec<CallId>,
        emit: Emit,
    ) -> StoreResult<Created<MessageRecord>> {
        let ws = self.run_ws(run)?;
        self.transact(ws, move |st| {
            let r = st.runs.get(&run).ok_or_else(|| not_found("run"))?;
            if let Some(found) = turn_input_row(st, run, turn_no) {
                return replay_turn_input(st, r, turn_no, found);
            }
            if m.kind != MessageKind::TurnInput || m.turn_no.is_some_and(|n| n != turn_no) {
                return Err(constraint(PUT_TURN_INPUT_RULE));
            }
            let m = NewMessage {
                turn_no: Some(turn_no),
                ..m
            };
            let seq = bump(r.last_message_seq, 1)?;
            let row = message_row(st, r, &[], seq, m, None)?;
            let (marked, last) = owed_receipts_to_report(st, r, receipts, |_| true)?;
            let out = row.clone();
            Ok(Planned::write(
                Created::Created(out),
                emit,
                move |st: &mut MemState| {
                    st.messages.insert((row.run_id, row.seq), row);
                    if let Some(r) = st.runs.get_mut(&run) {
                        r.last_message_seq = seq;
                    }
                    apply_receipts(st, run, turn_no, &marked, last);
                },
            ))
        })
    }

    /// `TranscriptStore::turn_input`.
    pub(crate) async fn turn_input(
        &self,
        run: RunId,
        turn_no: u32,
    ) -> StoreResult<Option<MessageRecord>> {
        Ok(turn_input_row(&self.state(), run, turn_no).cloned())
    }

    /// `TranscriptStore::put_summary`: one `summary` row per covered range (module docs).
    pub(crate) async fn put_summary(
        &self,
        run: RunId,
        covers: (u32, u32),
        m: NewMessage,
        emit: Emit,
    ) -> StoreResult<Created<MessageRecord>> {
        let ws = self.run_ws(run)?;
        self.transact(ws, move |st| {
            let r = st.runs.get(&run).ok_or_else(|| not_found("run"))?;
            let found = st.messages_after(run, 0).find(|o| {
                o.kind == MessageKind::Summary
                    && (o.covers_from_turn, o.covers_to_turn) == (Some(covers.0), Some(covers.1))
            });
            if let Some(found) = found {
                return Ok(Planned::nothing(Created::Existing(found.clone())));
            }
            if m.kind != MessageKind::Summary {
                return Err(constraint(PUT_SUMMARY_RULE));
            }
            let seq = bump(r.last_message_seq, 1)?;
            let row = message_row(st, r, &[], seq, m, Some(covers))?;
            let out = row.clone();
            Ok(Planned::write(
                Created::Created(out),
                emit,
                move |st: &mut MemState| {
                    st.messages.insert((row.run_id, row.seq), row);
                    if let Some(r) = st.runs.get_mut(&run) {
                        r.last_message_seq = seq;
                    }
                },
            ))
        })
    }

    /// `TranscriptStore::messages_since`: the rows of `run` with `seq > after_seq`, in order, at most `limit`.
    pub(crate) async fn messages_since(
        &self,
        run: RunId,
        after_seq: u64,
        limit: u32,
    ) -> StoreResult<Vec<MessageRecord>> {
        Ok(self
            .state()
            .messages_after(run, after_seq)
            .take(limit as usize)
            .cloned()
            .collect())
    }

    /// `TranscriptStore::redact_message`: [`redacted_content`], `redacted_at_ms = now`, `redaction_reason`,
    /// `redaction_no + 1`; repeatable. The reason has 1 to 1,000 characters (`messages_redaction_reason_check`).
    pub(crate) async fn redact_message(
        &self,
        run: RunId,
        seq: u64,
        reason: String,
        now: EpochMs,
        emit: Emit,
    ) -> StoreResult<()> {
        let ws = self.run_ws(run)?;
        self.transact(ws, move |st| {
            let row = st
                .messages
                .get(&(run, seq))
                .ok_or_else(|| not_found("message"))?;
            check(&[(
                chars_in(&reason, 1, 1_000),
                "messages_redaction_reason_check",
            )])?;
            let redaction_no = row
                .redaction_no
                .checked_add(1)
                .filter(|n| i32::try_from(*n).is_ok())
                .ok_or_else(|| StoreError::Backend {
                    sqlstate: super::runs::OUT_OF_RANGE_SQLSTATE.to_owned(),
                })?;
            Ok(Planned::write((), emit, move |st: &mut MemState| {
                if let Some(row) = st.messages.get_mut(&(run, seq)) {
                    row.content = redacted_content(&reason);
                    row.redacted_at_ms = Some(now);
                    row.redaction_reason = Some(reason);
                    row.redaction_no = redaction_no;
                }
            }))
        })
    }
}

/// The `turn_input` row of `(run, turn_no)` (`messages_one_turn_input`).
fn turn_input_row(st: &MemState, run: RunId, turn_no: u32) -> Option<&MessageRecord> {
    st.messages_after(run, 0)
        .find(|m| m.kind == MessageKind::TurnInput && m.turn_no == Some(turn_no))
}

/// The replay of `put_turn_input` (spec 13 §12): the stored row, and after a `not_started` newest attempt of its
/// turn the row's own receipts reported again (module docs). No `Emit` is applied.
fn replay_turn_input(
    st: &MemState,
    run: &RunRecord,
    turn_no: u32,
    found: &MessageRecord,
) -> StoreResult<Planned<Created<MessageRecord>>> {
    let row = found.clone();
    let newest = st
        .attempts(run.run_id, turn_no)
        .last()
        .map(|t| (t.state, t.outcome));
    if newest != Some((AttemptState::Finished, Some(AttemptOutcome::NotStarted))) {
        return Ok(Planned::nothing(Created::Existing(row)));
    }
    let created = row.created_at_ms;
    let (marked, last) = owed_receipts_to_report(st, run, reported_receipts(&row), |c| {
        c.owner_annotated_at_ms.is_none_or(|at| at <= created)
    })?;
    if marked.is_empty() {
        return Ok(Planned::nothing(Created::Existing(row)));
    }
    let run_id = run.run_id;
    Ok(Planned::write(
        Created::Existing(row),
        Emit::none(),
        move |st: &mut MemState| apply_receipts(st, run_id, turn_no, &marked, last),
    ))
}

#[cfg(test)]
mod tests {
    use daromadar_audit::NewAuditEvent;
    use daromadar_audit::payloads::{DataRedacted, PurgeReason, RedactedTable};
    use daromadar_types::{
        ArtifactId, MessageId, ProviderId, TaintSet, TrustLevel, TurnId, WorkspaceId,
    };
    use serde_json::json;

    use super::*;
    use crate::store::fixtures;
    use crate::store::mem::tenancy::testkit::*;
    use crate::store::{
        ArtifactRecord, ArtifactSensitivity, CallRecord, TurnRecord, artifact_path,
    };

    fn message(n: u128, kind: MessageKind) -> NewMessage {
        NewMessage {
            message_id: MessageId::from_uuid(uuid(0x2000 + n)),
            kind,
            trust: TrustLevel::Daemon,
            taint: TaintSet::EMPTY,
            content: json!({"text": format!("m{n}")}),
            content_digest: [u8::try_from(n % 256).unwrap(); 32],
            turn_no: None,
            turn_id: None,
            call_id: None,
            artifact_id: None,
            provider_id: None,
            is_final: false,
            provider_visible: true,
            created_at_ms: T0 + 10,
        }
    }

    fn turn_input(n: u128, turn_no: u32, receipts: &[CallId]) -> NewMessage {
        let listed: Vec<Value> = receipts
            .iter()
            .map(|c| json!({"call_id": c.to_string(), "line": "done"}))
            .collect();
        NewMessage {
            turn_no: Some(turn_no),
            content: json!({ TURN_INPUT_RECEIPTS_KEY: listed, "still_running": [] }),
            ..message(n, MessageKind::TurnInput)
        }
    }

    fn call_id(n: u128) -> CallId {
        CallId::from_uuid(uuid(0x5000 + n))
    }

    fn turn_id(n: u128) -> TurnId {
        TurnId::from_uuid(uuid(0x6000 + n))
    }

    fn redacted(row: u128) -> NewAuditEvent {
        NewAuditEvent {
            event: DataRedacted {
                table: RedactedTable::Messages,
                row_id: uuid(row),
                column: Some("content".into()),
                reason: PurgeReason::PersonalData,
                scan_id: None,
            }
            .into(),
            run_id: Some(run_id(1)),
            actor_id: Some(owner(1)),
        }
    }

    /// A store with run 1 of workspace 1, a turn row `turn_id(1)` (turn 1, attempt 1) and owed `done` calls 1 to 3
    /// of it, seeded as the turn and ledger packages write them.
    async fn store_with_calls() -> MemControlStore {
        let store = store().await;
        store
            .create_run(new_run(1, 1), vec![], Emit::none())
            .await
            .unwrap();
        store
            .create_run(new_run(1, 2), vec![], Emit::none())
            .await
            .unwrap();
        let mut st = store.state();
        let mut turn = fixtures::turn(run_id(1), turn_id(1), 1, 1);
        turn.workspace_id = ws(1);
        st.turns.insert(turn.turn_id, turn);
        for n in 1..=4 {
            let run = if n == 4 { run_id(2) } else { run_id(1) };
            let mut c = fixtures::call(call_id(n), run, turn_id(1), None);
            c.workspace_id = ws(1);
            c.receipt_required = true;
            c.change_seq = u64::try_from(n).unwrap();
            st.calls.insert(c.call_id, c);
        }
        st.runs.get_mut(&run_id(1)).unwrap().last_change_seq = 3;
        drop(st);
        store
    }

    fn call(store: &MemControlStore, n: u128) -> CallRecord {
        store.state().calls[&call_id(n)].clone()
    }

    fn violates(name: &str) -> StoreResult<()> {
        Err(constraint(name))
    }

    #[tokio::test]
    async fn append_messages_gapless_and_since() {
        let store = store().await;
        store
            .create_run(
                new_run(1, 1),
                vec![message(1, MessageKind::OwnerInput)],
                Emit::none(),
            )
            .await
            .unwrap();
        let refs = store
            .append_messages(
                run_id(1),
                vec![
                    message(2, MessageKind::Notice),
                    message(3, MessageKind::AssistantText),
                ],
                Emit::audit([ws_event(run_id(1))]),
            )
            .await
            .unwrap();
        assert_eq!(refs.iter().map(|r| r.seq).collect::<Vec<_>>(), [2, 3]);
        assert_eq!(refs[0].message_id, MessageId::from_uuid(uuid(0x2002)));
        let more = store
            .append_messages(
                run_id(1),
                vec![message(4, MessageKind::Notice)],
                Emit::none(),
            )
            .await
            .unwrap();
        assert_eq!(more[0].seq, 4);
        assert_eq!(
            store.run(ws(1), run_id(1)).await.unwrap().last_message_seq,
            4
        );
        let since = |after, limit| store.messages_since(run_id(1), after, limit);
        let seqs = |rows: Vec<MessageRecord>| rows.iter().map(|m| m.seq).collect::<Vec<_>>();
        assert_eq!(seqs(since(0, 10).await.unwrap()), [1, 2, 3, 4]);
        assert_eq!(seqs(since(2, 10).await.unwrap()), [3, 4]);
        assert_eq!(seqs(since(1, 2).await.unwrap()), [2, 3]);
        assert!(since(4, 10).await.unwrap().is_empty());
        assert!(
            store
                .messages_since(run_id(9), 0, 10)
                .await
                .unwrap()
                .is_empty()
        );
        // A refused row refuses the whole batch: no gap, no event.
        let bad = vec![
            message(5, MessageKind::Notice),
            message(2, MessageKind::Notice),
        ];
        assert_same!(
            store
                .append_messages(run_id(1), bad, Emit::audit([ws_event(run_id(1))]))
                .await
                .map(|_| ()),
            Err::<(), _>(StoreError::AlreadyExists { entity: "messages" })
        );
        assert_eq!(chain_types(&store, 1).await.len(), 2);
        // An empty batch is no replay: it writes no row and commits its Emit (spec 13 §13).
        assert!(
            store
                .append_messages(run_id(1), vec![], Emit::audit([ws_event(run_id(1))]))
                .await
                .unwrap()
                .is_empty()
        );
        assert_eq!(
            store.run(ws(1), run_id(1)).await.unwrap().last_message_seq,
            4
        );
        assert_eq!(
            chain_types(&store, 1).await,
            [
                "audit.chain_created",
                "run.status_changed",
                "run.status_changed"
            ]
        );
        let next = store
            .append_messages(
                run_id(1),
                vec![message(6, MessageKind::Notice)],
                Emit::none(),
            )
            .await
            .unwrap();
        assert_eq!(next[0].seq, 5, "gapless after a refused batch");
        assert_same!(
            store
                .append_messages(run_id(9), vec![], Emit::none())
                .await
                .map(|_| ()),
            Err::<(), _>(not_found("run"))
        );
    }

    #[tokio::test]
    async fn message_rows_follow_the_ddl() {
        let store = store_with_calls().await;
        {
            let mut st = store.state();
            let sha = [7; 32];
            let artifact = ArtifactRecord {
                artifact_id: ArtifactId::from_uuid(uuid(0x7001)),
                workspace_id: ws(2),
                run_id: None,
                source_call_id: None,
                sha256: sha,
                size_bytes: 1,
                mime: "text/plain".into(),
                path: artifact_path(&sha),
                sensitivity: ArtifactSensitivity::Normal,
                taint: TaintSet::EMPTY,
                label: None,
                created_at_ms: T0,
                expires_at_ms: None,
                deleted_at_ms: None,
            };
            st.artifacts.insert(artifact.artifact_id, artifact);
            let mut other = fixtures::turn(run_id(2), turn_id(2), 1, 1);
            other.workspace_id = ws(1);
            st.turns.insert(other.turn_id, other);
            let mut foreign = fixtures::call(call_id(9), run_id(2), turn_id(2), None);
            foreign.workspace_id = WorkspaceId::from_uuid(uuid(2));
            st.calls.insert(foreign.call_id, foreign);
        }
        let m = |kind| message(10, kind);
        let cases: Vec<(&str, NewMessage, StoreResult<()>)> = vec![
            (
                "question without call",
                m(MessageKind::Question),
                violates("messages_check3"),
            ),
            (
                "answer without call",
                m(MessageKind::Answer),
                violates("messages_check3"),
            ),
            (
                "turn input without turn_no",
                m(MessageKind::TurnInput),
                violates("messages_check4"),
            ),
            (
                "turn input with a turn",
                NewMessage {
                    turn_no: Some(1),
                    turn_id: Some(turn_id(1)),
                    ..m(MessageKind::TurnInput)
                },
                violates("messages_check4"),
            ),
            (
                "summary without covers",
                m(MessageKind::Summary),
                violates("messages_check5"),
            ),
            (
                "final notice",
                NewMessage {
                    is_final: true,
                    ..m(MessageKind::Notice)
                },
                violates("messages_check8"),
            ),
            (
                "content not an object",
                NewMessage {
                    content: json!([1]),
                    ..m(MessageKind::Notice)
                },
                violates("messages_content_check"),
            ),
            (
                "turn_no 0",
                NewMessage {
                    turn_no: Some(0),
                    ..m(MessageKind::Notice)
                },
                violates("messages_turn_no_check"),
            ),
            (
                "two CHECKs: the first by name",
                NewMessage {
                    is_final: true,
                    content: json!(1),
                    ..m(MessageKind::Question)
                },
                violates("messages_check3"),
            ),
            (
                "turn of another run",
                NewMessage {
                    turn_id: Some(turn_id(2)),
                    ..m(MessageKind::AssistantText)
                },
                violates("messages_workspace_id_run_id_turn_id_fkey"),
            ),
            (
                "unknown turn",
                NewMessage {
                    turn_id: Some(turn_id(8)),
                    ..m(MessageKind::AssistantText)
                },
                violates("messages_workspace_id_run_id_turn_id_fkey"),
            ),
            (
                "artifact of another workspace",
                NewMessage {
                    artifact_id: Some(ArtifactId::from_uuid(uuid(0x7001))),
                    ..m(MessageKind::Notice)
                },
                violates("messages_workspace_id_artifact_id_fkey"),
            ),
            (
                "call of another workspace",
                NewMessage {
                    call_id: Some(call_id(9)),
                    ..m(MessageKind::Question)
                },
                violates("messages_workspace_id_call_id_fkey"),
            ),
            (
                "unknown call",
                NewMessage {
                    call_id: Some(call_id(8)),
                    ..m(MessageKind::Answer)
                },
                violates("messages_workspace_id_call_id_fkey"),
            ),
        ];
        for (what, msg, want) in cases {
            assert_same!(
                store
                    .append_messages(run_id(1), vec![msg], Emit::none())
                    .await
                    .map(|_| ()),
                want,
                "{what}"
            );
        }
        // One question and one answer per call; a call of another run of the workspace is a valid reference.
        let q = NewMessage {
            call_id: Some(call_id(4)),
            ..message(11, MessageKind::Question)
        };
        let a = NewMessage {
            call_id: Some(call_id(4)),
            ..message(12, MessageKind::Answer)
        };
        store
            .append_messages(run_id(1), vec![q, a], Emit::none())
            .await
            .unwrap();
        let q2 = NewMessage {
            call_id: Some(call_id(4)),
            ..message(13, MessageKind::Question)
        };
        assert_same!(
            store
                .append_messages(run_id(1), vec![q2], Emit::none())
                .await
                .map(|_| ()),
            Err::<(), _>(StoreError::AlreadyExists { entity: "messages" })
        );
        let dup_in_batch = vec![
            message(14, MessageKind::Notice),
            message(14, MessageKind::Notice),
        ];
        assert_same!(
            store
                .append_messages(run_id(1), dup_in_batch, Emit::none())
                .await
                .map(|_| ()),
            Err::<(), _>(StoreError::AlreadyExists { entity: "messages" })
        );
        let row = NewMessage {
            turn_id: Some(turn_id(1)),
            turn_no: Some(1),
            is_final: true,
            provider_id: Some(ProviderId::claude()),
            ..message(15, MessageKind::AssistantText)
        };
        store
            .append_messages(run_id(1), vec![row], Emit::none())
            .await
            .unwrap();
        let stored = store
            .messages_since(run_id(1), 2, 1)
            .await
            .unwrap()
            .remove(0);
        assert_eq!(
            (stored.role, stored.is_final, stored.turn_id),
            (MessageKind::AssistantText.role(), true, Some(turn_id(1)))
        );
    }

    #[tokio::test]
    async fn turn_input_idempotent() {
        let store = store_with_calls().await;
        let receipts = [call_id(1), call_id(2), call_id(1), call_id(4), call_id(7)];
        let first = store
            .put_turn_input(
                run_id(1),
                1,
                turn_input(1, 1, &receipts[..2]),
                receipts.to_vec(),
                Emit::audit([ws_event(run_id(1))]),
            )
            .await
            .unwrap();
        assert!(first.is_created());
        let row = first.into_inner();
        assert_eq!(
            (row.seq, row.turn_no, row.kind),
            (1, Some(1), MessageKind::TurnInput)
        );
        // Each listed call of the run that owes is reported once, with a new change_seq; others stay as they are.
        assert_eq!(
            (call(&store, 1).receipt_turn_no, call(&store, 1).change_seq),
            (Some(1), 4)
        );
        assert_eq!(
            (call(&store, 2).receipt_turn_no, call(&store, 2).change_seq),
            (Some(1), 5)
        );
        assert_eq!(
            (call(&store, 3).receipt_turn_no, call(&store, 3).change_seq),
            (None, 3)
        );
        assert_eq!(
            call(&store, 4).receipt_turn_no,
            None,
            "a call of another run is not reported"
        );
        assert_eq!(
            store.run(ws(1), run_id(1)).await.unwrap().last_change_seq,
            5
        );
        // The second call returns the first row and marks nothing, also with other receipts and contents.
        let again = store
            .put_turn_input(
                run_id(1),
                1,
                turn_input(2, 1, &[call_id(3)]),
                vec![call_id(3)],
                Emit::audit([ws_event(run_id(1))]),
            )
            .await
            .unwrap();
        assert_eq!(again, Created::Existing(row.clone()));
        assert_eq!(call(&store, 3).receipt_turn_no, None);
        assert_eq!(store.turn_input(run_id(1), 1).await.unwrap(), Some(row));
        assert!(store.turn_input(run_id(1), 2).await.unwrap().is_none());
        assert_eq!(
            chain_types(&store, 1).await.len(),
            2,
            "one event: the replay applied none"
        );
        // A reported call is not reported by a later turn's input either.
        let second = store
            .put_turn_input(
                run_id(1),
                2,
                turn_input(3, 2, &[]),
                vec![call_id(1), call_id(3)],
                Emit::none(),
            )
            .await
            .unwrap();
        assert_eq!(second.get().seq, 2);
        assert_eq!(
            (
                call(&store, 1).receipt_turn_no,
                call(&store, 3).receipt_turn_no
            ),
            (Some(1), Some(2))
        );
    }

    #[tokio::test]
    async fn turn_input_rows_follow_the_ddl() {
        let store = store_with_calls().await;
        let refused: Vec<(&str, NewMessage, u32, StoreResult<()>)> = vec![
            (
                "not a turn input",
                NewMessage {
                    turn_no: Some(1),
                    ..message(1, MessageKind::Notice)
                },
                1,
                violates("put_turn_input"),
            ),
            (
                "another turn",
                turn_input(1, 2, &[]),
                1,
                violates("put_turn_input"),
            ),
            (
                "turn 0",
                NewMessage {
                    turn_no: None,
                    ..turn_input(1, 1, &[])
                },
                0,
                violates("messages_turn_no_check"),
            ),
            (
                "with a turn row",
                NewMessage {
                    turn_id: Some(turn_id(1)),
                    ..turn_input(1, 1, &[])
                },
                1,
                violates("messages_check4"),
            ),
        ];
        for (what, m, n, want) in refused {
            let got = store
                .put_turn_input(run_id(1), n, m, vec![call_id(1)], Emit::none())
                .await;
            assert_same!(got.map(|_| ()), want, "{what}");
        }
        assert_eq!(call(&store, 1).receipt_turn_no, None, "nothing reported");
        // A message without a turn_no takes the argument's.
        let row = store
            .put_turn_input(
                run_id(1),
                3,
                NewMessage {
                    turn_no: None,
                    ..turn_input(1, 1, &[])
                },
                vec![],
                Emit::none(),
            )
            .await
            .unwrap();
        assert_eq!(row.get().turn_no, Some(3));
        assert_same!(
            store
                .put_turn_input(run_id(9), 1, turn_input(2, 1, &[]), vec![], Emit::none())
                .await
                .map(|_| ()),
            Err::<(), _>(not_found("run"))
        );
    }

    /// Spec 13 Tests `turn_input_replay_after_not_started`, the transcript half: after a `not_started` attempt
    /// cleared the receipts (seeded here as `end_turn` leaves them), the replay reports the row's own receipts again,
    /// except one annotated after the row and one the row listed as still running. The end of attempt 2 is P13''s
    /// cross-group case.
    #[tokio::test]
    async fn turn_input_replay_after_not_started() {
        let store = store_with_calls().await;
        let listed = [call_id(1), call_id(2), call_id(3)];
        let row = store
            .put_turn_input(
                run_id(1),
                1,
                turn_input(1, 1, &listed[..2]),
                listed[..2].to_vec(),
                Emit::none(),
            )
            .await
            .unwrap()
            .into_inner();
        // A replay while the newest attempt is still starting reports nothing.
        assert!(matches!(
            store
                .put_turn_input(run_id(1), 1, turn_input(2, 1, &[]), vec![], Emit::none())
                .await
                .unwrap(),
            Created::Existing(_)
        ));
        {
            let mut st = store.state();
            let t = st.turns.get_mut(&turn_id(1)).unwrap();
            t.state = AttemptState::Finished;
            t.outcome = Some(AttemptOutcome::NotStarted);
            for n in [1, 2] {
                st.calls.get_mut(&call_id(n)).unwrap().receipt_turn_no = None;
            }
            // Call 2 is annotated after the row; call 3 owes but is not one of the row's receipts.
            let c2 = st.calls.get_mut(&call_id(2)).unwrap();
            c2.owner_annotation = Some(json!({"verdict": "happened"}));
            c2.owner_annotated_at_ms = Some(row.created_at_ms + 1);
        }
        let before = store.run(ws(1), run_id(1)).await.unwrap().last_change_seq;
        let replay = store
            .put_turn_input(
                run_id(1),
                1,
                turn_input(3, 1, &listed),
                listed.to_vec(),
                Emit::audit([ws_event(run_id(1))]),
            )
            .await
            .unwrap();
        assert_eq!(replay, Created::Existing(row.clone()));
        assert_eq!(
            (call(&store, 1).receipt_turn_no, call(&store, 1).change_seq),
            (Some(1), before + 1)
        );
        assert_eq!(
            call(&store, 2).receipt_turn_no,
            None,
            "annotated after the row: stays owed"
        );
        assert_eq!(
            call(&store, 3).receipt_turn_no,
            None,
            "not the row's receipt: stays owed"
        );
        assert_eq!(
            store.run(ws(1), run_id(1)).await.unwrap().last_change_seq,
            before + 1
        );
        assert_eq!(
            chain_types(&store, 1).await,
            ["audit.chain_created"],
            "a replay applies no Emit"
        );
        // A second replay finds nothing left to report; a call annotated no later than the row would be reported.
        store
            .put_turn_input(run_id(1), 1, turn_input(4, 1, &[]), vec![], Emit::none())
            .await
            .unwrap();
        assert_eq!(
            store.run(ws(1), run_id(1)).await.unwrap().last_change_seq,
            before + 1
        );
        store
            .state()
            .calls
            .get_mut(&call_id(2))
            .unwrap()
            .owner_annotated_at_ms = Some(row.created_at_ms);
        store
            .put_turn_input(run_id(1), 1, turn_input(5, 1, &[]), vec![], Emit::none())
            .await
            .unwrap();
        assert_eq!(call(&store, 2).receipt_turn_no, Some(1));
        // A newer attempt that is not `not_started` decides: nothing is reported again.
        {
            let mut st = store.state();
            st.calls.get_mut(&call_id(1)).unwrap().receipt_turn_no = None;
            let mut t2: TurnRecord = fixtures::turn(run_id(1), turn_id(3), 1, 2);
            t2.workspace_id = ws(1);
            st.turns.insert(t2.turn_id, t2);
        }
        store
            .put_turn_input(run_id(1), 1, turn_input(6, 1, &[]), vec![], Emit::none())
            .await
            .unwrap();
        assert_eq!(call(&store, 1).receipt_turn_no, None);
        // Content without a receipts list reports nothing.
        assert!(
            reported_receipts(&MessageRecord {
                content: json!({}),
                ..row.clone()
            })
            .is_empty()
        );
        let odd = json!({ TURN_INPUT_RECEIPTS_KEY: [{"call_id": 1}, {"line": "x"}, {"call_id": "nope"}] });
        assert!(
            reported_receipts(&MessageRecord {
                content: odd,
                ..row
            })
            .is_empty()
        );
    }

    #[tokio::test]
    async fn summary_rows_one_per_covered_range() {
        let store = store_with_calls().await;
        let summary = |n| NewMessage {
            taint: TaintSet::WEB,
            ..message(n, MessageKind::Summary)
        };
        let first = store
            .put_summary(
                run_id(1),
                (1, 3),
                summary(1),
                Emit::audit([ws_event(run_id(1))]),
            )
            .await
            .unwrap();
        let row = first.into_inner();
        assert_eq!(
            (row.covers_from_turn, row.covers_to_turn, row.role),
            (Some(1), Some(3), MessageKind::Summary.role())
        );
        let again = store
            .put_summary(
                run_id(1),
                (1, 3),
                summary(2),
                Emit::audit([ws_event(run_id(1))]),
            )
            .await
            .unwrap();
        assert_eq!(again, Created::Existing(row));
        assert_eq!(chain_types(&store, 1).await.len(), 2);
        assert!(
            store
                .put_summary(run_id(1), (1, 4), summary(3), Emit::none())
                .await
                .unwrap()
                .is_created()
        );
        let refused: Vec<((u32, u32), NewMessage, &str)> = vec![
            ((5, 6), message(4, MessageKind::Notice), "put_summary"),
            ((6, 5), summary(4), "messages_check7"),
            ((0, 2), summary(4), "messages_covers_from_turn_check"),
        ];
        for (covers, m, name) in refused {
            assert_same!(
                store
                    .put_summary(run_id(1), covers, m, Emit::none())
                    .await
                    .map(|_| ()),
                violates(name),
                "{name}"
            );
        }
        assert_eq!(
            store.run(ws(1), run_id(1)).await.unwrap().last_message_seq,
            2
        );
        assert_same!(
            store
                .put_summary(run_id(9), (1, 1), summary(5), Emit::none())
                .await
                .map(|_| ()),
            Err::<(), _>(not_found("run"))
        );
    }

    #[tokio::test]
    async fn redact_message_keeps_digest_and_increments_redaction_no() {
        let store = store().await;
        store
            .create_run(
                new_run(1, 1),
                vec![message(1, MessageKind::OwnerInput)],
                Emit::none(),
            )
            .await
            .unwrap();
        let before = store
            .messages_since(run_id(1), 0, 1)
            .await
            .unwrap()
            .remove(0);
        store
            .redact_message(
                run_id(1),
                1,
                "personal_data".into(),
                T0 + 5,
                Emit::audit([redacted(1)]),
            )
            .await
            .unwrap();
        let after = store
            .messages_since(run_id(1), 0, 1)
            .await
            .unwrap()
            .remove(0);
        assert_eq!(after.content, json!({"text": "[redacted: personal_data]"}));
        assert_eq!(
            (
                after.redacted_at_ms,
                after.redaction_reason.as_deref(),
                after.redaction_no
            ),
            (Some(T0 + 5), Some("personal_data"), 1)
        );
        assert_eq!(after.content_digest, before.content_digest);
        let identity = |m: &MessageRecord| {
            (
                m.seq,
                m.message_id,
                m.kind,
                m.role,
                m.trust,
                m.taint,
                m.created_at_ms,
                m.turn_no,
            )
        };
        assert_eq!(identity(&after), identity(&before));
        assert_eq!(
            chain_types(&store, 1).await,
            ["audit.chain_created", "data.redacted"]
        );
        assert_same!(
            store
                .redact_message(run_id(1), 2, "x".into(), T0, Emit::none())
                .await,
            Err::<(), _>(not_found("message"))
        );
        assert_same!(
            store
                .redact_message(run_id(9), 1, "x".into(), T0, Emit::none())
                .await,
            Err::<(), _>(not_found("run"))
        );
    }

    /// Spec 13 Tests `second_redaction_succeeds` (the message part; tool calls and notifications are their packages').
    #[tokio::test]
    async fn second_redaction_succeeds() {
        let store = store().await;
        store
            .create_run(
                new_run(1, 1),
                vec![message(1, MessageKind::OwnerInput)],
                Emit::none(),
            )
            .await
            .unwrap();
        let digest = store.messages_since(run_id(1), 0, 1).await.unwrap()[0].content_digest;
        store
            .redact_message(run_id(1), 1, "personal_data".into(), T0 + 5, Emit::none())
            .await
            .unwrap();
        store
            .redact_message(
                run_id(1),
                1,
                "leaked_secret".into(),
                T0 + 6,
                Emit::audit([redacted(1)]),
            )
            .await
            .unwrap();
        let row = store
            .messages_since(run_id(1), 0, 1)
            .await
            .unwrap()
            .remove(0);
        assert_eq!(
            (
                row.redaction_no,
                row.redacted_at_ms,
                row.redaction_reason.as_deref()
            ),
            (2, Some(T0 + 6), Some("leaked_secret"))
        );
        assert_eq!(row.content, redacted_content("leaked_secret"));
        assert_eq!(row.content_digest, digest);
    }

    /// Spec 13 Tests `redaction_without_increment_rejected`, as far as the mem store goes: it has no write that
    /// changes a stored message's content except `redact_message`, which always takes `redaction_no + 1`, refuses a
    /// reason outside 1 to 1,000 characters and writes nothing then. The direct `UPDATE` half is the PostgreSQL guard
    /// trigger's (`guard_triggers`).
    #[tokio::test]
    async fn redaction_without_increment_rejected() {
        let store = store().await;
        store
            .create_run(
                new_run(1, 1),
                vec![message(1, MessageKind::OwnerInput)],
                Emit::none(),
            )
            .await
            .unwrap();
        for reason in [String::new(), "é".repeat(1_001)] {
            assert_same!(
                store
                    .redact_message(run_id(1), 1, reason, T0, Emit::audit([redacted(1)]))
                    .await,
                violates("messages_redaction_reason_check")
            );
        }
        let row = store
            .messages_since(run_id(1), 0, 1)
            .await
            .unwrap()
            .remove(0);
        assert_eq!(
            (row.redaction_no, row.redacted_at_ms, row.redaction_reason),
            (0, None, None)
        );
        assert_eq!(chain_types(&store, 1).await.len(), 1);
        store
            .redact_message(run_id(1), 1, "é".repeat(1_000), T0, Emit::none())
            .await
            .unwrap();
        store
            .state()
            .messages
            .get_mut(&(run_id(1), 1))
            .unwrap()
            .redaction_no = u32::try_from(i32::MAX).unwrap();
        assert_same!(
            store
                .redact_message(run_id(1), 1, "again".into(), T0, Emit::none())
                .await,
            Err::<(), _>(StoreError::Backend {
                sqlstate: "22003".into()
            })
        );
    }
}
