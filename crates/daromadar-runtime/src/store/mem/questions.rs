//! The `ask_user` questions of `NotificationStore` on [`MemControlStore`] (spec 13 §6.5, §7.3, §12, §13; spec 12
//! §8.1): `record_question`, `question_of_turn`, `answer_question`, `settle_question`, `open_questions` and the
//! promise reconciler's two methods.
//!
//! A question is one `notifications` row (kind `question`, `source_call_id` = the `ask_user` call) and one
//! `messages` row (kind `question`, `call_id` = the same call), written by `record_question` together with the
//! pause of an in-turn call's attempt and the call's own `executing → done`. A turn has at most one question,
//! decided under the run lock. The answer is a `messages` row of kind `answer` whose `seq` the question stores.
//!
//! The methods are inherent and crate-private, with the trait's signatures; the `impl NotificationStore for
//! MemControlStore` that delegates to them lands with the contract cases. A question whose call does not belong to
//! the attempt the input names is refused as `record_question_turn` (an input rule without a column constraint).

use daromadar_types::{EpochMs, NotificationId, RunId, TaintSet, TrustLevel, WorkspaceId};
use serde_json::{Map, Value};

use super::MemState;
use super::control::{MemControlStore, Planned};
use super::turns::{constraint, ms, next_change_seq, not_found, paused, run_row};
use crate::ledger::CallState;
use crate::store::error::{StoreError, StoreResult};
use crate::store::{
    AnswerOutcome, AnswerQuestion, CallRecord, Emit, ExecutingFrom, MessageKind, MessageRecord,
    NewQuestion, NotificationKind, NotificationRecord, NotificationTrust, PauseReason,
    QuestionInsert, QuestionSettlement, ReadState, ResponseState, Severity,
};

/// The question of `(run, turn_no)`: the `question` row whose source call has that turn number (spec 12 §9.1).
fn turn_question(st: &MemState, run: RunId, turn_no: u32) -> Option<&NotificationRecord> {
    st.notifications.values().find(|n| {
        n.kind == NotificationKind::Question
            && n.run_id == Some(run)
            && n.source_call_id
                .and_then(|c| st.calls.get(&c))
                .is_some_and(|c| c.turn_no == turn_no)
    })
}

/// A question row, or `NotFound { entity: "notification" }`.
fn question_row(st: &MemState, id: NotificationId) -> StoreResult<&NotificationRecord> {
    st.notifications
        .get(&id)
        .filter(|n| n.kind == NotificationKind::Question)
        .ok_or_else(|| not_found("notification"))
}

/// The INV-12 label of a row written for a run with this taint (spec 12 §8.1, spec 13 §6.5).
fn label(taint: TaintSet) -> (NotificationTrust, TrustLevel) {
    if taint.is_empty() {
        (NotificationTrust::Daemon, TrustLevel::Daemon)
    } else {
        (NotificationTrust::Untrusted, TrustLevel::Untrusted)
    }
}

/// The checks of a new question's two rows that its input can break, in PostgreSQL's statement order: the
/// notification's `CHECK`s (name order) and primary key, then the message's `CHECK` and unique id.
fn check_question(st: &MemState, q: &NewQuestion) -> StoreResult<()> {
    if q.text.chars().count() > 20_000 {
        return Err(constraint("notifications_body_check"));
    }
    if !(1..=300).contains(&q.title.chars().count()) {
        return Err(constraint("notifications_title_check"));
    }
    if st.notifications.contains_key(&q.id) {
        return Err(StoreError::AlreadyExists {
            entity: "notifications",
        });
    }
    if !q.content.is_object() {
        return Err(constraint("messages_content_check"));
    }
    if st.messages.values().any(|m| m.message_id == q.message_id) {
        return Err(StoreError::AlreadyExists { entity: "messages" });
    }
    Ok(())
}

