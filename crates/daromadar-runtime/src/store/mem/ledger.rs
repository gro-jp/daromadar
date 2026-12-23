//! The call ledger of [`MemControlStore`] (spec 13 §6.4, §7.1, §9, §13; spec 12 §5, §6.2, §7.5): the methods of
//! `LedgerStore`, written as inherent methods with the trait's signatures (the thin `impl LedgerStore` and the
//! contract run arrive with the package that completes `ControlStore`, see [`control`](super::control)).
//!
//! Every write runs in one transaction of [`MemControlStore::transact_mut`]: the plan reads the tables and checks
//! every rule under the state lock, the `Emit` rows are checked, `Emit.audit` is appended, and only then is the change
//! written. A plan gets the tables mutably because the claiming transaction of an `executing` marker reads spec 07's
//! grant state (its basis check and the once-grant consumption, which commit together with the marker); a plan writes
//! nothing itself.
//!
//! Rules, in the order the PostgreSQL store applies them:
//! - `insert_call`: run fence (`run_cancelled`), attempt fence (`attempt_ended`), the vendor-call-id dedupe
//!   (`Duplicate`, nothing written), the row's `CHECK`s, the primary key.
//! - `transition_call`: table 5.2 ([`can_transition`]) for the row's class (`IllegalTransition`); for `Allowed` and
//!   `Executing` the run fence and, in turn, the attempt fence; the CAS on `from` (a row already in the target state
//!   with the same data is a replay: `Ok`, no `Emit`); for `Executing` the [`RecheckBasis`] (`recheck_basis`) and the
//!   once grants to consume (`once_grant`); the new row's `CHECK`s, then the foreign keys of the columns the step
//!   changes (the stamp's policy version, the result artifact; [`check_call_fkeys`]). An `Effect` marker whose audit
//!   append detects a foreign chain head is not committed (`audit_chain`): the detection is appended alone, in its
//!   own transaction (spec 13 §9.1, spec 08 §6.4).
//!
//! Each insert or update of a `tool_calls` or `turns` row takes the next `runs.last_change_seq` (spec 13 §9.2); an
//! insert updates `turns.last_call_seq` first, so it takes two.

use std::collections::BTreeMap;

use daromadar_policy::{ConsumeError, Grant, GrantFilter, GrantScope};
use daromadar_types::{
    ActorId, ArtifactId, CallId, EpochMs, GrantId, PolicyVersionId, RunId, TaintSet, ToolClass,
    TrustLevel, TurnId, WorkspaceId,
};
use serde_json::Value;

use super::MemState;
use super::control::{MemControlStore, append_audit, check_outbox, notification_row};
use super::policy::policy_version_exists;
use crate::ledger::{CallFailKind, CallState, can_transition};
use crate::store::Emit;
use crate::store::enums::{ActorKind, ExecutingFrom};
use crate::store::error::{StoreError, StoreResult};
use crate::store::inputs::{CallTransition, NewCall, OwnerAnnotation, PolicyStamp, RecheckBasis};
use crate::store::records::{
    CallInsert, CallRecord, NotificationRecord, RunChange, RunRecord, TurnRecord,
};

#[cfg(test)]
mod redteam;
#[cfg(test)]
pub(crate) mod support;
#[cfg(test)]
mod tests;

/// The attempt states whose calls may be inserted and admitted (spec 13 §7.1).
const OPEN_ATTEMPT: &[&str] = &["starting", "running", "paused"];

/// The writes of a planned change. It runs after the `Emit` rows were checked and `Emit.audit` was appended; its
/// first step may be one fallible, all-or-nothing change of a policy state (a once-grant consumption), and an `Err`
/// there writes nothing and rolls the whole transaction back.
type Write = Box<dyn FnOnce(&mut MemState) -> StoreResult<()>>;

/// A change a write method computed under the lock (see [`MemControlStore::transact_mut`]).
pub(crate) struct MutPlan<R> {
    value: R,
    emit: Emit,
    write: Option<Write>,
}

impl<R> MutPlan<R> {
    /// A change that writes: `write` writes the method's rows, `emit` commits with them.
    pub(crate) fn write(
        value: R,
        emit: Emit,
        write: impl FnOnce(&mut MemState) -> StoreResult<()> + 'static,
    ) -> Self {
        MutPlan {
            value,
            emit,
            write: Some(Box::new(write)),
        }
    }

    /// A call that writes nothing (a replay, a duplicate): its `Emit` is not applied.
    pub(crate) fn nothing(value: R) -> Self {
        MutPlan {
            value,
            emit: Emit::none(),
            write: None,
        }
    }
}

impl<R: std::fmt::Debug> std::fmt::Debug for MutPlan<R> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MutPlan")
            .field("value", &self.value)
            .field("emit", &self.emit)
            .field("writes", &self.write.is_some())
            .finish()
    }
}