#[allow(
    dead_code,
    reason = "the NotificationStore impl that delegates to these lands with the contract cases (M2 plan, P06b decision)"
)]
impl MemControlStore {
    /// `NotificationStore::record_question` (spec 12 §8.1, spec 13 §13). Under the run lock, first match wins: a
    /// question of this source call → `Existing`; a terminal run → `Closed`; a question of the call's `(run_id,
    /// turn_no)` → `TurnHasQuestion`; a call that is not `executing` → `StaleState { entity: "call" }`. Otherwise,
    /// one transaction: the question (trust and `source_taint` from `runs.taint`, deadline from the store clock),
    /// its message, the pause of an in-turn call's open attempt (`user_question` unless a reason is stored) and the
    /// call's `executing → done` with `q.result`; a call that `exec:{id}` admitted leaves its turn alone and owes a
    /// receipt.
    pub(crate) async fn record_question(
        &self,
        q: NewQuestion,
        emit: Emit,
    ) -> StoreResult<QuestionInsert> {
        let ws = run_row(&self.state(), q.run_id)?.workspace_id;
        let db_now = self.store_now_ms();
        self.transact(ws, move |st| {
            let run = run_row(st, q.run_id)?;
            let call = st
                .calls
                .get(&q.source_call_id)
                .filter(|c| c.run_id == q.run_id)
                .ok_or_else(|| not_found("call"))?;
            let replay = st.notifications.values().find(|n| {
                n.kind == NotificationKind::Question && n.source_call_id == Some(call.call_id)
            });
            if let Some(existing) = replay {
                return Ok(Planned::nothing(QuestionInsert::Existing(existing.clone())));
            }
            if run.status.is_terminal() {
                return Err(StoreError::Closed);
            }
            if let Some(other) = turn_question(st, q.run_id, call.turn_no) {
                return Ok(Planned::nothing(QuestionInsert::TurnHasQuestion(
                    other.notification_id,
                )));
            }
            if call.state != CallState::Executing {
                return Err(StoreError::stale(
                    "call",
                    &["executing"],
                    call.state.as_str(),
                ));
            }
            if q.turn_id != call.turn_id {
                return Err(constraint("record_question_turn"));
            }
            check_question(st, &q)?;
            let mut run = run.clone();
            let (trust, message_trust) = label(run.taint);
            let in_turn = call.executing_from == Some(ExecutingFrom::Allowed);
            let attempt = st.turns.get(&call.turn_id);
            let mut pause = attempt
                .filter(|_| in_turn)
                .and_then(|t| paused(t, PauseReason::UserQuestion, q.now));
            if let Some(turn) = &mut pause {
                turn.change_seq = next_change_seq(&mut run);
            }
            let done = CallRecord {
                state: CallState::Done,
                result: Some(q.result),
                result_trust: Some(TrustLevel::TrustedTool),
                is_error: Some(false),
                execution_ms: call
                    .executing_at_ms
                    .map(|at| u64::try_from(q.now.saturating_sub(at)).unwrap_or(0)),
                receipt_required: call.receipt_required || !in_turn,
                finished_at_ms: Some(q.now),
                change_seq: next_change_seq(&mut run),
                ..call.clone()
            };
            run.last_message_seq = run.last_message_seq.saturating_add(1);
            let message = MessageRecord {
                workspace_id: ws,
                run_id: q.run_id,
                seq: run.last_message_seq,
                message_id: q.message_id,
                turn_no: Some(call.turn_no),
                turn_id: Some(call.turn_id),
                call_id: Some(call.call_id),
                kind: MessageKind::Question,
                role: MessageKind::Question.role(),
                trust: message_trust,
                taint: run.taint,
                content: q.content,
                content_digest: q.content_digest,
                artifact_id: None,
                provider_id: attempt.map(|t| t.provider_id.clone()),
                is_final: false,
                covers_from_turn: None,
                covers_to_turn: None,
                provider_visible: true,
                created_at_ms: q.now,
                redacted_at_ms: None,
                redaction_reason: None,
                redaction_no: 0,
            };
            let question = NotificationRecord {
                notification_id: q.id,
                workspace_id: ws,
                recipient_actor_id: run.actor_id,
                run_id: Some(q.run_id),
                kind: NotificationKind::Question,
                severity: Severity::ActionRequired,
                trust,
                source_taint: run.taint,
                title: q.title,
                body: q.text,
                options: q.options,
                r#ref: Value::Object(Map::new()),
                source_call_id: Some(call.call_id),
                read_state: ReadState::Unread,
                response_state: Some(ResponseState::Open),
                response_message_seq: None,
                responded_by_actor_id: None,
                deadline_ms: q.ttl_ms.map(|ttl| db_now.saturating_add(ms(ttl))),
                promise_resolved_at_ms: None,
                created_at_ms: q.now,
                read_at_ms: None,
                responded_at_ms: None,
                redacted_at_ms: None,
                redaction_reason: None,
                redaction_no: 0,
            };
            let created = QuestionInsert::Created(question.clone());
            Ok(Planned::write(created, emit, move |st: &mut MemState| {
                if let Some(turn) = pause {
                    st.turns.insert(turn.turn_id, turn);
                }
                st.calls.insert(done.call_id, done);
                st.messages.insert((message.run_id, message.seq), message);
                st.notifications.insert(question.notification_id, question);
                st.runs.insert(run.run_id, run);
            }))
        })
    }

    /// `NotificationStore::question_of_turn`: the question whose source call has this `(run_id, turn_no)`,
    /// whatever its state.
    pub(crate) async fn question_of_turn(
        &self,
        run: RunId,
        turn_no: u32,
    ) -> StoreResult<Option<NotificationRecord>> {
        Ok(turn_question(&self.state(), run, turn_no).cloned())
    }

    /// `NotificationStore::answer_question` (spec 12 §8.1, spec 13 §13). The workspace's enabled owner only
    /// (`Forbidden`); an answered question → `AlreadyAnswered` with the first answer; a question no longer open →
    /// `Closed` with its state; an open one of a terminal run → `Closed` with the run's status; past its deadline by
    /// the store clock → `Closed { state: "expired" }` (the expiry itself is `settle_question`'s). Otherwise one
    /// transaction: the `answer` message, `runs.last_message_seq`, the question `answered`, and `emit`.
    pub(crate) async fn answer_question(
        &self,
        a: AnswerQuestion,
        emit: Emit,
    ) -> StoreResult<AnswerOutcome> {
        let db_now = self.store_now_ms();
        self.transact(a.workspace, move |st| {
            let q = question_row(st, a.question)?;
            if q.workspace_id != a.workspace {
                return Err(not_found("notification"));
            }
            let owner = st
                .actors
                .get(&a.actor)
                .is_some_and(|x| x.workspace_id == a.workspace && x.is_enabled_owner());
            if !owner {
                return Err(StoreError::Forbidden {
                    reason: "not the owner",
                });
            }
            let run = run_row(st, q.run_id.ok_or_else(|| not_found("run"))?)?;
            match q.response_state {
                Some(ResponseState::Open) => {}
                Some(ResponseState::Answered) => {
                    let first = q
                        .response_message_seq
                        .and_then(|seq| st.messages.get(&(run.run_id, seq)))
                        .ok_or_else(|| not_found("message"))?;
                    return Ok(Planned::nothing(AnswerOutcome::AlreadyAnswered {
                        message: first.message_ref(),
                    }));
                }
                Some(other) => {
                    return Ok(Planned::nothing(AnswerOutcome::Closed {
                        state: other.as_str().to_owned(),
                    }));
                }
                None => return Err(not_found("notification")),
            }
            if run.status.is_terminal() {
                return Ok(Planned::nothing(AnswerOutcome::Closed {
                    state: run.status.as_str().to_owned(),
                }));
            }
            if q.deadline_ms.is_some_and(|d| db_now >= d) {
                return Ok(Planned::nothing(AnswerOutcome::Closed {
                    state: ResponseState::Expired.as_str().to_owned(),
                }));
            }
            if !a.content.is_object() {
                return Err(constraint("messages_content_check"));
            }
            if st.messages.values().any(|m| m.message_id == a.message_id) {
                return Err(StoreError::AlreadyExists { entity: "messages" });
            }
            let mut run = run.clone();
            run.last_message_seq = run.last_message_seq.saturating_add(1);
            let message = MessageRecord {
                workspace_id: a.workspace,
                run_id: run.run_id,
                seq: run.last_message_seq,
                message_id: a.message_id,
                turn_no: None,
                turn_id: None,
                call_id: q.source_call_id,
                kind: MessageKind::Answer,
                role: MessageKind::Answer.role(),
                trust: TrustLevel::Owner,
                taint: TaintSet::EMPTY,
                content: a.content,
                content_digest: a.content_digest,
                artifact_id: None,
                provider_id: None,
                is_final: false,
                covers_from_turn: None,
                covers_to_turn: None,
                provider_visible: true,
                created_at_ms: a.now,
                redacted_at_ms: None,
                redaction_reason: None,
                redaction_no: 0,
            };
            if message.call_id.is_none() {
                return Err(constraint("messages_check3"));
            }
            let answered = NotificationRecord {
                response_state: Some(ResponseState::Answered),
                response_message_seq: Some(message.seq),
                responded_by_actor_id: Some(a.actor),
                responded_at_ms: Some(a.now),
                ..q.clone()
            };
            let outcome = AnswerOutcome::Answered {
                message: message.message_ref(),
            };
            Ok(Planned::write(outcome, emit, move |st: &mut MemState| {
                st.messages.insert((message.run_id, message.seq), message);
                st.notifications.insert(answered.notification_id, answered);
                st.runs.insert(run.run_id, run);
            }))
        })
    }