#[allow(
    dead_code,
    reason = "the LedgerStore impl of the package that completes ControlStore calls these (module docs)"
)]
impl MemControlStore {
    /// One transaction (spec 13 §13, §12 "Emit") whose plan may read the tables mutably: under the state lock `plan`
    /// checks every rule and returns the workspace whose chain `ws`-scoped events go to and its change; then the
    /// `Emit` rows are checked as [`transact`](MemControlStore::transact) checks them, `Emit.audit` is appended (the
    /// chains last), the change's writes run, the notifications and outbox rows are inserted and the audit
    /// transaction commits. Any error writes nothing.
    ///
    /// An append refused because it carries an `Effect` `tool_call.executing` under a detected foreign chain head or
    /// the hold (`StaleState { entity: "audit_chain" }`) commits nothing; every detection the tracker queued is then
    /// appended alone, each in a transaction of its own, before the error is returned (spec 13 §9.1, spec 08 §6.4).
    pub(crate) fn transact_mut<R>(
        &self,
        plan: impl FnOnce(&mut MemState) -> StoreResult<(WorkspaceId, MutPlan<R>)>,
    ) -> StoreResult<R> {
        let mut state = self.state();
        let (ws, MutPlan { value, emit, write }) = plan(&mut state)?;
        let Some(write) = write else {
            return Ok(value);
        };
        let mut notifications: Vec<NotificationRecord> = Vec::new();
        for n in emit.notifications {
            let row = notification_row(&state, &notifications, n)?;
            notifications.push(row);
        }
        check_outbox(&state, &emit.outbox)?;
        let mut tx = self.audit_log().begin_tx();
        if let Err(err) = append_audit(&mut tx, ws, emit.audit) {
            drop(tx);
            if err.is_stale("audit_chain") {
                self.append_detections_alone(&state);
            }
            return Err(err);
        }
        // An error here drops `tx` unapplied: nothing of the transaction is written.
        write(&mut state)?;
        for n in notifications {
            state.notifications.insert(n.notification_id, n);
        }
        state.outbox.extend(emit.outbox);
        tx.commit();
        Ok(value)
    }

    /// Appends every detection the head tracker queued, `audit.head_mismatch` alone on its workspace's chain with the
    /// workspace's daemon actor in the header. A failed append drops it; the hold stays on, and the next append to
    /// that chain detects the same head again (spec 08 §6.4 rule 1).
    fn append_detections_alone(&self, state: &MemState) {
        for (ws, detection) in self.audit_log().head_tracker().drain_detections() {
            let daemon = state
                .actors
                .values()
                .find(|a| a.workspace_id == ws && a.kind == ActorKind::Daemon)
                .map(|a| a.actor_id);
            let mut tx = self.audit_log().begin_tx();
            if tx
                .append(
                    daromadar_audit::AuditTarget::Workspace(ws),
                    vec![detection.event(daemon)],
                )
                .is_ok()
            {
                tx.commit();
            }
        }
    }

    /// `LedgerStore::insert_call` (spec 13 §12, §13; spec 12 §6.2 step 3): the row `requested` with the next
    /// `call_seq` of its attempt and `taint_at_request = runs.taint`, and the attempt's state for the paused check.
    /// Run fence, then attempt fence, then the dedupe on `(turn_id, vendor_call_id)`: a row of this attempt with the
    /// same id is returned as `Duplicate` whatever its tool, arguments or state, and nothing is written (no
    /// `call_seq`, no `change_seq`, no `Emit`).
    pub(crate) async fn insert_call(&self, c: NewCall, emit: Emit) -> StoreResult<CallInsert> {
        self.transact_mut(move |st| plan_insert(st, c, emit))
    }

    /// `LedgerStore::call_by_vendor_id`: this attempt's row with this vendor call id; a plain read.
    pub(crate) async fn call_by_vendor_id(
        &self,
        turn: TurnId,
        vendor_call_id: &str,
    ) -> StoreResult<Option<CallRecord>> {
        Ok(self
            .state()
            .call_by_vendor_id(turn, vendor_call_id)
            .cloned())
    }

    /// `LedgerStore::transition_call` (spec 13 §7.1, §12, §13; module docs for the order of the rules).
    pub(crate) async fn transition_call(
        &self,
        call: CallId,
        from: CallState,
        step: CallTransition,
        now: EpochMs,
        emit: Emit,
    ) -> StoreResult<CallRecord> {
        self.transact_mut(move |st| plan_transition(st, call, from, step, now, emit))
    }

    /// `LedgerStore::call`.
    pub(crate) async fn call(&self, call: CallId) -> StoreResult<CallRecord> {
        self.state()
            .calls
            .get(&call)
            .cloned()
            .ok_or(StoreError::NotFound {
                entity: "tool_call",
            })
    }

    /// `LedgerStore::calls_for_turn_no`: every attempt's rows of `(run, turn_no)`, ordered by `(attempt, call_seq)`.
    pub(crate) async fn calls_for_turn_no(
        &self,
        run: RunId,
        turn_no: u32,
    ) -> StoreResult<Vec<CallRecord>> {
        Ok(run_calls(&self.state(), run, |c| c.turn_no == turn_no))
    }