    /// `NotificationStore::settle_question`: `open → expired` or `open → cancelled` with `responded_at_ms = now` and
    /// `emit`; already in the target state → a replay that writes nothing and applies no `emit`; any other state →
    /// `StaleState { entity: "question" }`.
    pub(crate) async fn settle_question(
        &self,
        id: NotificationId,
        s: QuestionSettlement,
        now: EpochMs,
        emit: Emit,
    ) -> StoreResult<NotificationRecord> {
        let ws = question_row(&self.state(), id)?.workspace_id;
        self.transact(ws, move |st| {
            let q = question_row(st, id)?;
            let target = match s {
                QuestionSettlement::Expired => ResponseState::Expired,
                QuestionSettlement::Cancelled => ResponseState::Cancelled,
            };
            if q.response_state == Some(target) {
                return Ok(Planned::nothing(q.clone()));
            }
            if q.response_state != Some(ResponseState::Open) {
                let actual = q.response_state.map_or("none", ResponseState::as_str);
                return Err(StoreError::stale("question", &["open"], actual));
            }
            let settled = NotificationRecord {
                response_state: Some(target),
                responded_at_ms: Some(now),
                ..q.clone()
            };
            let stored = settled.clone();
            Ok(Planned::write(settled, emit, move |st: &mut MemState| {
                st.notifications.insert(stored.notification_id, stored);
            }))
        })
    }

    /// `NotificationStore::open_questions`: the workspace's `open` questions, oldest first (index
    /// `notifications_open_q`).
    pub(crate) async fn open_questions(
        &self,
        ws: WorkspaceId,
    ) -> StoreResult<Vec<NotificationRecord>> {
        let st = self.state();
        let mut rows: Vec<NotificationRecord> = st
            .notifications
            .values()
            .filter(|n| n.workspace_id == ws && n.response_state == Some(ResponseState::Open))
            .cloned()
            .collect();
        rows.sort_by_key(|n| (n.created_at_ms, n.notification_id));
        Ok(rows)
    }

    /// `NotificationStore::questions_unresolved_promises`: settled questions (answered, expired, cancelled) whose
    /// `promise_resolved_at_ms` is NULL, by `responded_at_ms` (index `notifications_unsynced`), at most `limit`.
    pub(crate) async fn questions_unresolved_promises(
        &self,
        limit: u32,
    ) -> StoreResult<Vec<NotificationRecord>> {
        let st = self.state();
        let mut rows: Vec<NotificationRecord> = st
            .notifications
            .values()
            .filter(|n| {
                n.promise_resolved_at_ms.is_none()
                    && n.response_state.is_some_and(|s| s != ResponseState::Open)
            })
            .cloned()
            .collect();
        rows.sort_by_key(|n| (n.responded_at_ms, n.notification_id));
        rows.truncate(usize::try_from(limit).unwrap_or(usize::MAX));
        Ok(rows)
    }

    /// `NotificationStore::mark_question_promise_resolved`: sets `promise_resolved_at_ms = now` once; a second call
    /// is a no-op. A question that is still open (or a row that is no question) → `notifications_check8`.
    pub(crate) async fn mark_question_promise_resolved(
        &self,
        id: NotificationId,
        now: EpochMs,
    ) -> StoreResult<()> {
        let mut st = self.state();
        let row = st
            .notifications
            .get_mut(&id)
            .ok_or_else(|| not_found("notification"))?;
        if row.promise_resolved_at_ms.is_some() {
            return Ok(());
        }
        if !row.response_state.is_some_and(|s| s != ResponseState::Open) {
            return Err(constraint("notifications_check8"));
        }
        row.promise_resolved_at_ms = Some(now);
        Ok(())
    }
}

#[cfg(test)]
mod tests;