    /// `LedgerStore::calls_for_run`, ordered by `(turn_no, attempt, call_seq)`.
    pub(crate) async fn calls_for_run(&self, run: RunId) -> StoreResult<Vec<CallRecord>> {
        Ok(run_calls(&self.state(), run, |_| true))
    }

    /// `LedgerStore::owed_receipts`: `receipt_required AND receipt_turn_no IS NULL`, ordered as
    /// [`calls_for_run`](Self::calls_for_run).
    pub(crate) async fn owed_receipts(&self, run: RunId) -> StoreResult<Vec<CallRecord>> {
        Ok(run_calls(&self.state(), run, |c| {
            c.receipt_required && c.receipt_turn_no.is_none()
        }))
    }

    /// `LedgerStore::annotate_call` (spec 12 §5.2, §11.5 (e)): the owner's note on an `indeterminate` call of the
    /// workspace, `{"verdict": …, "note": …}`; the receipt is owed again. A call of another workspace is
    /// `NotFound`, an actor that is not the enabled owner `Forbidden`, a call in another state `StaleState { entity:
    /// "call" }`. The same annotation again is a replay without `Emit`.
    pub(crate) async fn annotate_call(
        &self,
        ws: WorkspaceId,
        call: CallId,
        a: OwnerAnnotation,
        by: ActorId,
        now: EpochMs,
        emit: Emit,
    ) -> StoreResult<CallRecord> {
        self.transact_mut(move |st| {
            let row = st
                .calls
                .get(&call)
                .filter(|c| c.workspace_id == ws)
                .cloned()
                .ok_or(StoreError::NotFound {
                    entity: "tool_call",
                })?;
            if !st
                .actors
                .get(&by)
                .is_some_and(|x| x.workspace_id == ws && x.is_enabled_owner())
            {
                return Err(StoreError::Forbidden {
                    reason: "only the owner annotates a call",
                });
            }
            if row.state != CallState::Indeterminate {
                return Err(StoreError::stale(
                    "call",
                    &["indeterminate"],
                    row.state.as_str(),
                ));
            }
            let mut note = serde_json::Map::new();
            note.insert("verdict".into(), Value::from(a.verdict.as_str()));
            if let Some(text) = a.note {
                note.insert("note".into(), Value::from(text));
            }
            let annotation = Value::Object(note);
            if row.owner_annotation.as_ref() == Some(&annotation) {
                return Ok((ws, MutPlan::nothing(row)));
            }
            let mut next = row;
            next.owner_annotation = Some(annotation);
            next.owner_annotated_at_ms = Some(now);
            next.receipt_required = true;
            next.receipt_turn_no = None;
            Ok((ws, update_plan(st, next, emit)?))
        })
    }

    /// `LedgerStore::redact_call` (spec 12 §12, spec 13 §6.4): `args`, and `result` when stored, become
    /// `"[redacted: <reason>]"`, `redacted_at_ms = now`, `redaction_no + 1`; the call's `<tool>.receipt` artifacts
    /// get `expires_at_ms = now` in the same transaction. Repeatable; `call_digest` is unchanged.
    pub(crate) async fn redact_call(
        &self,
        call: CallId,
        reason: String,
        now: EpochMs,
        emit: Emit,
    ) -> StoreResult<()> {
        self.transact_mut(move |st| {
            let row = st.calls.get(&call).cloned().ok_or(StoreError::NotFound {
                entity: "tool_call",
            })?;
            let ws = row.workspace_id;
            let marker = Value::from(format!("[redacted: {reason}]"));
            let label = format!("{}.receipt", row.tool_name);
            let mut next = row;
            next.args = marker.clone();
            next.result = next.result.as_ref().map(|_| marker);
            next.redacted_at_ms = Some(now);
            next.redaction_no = next.redaction_no.saturating_add(1);
            let plan = update_plan(st, next, emit)?;
            let MutPlan {
                emit,
                write: Some(write),
                ..
            } = plan
            else {
                return Ok((ws, MutPlan::nothing(())));
            };
            Ok((
                ws,
                MutPlan::write((), emit, move |st: &mut MemState| {
                    write(st)?;
                    for a in st.artifacts.values_mut() {
                        if a.source_call_id == Some(call)
                            && a.label.as_deref() == Some(label.as_str())
                            && a.deleted_at_ms.is_none()
                            && a.expires_at_ms.is_none_or(|e| e > now)
                        {
                            a.expires_at_ms = Some(now);
                        }
                    }
                    Ok(())
                }),
            ))
        })
    }

    /// `LedgerStore::rows_changed_since` (spec 13 §9.5): the run's `turns` and `tool_calls` rows with `change_seq >
    /// after_change_seq`, each once in its current state, ordered by `change_seq`, at most `limit`.
    pub(crate) async fn rows_changed_since(
        &self,
        run: RunId,
        after_change_seq: u64,
        limit: u32,
    ) -> StoreResult<Vec<RunChange>> {
        let st = self.state();
        let mut rows: Vec<RunChange> = st
            .turns
            .values()
            .filter(|t| t.run_id == run && t.change_seq > after_change_seq)
            .cloned()
            .map(RunChange::Turn)
            .chain(
                st.calls
                    .values()
                    .filter(|c| c.run_id == run && c.change_seq > after_change_seq)
                    .cloned()
                    .map(RunChange::Call),
            )
            .collect();
        rows.sort_by_key(RunChange::change_seq);
        rows.truncate(usize::try_from(limit).unwrap_or(usize::MAX));
        Ok(rows)
    }
}

/// The calls of `run` that `keep` selects, ordered by `(turn_no, attempt, call_seq)`.
fn run_calls(st: &MemState, run: RunId, keep: impl Fn(&CallRecord) -> bool) -> Vec<CallRecord> {
    let mut rows: Vec<CallRecord> = st
        .calls
        .values()
        .filter(|c| c.run_id == run && keep(c))
        .cloned()
        .collect();
    rows.sort_by_key(|c| (c.turn_no, c.attempt, c.call_seq));
    rows
}

/// The run fence of spec 13 §7.1: a terminal run or one with a cancel request takes no new call and admits none.
pub(crate) fn run_fence(run: &RunRecord) -> StoreResult<()> {
    if run.cancel_requested_at_ms.is_some() {
        return Err(StoreError::stale(
            "run_cancelled",
            &["live"],
            "cancel_requested",
        ));
    }
    if run.status.is_terminal() {
        return Err(StoreError::stale(
            "run_cancelled",
            &["live"],
            run.status.as_str(),
        ));
    }
    Ok(())
}

/// What makes `turn` closed to new and admitted calls (spec 13 §7.1): `None` while it is open with an unrevoked
/// token, else the state found.
fn attempt_closed(turn: &TurnRecord) -> Option<&'static str> {
    if !turn.state.is_open() {
        Some(turn.state.as_str())
    } else if turn.mcp_token_revoked_at_ms.is_some() {
        Some("revoked")
    } else {
        None
    }
}

/// The attempt fence of an in-turn admission (spec 13 §7.1): the call's attempt is the run's newest, open, with an
/// unrevoked token.
fn attempt_fence(st: &MemState, row: &CallRecord) -> StoreResult<()> {
    let ended = |actual: &str| StoreError::stale("attempt_ended", OPEN_ATTEMPT, actual);
    let turn = st.turns.get(&row.turn_id).ok_or_else(|| ended("missing"))?;
    if st
        .newest_attempt(row.run_id)
        .is_some_and(|n| n.turn_id != turn.turn_id)
    {
        return Err(ended("superseded"));
    }
    attempt_closed(turn).map_or(Ok(()), |actual| Err(ended(actual)))
}

/// The plan of `insert_call`.
fn plan_insert(
    st: &mut MemState,
    c: NewCall,
    emit: Emit,
) -> StoreResult<(WorkspaceId, MutPlan<CallInsert>)> {
    let run = st
        .runs
        .get(&c.run_id)
        .ok_or(StoreError::NotFound { entity: "run" })?;
    let ws = run.workspace_id;
    run_fence(run)?;
    let turn = st
        .turns
        .get(&c.turn_id)
        .filter(|t| t.run_id == c.run_id)
        .ok_or(StoreError::NotFound { entity: "turn" })?;
    if let Some(actual) = attempt_closed(turn) {
        return Err(StoreError::stale("attempt_ended", OPEN_ATTEMPT, actual));
    }
    if let Some(existing) = c
        .vendor_call_id
        .as_deref()
        .and_then(|v| st.call_by_vendor_id(c.turn_id, v))
    {
        let call = existing.clone();
        return Ok((ws, MutPlan::nothing(CallInsert::Duplicate { call })));
    }
    let turn_seq = run.last_change_seq.saturating_add(1);
    let call_seq = turn.last_call_seq.saturating_add(1);
    let row = CallRecord {
        call_id: c.call_id,
        workspace_id: ws,
        run_id: c.run_id,
        turn_id: c.turn_id,
        turn_no: turn.turn_no,
        attempt: turn.attempt,
        call_seq,
        change_seq: turn_seq.saturating_add(1),
        vendor_call_id: c.vendor_call_id,
        origin: c.origin,
        tool_name: c.tool_name,
        tool_class: c.tool_class,
        cedar_action: c.cedar_action,
        args: c.args,
        resource_binding: c.resource_binding,
        call_digest: c.call_digest,
        state: CallState::Requested,
        deny_source: None,
        deny_reason: None,
        reject_source: None,
        fail_kind: None,
        reason_text: None,
        approval_id: None,
        verdict: None,
        obligations: Value::Array(Vec::new()),
        determining_policy_ids: Vec::new(),
        policy_version_id: None,
        taint_at_request: run.taint,
        taint_added: TaintSet::EMPTY,
        result: None,
        result_artifact_id: None,
        result_trust: None,
        is_error: None,
        execution_ms: None,
        receipt_required: false,
        receipt_turn_no: None,
        owner_annotation: None,
        owner_annotated_at_ms: None,
        requested_at_ms: c.now,
        decided_at_ms: None,
        executing_at_ms: None,
        executing_from: None,
        finished_at_ms: None,
        redacted_at_ms: None,
        redaction_no: 0,
        trace_id: c.trace_id,
        span_id: c.span_id,
    };
    check_call_row(&row)?;
    if st.calls.contains_key(&row.call_id) {
        return Err(StoreError::AlreadyExists {
            entity: "tool_calls",
        });
    }
    let value = CallInsert::Inserted {
        call: row.clone(),
        attempt_state: turn.state,
    };
    Ok((
        ws,
        MutPlan::write(value, emit, move |st: &mut MemState| {
            if let Some(t) = st.turns.get_mut(&row.turn_id) {
                t.last_call_seq = row.call_seq;
                t.change_seq = turn_seq;
            }
            if let Some(r) = st.runs.get_mut(&row.run_id) {
                r.last_change_seq = row.change_seq;
            }
            st.calls.insert(row.call_id, row);
            Ok(())
        }),
    ))
}

/// The state a step moves the row to.
pub(crate) fn target(step: &CallTransition) -> CallState {
    match step {
        CallTransition::Denied { .. } => CallState::Denied,
        CallTransition::Allowed { .. } => CallState::Allowed,
        CallTransition::Executing { .. } => CallState::Executing,
        CallTransition::Done { .. } => CallState::Done,
        CallTransition::Failed { .. } => CallState::Failed,
        CallTransition::Indeterminate => CallState::Indeterminate,
    }
}

/// The plan of `transition_call` (module docs for the order of the rules).
fn plan_transition(
    st: &mut MemState,
    call: CallId,
    from: CallState,
    step: CallTransition,
    now: EpochMs,
    emit: Emit,
) -> StoreResult<(WorkspaceId, MutPlan<CallRecord>)> {
    let row = st.calls.get(&call).cloned().ok_or(StoreError::NotFound {
        entity: "tool_call",
    })?;
    let ws = row.workspace_id;
    let to = target(&step);
    if !can_transition(from, to, row.tool_class) {
        return Err(StoreError::IllegalTransition {
            entity: "tool_call",
            from: from.as_str().to_owned(),
            to: to.as_str().to_owned(),
        });
    }
    let run = st
        .runs
        .get(&row.run_id)
        .cloned()
        .ok_or(StoreError::NotFound { entity: "run" })?;
    if matches!(to, CallState::Allowed | CallState::Executing) {
        run_fence(&run)?;
        // `Executing` from `approved` runs in `exec:{id}` after the turn and carries no in-turn binding.
        if to == CallState::Allowed || from == CallState::Allowed {
            attempt_fence(st, &row)?;
        }
    }
    if row.state != from {
        if row.state == to && matches_stored(&step, &row, from) {
            return Ok((ws, MutPlan::nothing(row)));
        }
        return Err(StoreError::stale(
            "call",
            &[from.as_str()],
            row.state.as_str(),
        ));
    }
    let before = (row.policy_version_id, row.result_artifact_id);
    let mut next = row;
    next.state = to;
    let mut taint: Option<TaintSet> = None;
    let mut consume: Vec<GrantId> = Vec::new();
    match step {
        CallTransition::Denied {
            source,
            reason,
            text,
            stamp,
            receipt,
        } => {
            next.deny_source = Some(source);
            next.deny_reason = reason;
            next.reason_text = Some(text);
            if let Some(s) = &stamp {
                apply_stamp(&mut next, s, now);
            }
            next.receipt_required |= receipt;
        }
        CallTransition::Allowed { stamp } => {
            if let Some(s) = &stamp {
                apply_stamp(&mut next, s, now);
            }
        }
        CallTransition::Executing {
            consume_once,
            volume_taint,
            recheck,
            basis,
        } => {
            let grants = workspace_grants(st, ws);
            check_basis(&run, &basis, &grants, now)?;
            check_consumable(&consume_once, call, &grants)?;
            if volume_taint.is_some() {
                // `sandbox_volumes` and its writer arrive with `m5-sandbox`; no M2 tool binds a project volume, and
                // a taint the store cannot record must not be dropped (spec 14 INV-10).
                return Err(StoreError::Constraint {
                    name: "sandbox_volumes".to_owned(),
                });
            }
            if let Some(s) = &recheck {
                apply_stamp(&mut next, s, now);
            }
            next.executing_at_ms = Some(now);
            next.executing_from = Some(if from == CallState::Approved {
                ExecutingFrom::Approved
            } else {
                ExecutingFrom::Allowed
            });
            consume = consume_once;
        }
        CallTransition::Done {
            result,
            artifact,
            result_trust,
            is_error,
            taint_added,
            execution_ms,
            receipt,
        } => {
            next.result = result;
            next.result_artifact_id = artifact;
            next.result_trust = Some(result_trust);
            next.is_error = Some(is_error);
            next.taint_added = taint_added;
            next.execution_ms = Some(execution_ms);
            next.receipt_required |= receipt;
            taint = Some(run.taint | taint_added);
        }
        CallTransition::Failed {
            kind,
            result,
            text,
            execution_ms,
            receipt,
            recheck,
        } => {
            // A stored failure result carries no trust of its own in the input; it is labelled untrusted, the
            // label that never lets it act as trusted content (spec 14 INV-12; `tool_calls` CHECK on result_trust).
            next.result_trust = result.as_ref().map(|_| TrustLevel::Untrusted);
            next.result = result;
            next.fail_kind = Some(kind);
            next.reason_text = text;
            next.execution_ms = execution_ms;
            next.is_error = Some(true);
            next.receipt_required |= receipt;
            if let Some(s) = &recheck {
                apply_stamp(&mut next, s, now);
            }
        }
        CallTransition::Indeterminate => {
            // "Outcome unknown" is always reported to the next turn and the owner (spec 14 INV-09).
            next.receipt_required = true;
        }
    }
    if to.is_terminal() {
        next.finished_at_ms = Some(now);
    }
    // `Done` extends the run's taint in the same commit (spec 13 §9.2); `tainted_at_ms` is set once, at the first
    // taint (spec 14 INV-10).
    let run_taint = taint.filter(|t| *t != run.taint).map(|t| {
        let at = run.tainted_at_ms.or_else(|| (!t.is_empty()).then_some(now));
        (t, at)
    });
    let mut plan = update_plan(st, next, emit)?;
    check_call_fkeys(st, before, &plan.value)?;
    let inner = plan.write.take();
    plan.write = inner.map(|write| -> Write {
        Box::new(move |st: &mut MemState| {
            if !consume.is_empty() {
                st.grants
                    .consume_once(&consume, call, now)
                    .map_err(consume_error)?;
            }
            write(st)?;
            if let Some((t, at)) = run_taint
                && let Some(r) = st.runs.get_mut(&run.run_id)
            {
                r.taint = t;
                r.tainted_at_ms = at;
            }
            Ok(())
        })
    });
    Ok((ws, plan))
}

/// The plan that stores `next` as the new version of its row: the next `change_seq` of its run, the row's `CHECK`s,
/// then the write (the row and `runs.last_change_seq`).
pub(crate) fn update_plan(
    st: &MemState,
    mut next: CallRecord,
    emit: Emit,
) -> StoreResult<MutPlan<CallRecord>> {
    let run = st
        .runs
        .get(&next.run_id)
        .ok_or(StoreError::NotFound { entity: "run" })?;
    next.change_seq = run.last_change_seq.saturating_add(1);
    check_call_row(&next)?;
    let value = next.clone();
    Ok(MutPlan::write(value, emit, move |st: &mut MemState| {
        if let Some(r) = st.runs.get_mut(&next.run_id) {
            r.last_change_seq = next.change_seq;
        }
        st.calls.insert(next.call_id, next);
        Ok(())
    }))
}

/// The foreign keys of spec 13 §6.4 that a transition can break, checked after the `CHECK`s as PostgreSQL checks them
/// at the end of the statement, and only for a column the update changes (`before` holds the stored policy version
/// and result artifact): the stamp's policy version (`tool_calls_policy_version_id_fkey`), then the result artifact
/// of the workspace (`tool_calls_workspace_id_result_artifact_id_fkey`).
fn check_call_fkeys(
    st: &mut MemState,
    before: (Option<PolicyVersionId>, Option<ArtifactId>),
    next: &CallRecord,
) -> StoreResult<()> {
    let constraint = |name: &str| StoreError::Constraint {
        name: name.to_owned(),
    };
    if let Some(id) = next.policy_version_id.filter(|id| before.0 != Some(*id))
        && !policy_version_exists(st, id)
    {
        return Err(constraint("tool_calls_policy_version_id_fkey"));
    }
    if let Some(a) = next.result_artifact_id.filter(|a| before.1 != Some(*a))
        && !st
            .artifacts
            .get(&a)
            .is_some_and(|x| x.workspace_id == next.workspace_id)
    {
        return Err(constraint(
            "tool_calls_workspace_id_result_artifact_id_fkey",
        ));
    }
    Ok(())
}

/// A policy stamp on the row (spec 13 §12): verdict, obligations, determining policy ids and policy version are
/// overwritten; `decided_at_ms` keeps the first decision time.
fn apply_stamp(row: &mut CallRecord, stamp: &PolicyStamp, now: EpochMs) {
    row.verdict = Some(stamp.verdict);
    row.obligations = stamp.obligations.clone();
    row.determining_policy_ids = stamp.determining_policy_ids.clone();
    row.policy_version_id = Some(stamp.policy_version_id);
    row.decided_at_ms.get_or_insert(now);
}

/// Whether a stored stamp equals `stamp` (`None` asks for none).
fn stamp_matches(stamp: Option<&PolicyStamp>, row: &CallRecord) -> bool {
    stamp.is_none_or(|s| {
        row.verdict == Some(s.verdict)
            && row.obligations == s.obligations
            && row.determining_policy_ids == s.determining_policy_ids
            && row.policy_version_id == Some(s.policy_version_id)
    })
}

/// The replay rule of spec 13 §7: a row already in the step's target state holds the data the step would write.
fn matches_stored(step: &CallTransition, row: &CallRecord, from: CallState) -> bool {
    let receipt_ok = |receipt: bool| !receipt || row.receipt_required;
    match step {
        CallTransition::Denied {
            source,
            reason,
            text,
            stamp,
            receipt,
        } => {
            row.deny_source == Some(*source)
                && row.deny_reason == *reason
                && row.reason_text.as_deref() == Some(text.as_str())
                && stamp_matches(stamp.as_ref(), row)
                && receipt_ok(*receipt)
        }
        CallTransition::Allowed { stamp } => stamp_matches(stamp.as_ref(), row),
        CallTransition::Executing { recheck, .. } => {
            let expected = if from == CallState::Approved {
                ExecutingFrom::Approved
            } else {
                ExecutingFrom::Allowed
            };
            row.executing_from == Some(expected) && stamp_matches(recheck.as_ref(), row)
        }
        CallTransition::Done {
            result,
            artifact,
            result_trust,
            is_error,
            taint_added,
            execution_ms,
            receipt,
        } => {
            row.result == *result
                && row.result_artifact_id == *artifact
                && row.result_trust == Some(*result_trust)
                && row.is_error == Some(*is_error)
                && row.taint_added == *taint_added
                && row.execution_ms == Some(*execution_ms)
                && receipt_ok(*receipt)
        }
        CallTransition::Failed {
            kind,
            result,
            text,
            execution_ms,
            receipt,
            recheck,
        } => {
            row.fail_kind == Some(*kind)
                && row.result == *result
                && row.reason_text == *text
                && row.execution_ms == *execution_ms
                && receipt_ok(*receipt)
                && stamp_matches(recheck.as_ref(), row)
        }
        CallTransition::Indeterminate => true,
    }
}

/// Every grant of the workspace as stored (spec 07's `list`, revoked rows included), by id. An undecodable row is
/// missing from the map, so a basis or consumption that names it fails (closed).
fn workspace_grants(st: &mut MemState, ws: WorkspaceId) -> BTreeMap<GrantId, Grant> {
    let filter = GrantFilter {
        workspace_id: ws,
        scope: None,
        run_id: None,
        include_revoked: true,
        limit: u32::MAX,
    };
    st.grants
        .list(&filter)
        .into_iter()
        .map(|g| (g.id, g))
        .collect()
}

/// The [`RecheckBasis`] comparison of the claiming transaction (spec 13 §12, spec 07 §13.4 step 3): the run's taint,
/// `tainted_at_ms` and origin-set lengths are unchanged, and every listed grant is unrevoked, unexpired and, for a
/// once grant, unconsumed.
fn check_basis(
    run: &RunRecord,
    basis: &RecheckBasis,
    grants: &BTreeMap<GrantId, Grant>,
    now: EpochMs,
) -> StoreResult<()> {
    let len = |v: &[String]| u32::try_from(v.len()).unwrap_or(u32::MAX);
    let run_same = run.taint == basis.run_taint
        && run.tainted_at_ms == basis.tainted_at_ms
        && len(&run.trusted_origins) == basis.trusted_origins_len
        && len(&run.workspace_origins) == basis.workspace_origins_len;
    let grants_live = basis.discharged_grant_ids.iter().all(|id| {
        grants.get(id).is_some_and(|g| {
            g.revoked_at_ms.is_none()
                && g.expires_at_ms.is_none_or(|e| now < e)
                && g.uses_remaining != Some(0)
        })
    });
    if run_same && grants_live {
        Ok(())
    } else {
        Err(StoreError::stale(
            "recheck_basis",
            &["unchanged"],
            "changed",
        ))
    }
}

/// The once grants of an `Executing` step: each a once grant made for this call, unconsumed and unrevoked, listed
/// once (spec 13 §9.2: `uses_remaining = 1 AND once_call_id = $call AND revoked_at_ms IS NULL`, all or nothing).
fn check_consumable(
    ids: &[GrantId],
    call: CallId,
    grants: &BTreeMap<GrantId, Grant>,
) -> StoreResult<()> {
    let mut seen = std::collections::BTreeSet::new();
    for id in ids {
        let usable = grants.get(id).is_some_and(|g| {
            matches!(g.scope, GrantScope::Once { call_id, .. } if call_id == call)
                && g.uses_remaining == Some(1)
                && g.revoked_at_ms.is_none()
        });
        if !usable || !seen.insert(*id) {
            return Err(once_grant_unavailable());
        }
    }
    Ok(())
}

/// A once grant that cannot be consumed by this call: the `Executing` transaction is refused and writes nothing; the
/// runtime ends the call `failed(reeval_blocked)` with `blocked_by = grant_unavailable` (spec 12 §7.5).
fn once_grant_unavailable() -> StoreError {
    StoreError::stale("once_grant", &["unconsumed"], "unavailable")
}

/// The store error of a failed consumption inside the `Executing` transaction (checked before the append by
/// [`check_consumable`], so only a store that changed under the lock gets here).
fn consume_error(_: ConsumeError) -> StoreError {
    once_grant_unavailable()
}

/// `^[a-z][a-z0-9_]{0,63}$` (spec 13's tool name, Cedar action and reason code `CHECK`s).
fn is_snake_ident(s: &str) -> bool {
    let b = s.as_bytes();
    (1..=64).contains(&b.len())
        && b[0].is_ascii_lowercase()
        && b.iter()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || *c == b'_')
}

/// The `CHECK`s of spec 13 §6.4 on a `tool_calls` row that a mem write can violate, in constraint-name order as
/// PostgreSQL runs them (names from `crates/daromadar-store-pg/testdata/schema.snapshot`); the first failure is
/// `Constraint` with its name. Value ranges that the Rust types already guarantee (digest length, taint bits, the
/// enum lists) are not repeated.
pub(crate) fn check_call_row(r: &CallRecord) -> StoreResult<()> {
    use CallState as S;
    let terminal = r.state.is_terminal();
    let rules: [(bool, &str); 31] = [
        (r.attempt >= 1, "tool_calls_attempt_check"),
        (r.call_seq >= 1, "tool_calls_call_seq_check"),
        (
            is_snake_ident(&r.cedar_action),
            "tool_calls_cedar_action_check",
        ),
        (r.change_seq >= 1, "tool_calls_change_seq_check"),
        (
            !matches!(r.state, S::PendingApproval | S::Allowed | S::Approved)
                || r.verdict.is_some(),
            "tool_calls_check",
        ),
        (
            r.verdict.is_none() == r.decided_at_ms.is_none(),
            "tool_calls_check1",
        ),
        (terminal == r.finished_at_ms.is_some(), "tool_calls_check10"),
        (
            !matches!(r.state, S::Done | S::Failed) || r.is_error.is_some(),
            "tool_calls_check11",
        ),
        (
            (r.result.is_none() && r.result_artifact_id.is_none()) || r.result_trust.is_some(),
            "tool_calls_check12",
        ),
        (
            r.state != S::Indeterminate || r.tool_class == ToolClass::Effect,
            "tool_calls_check13",
        ),
        (
            r.receipt_turn_no.is_none() || r.receipt_required,
            "tool_calls_check14",
        ),
        (
            r.owner_annotation.is_none() == r.owner_annotated_at_ms.is_none(),
            "tool_calls_check15",
        ),
        (
            r.owner_annotation.is_none() || r.state == S::Indeterminate,
            "tool_calls_check16",
        ),
        (
            (r.redaction_no == 0) == r.redacted_at_ms.is_none(),
            "tool_calls_check17",
        ),
        (
            (r.state == S::Denied) == r.deny_source.is_some(),
            "tool_calls_check2",
        ),
        (
            (r.state == S::Rejected) == r.reject_source.is_some(),
            "tool_calls_check3",
        ),
        (
            (r.state == S::Failed) == r.fail_kind.is_some(),
            "tool_calls_check4",
        ),
        (
            r.deny_source != Some(crate::ledger::DenySource::Policy) || r.deny_reason.is_some(),
            "tool_calls_check5",
        ),
        (
            r.fail_kind != Some(CallFailKind::InterruptedIdempotent)
                || r.tool_class == ToolClass::IdempotentWrite,
            "tool_calls_check6",
        ),
        (
            !matches!(r.state, S::PendingApproval | S::Approved) || r.approval_id.is_some(),
            "tool_calls_check7",
        ),
        (
            !matches!(r.state, S::Executing | S::Indeterminate) || r.executing_at_ms.is_some(),
            "tool_calls_check8",
        ),
        (
            r.executing_at_ms.is_none() == r.executing_from.is_none(),
            "tool_calls_check9",
        ),
        (
            r.deny_reason.as_deref().is_none_or(is_snake_ident),
            "tool_calls_deny_reason_check",
        ),
        (r.obligations.is_array(), "tool_calls_obligations_check"),
        (
            r.owner_annotation.as_ref().is_none_or(Value::is_object),
            "tool_calls_owner_annotation_check",
        ),
        (
            r.reason_text
                .as_deref()
                .is_none_or(|t| t.chars().count() <= 4_000),
            "tool_calls_reason_text_check",
        ),
        (
            r.receipt_turn_no.is_none_or(|n| n >= 1),
            "tool_calls_receipt_turn_no_check",
        ),
        (
            r.resource_binding.is_object(),
            "tool_calls_resource_binding_check",
        ),
        (is_snake_ident(&r.tool_name), "tool_calls_tool_name_check"),
        (r.turn_no >= 1, "tool_calls_turn_no_check"),
        (
            r.vendor_call_id
                .as_deref()
                .is_none_or(|v| (1..=200).contains(&v.chars().count())),
            "tool_calls_vendor_call_id_check",
        ),
    ];
    match rules.into_iter().find(|(ok, _)| !ok) {
        Some((_, name)) => Err(StoreError::Constraint {
            name: name.to_owned(),
        }),
        None => Ok(()),
    }
}
