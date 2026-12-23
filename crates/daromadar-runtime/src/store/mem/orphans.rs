//! The orphan scan and repair of `executing` rows on [`MemControlStore`] (spec 12 §10.3, spec 13 §12, §13; spec 14
//! INV-09): `LedgerStore::orphan_executing_calls` and `repair_orphan_executing`, as inherent methods with the trait's
//! signatures.
//!
//! An `executing` row is an orphan when its run is terminal, or when the call was admitted in the turn
//! (`executing_from = 'allowed'`) and its attempt is `finished` or `abandoned`. A row that `exec:{id}` admitted in a run
//! that is not terminal is never one: its step is open and its replay resolves it. The runtime passes only orphans
//! that have no `InflightCalls` entry in its process, so a handler still running keeps its row.

use std::collections::BTreeSet;

use daromadar_otel::outbox::AnalyticsTable;
use daromadar_types::{CallId, EpochMs, RunId, ToolClass};
use serde_json::Value;

use super::MemState;
use super::control::MemControlStore;
use super::ledger::{MutPlan, check_call_row};
use crate::ledger::{CallFailKind, CallState};
use crate::store::Emit;
use crate::store::enums::{AttemptState, ExecutingFrom};
use crate::store::error::{StoreError, StoreResult};
use crate::store::records::{AbandonReport, CallRecord};

#[cfg(test)]
mod tests;

/// Whether `c` is an orphan (module docs).
fn is_orphan(st: &MemState, c: &CallRecord) -> bool {
    let run_terminal = st
        .runs
        .get(&c.run_id)
        .is_some_and(|r| r.status.is_terminal());
    let attempt_ended = c.executing_from == Some(ExecutingFrom::Allowed)
        && st
            .turns
            .get(&c.turn_id)
            .is_some_and(|t| matches!(t.state, AttemptState::Finished | AttemptState::Abandoned));
    c.state == CallState::Executing && (run_terminal || attempt_ended)
}

/// Whether an audit event or notification of the repair's `Emit` names `call` (a payload or `ref` with its
/// `call_id`; a notification's `source_call_id` and a `tool_calls` outbox row's `entity_id` are compared directly).
fn names_call(value: &Value, call: CallId) -> bool {
    value.get("call_id").and_then(Value::as_str) == Some(call.to_string().as_str())
}

#[allow(
    dead_code,
    reason = "the LedgerStore impl of the package that completes ControlStore calls these (ledger module docs)"
)]
impl MemControlStore {
    /// `LedgerStore::orphan_executing_calls`: every orphan (module docs), ordered by `(run_id, call_id)`, at most
    /// `limit`. A plain read.
    pub(crate) async fn orphan_executing_calls(&self, limit: u32) -> StoreResult<Vec<CallRecord>> {
        let st = self.state();
        let mut rows: Vec<CallRecord> = st
            .calls
            .values()
            .filter(|c| is_orphan(&st, c))
            .cloned()
            .collect();
        rows.sort_by_key(|c| (c.run_id, c.call_id));
        rows.truncate(usize::try_from(limit).unwrap_or(usize::MAX));
        Ok(rows)
    }

    /// `LedgerStore::repair_orphan_executing` (spec 12 §10.1 step 1's class mapping): in one transaction every listed
    /// call of `run` that is still `executing` moves `Effect` → `indeterminate`, `IdempotentWrite` →
    /// `failed(interrupted_idempotent)`, `Read` → `failed(interrupted)`, and owes a receipt. A listed `executing` call
    /// that is not an orphan of `run` → `StaleState { entity: "orphan_call" }`, nothing written. A listed id that is
    /// no longer `executing` (or unknown) is skipped, and the `Emit` entries that name it are not applied; with no row
    /// to repair nothing is written and the report is empty. Unlisted rows are never touched, so a second call with
    /// the same ids writes nothing.
    pub(crate) async fn repair_orphan_executing(
        &self,
        run: RunId,
        calls: &[CallId],
        now: EpochMs,
        emit: Emit,
    ) -> StoreResult<AbandonReport> {
        let mut listed: Vec<CallId> = Vec::with_capacity(calls.len());
        for id in calls {
            if !listed.contains(id) {
                listed.push(*id);
            }
        }
        self.transact_mut(move |st| {
            let r = st
                .runs
                .get(&run)
                .ok_or(StoreError::NotFound { entity: "run" })?;
            let ws = r.workspace_id;
            let mut seq = r.last_change_seq;
            let mut repaired: Vec<CallRecord> = Vec::new();
            let mut skipped: BTreeSet<CallId> = BTreeSet::new();
            for id in &listed {
                let Some(c) = st.calls.get(id).filter(|c| c.state == CallState::Executing) else {
                    skipped.insert(*id);
                    continue;
                };
                if c.run_id != run || !is_orphan(st, c) {
                    return Err(StoreError::stale("orphan_call", &["orphan"], "live"));
                }
                let mut next = c.clone();
                match next.tool_class {
                    ToolClass::Effect => next.state = CallState::Indeterminate,
                    ToolClass::IdempotentWrite => {
                        next.state = CallState::Failed;
                        next.fail_kind = Some(CallFailKind::InterruptedIdempotent);
                        next.is_error = Some(true);
                    }
                    ToolClass::Read => {
                        next.state = CallState::Failed;
                        next.fail_kind = Some(CallFailKind::Interrupted);
                        next.is_error = Some(true);
                    }
                }
                next.finished_at_ms = Some(now);
                next.receipt_required = true;
                seq = seq.saturating_add(1);
                next.change_seq = seq;
                check_call_row(&next)?;
                repaired.push(next);
            }
            if repaired.is_empty() {
                return Ok((ws, MutPlan::nothing(AbandonReport::default())));
            }
            let mut emit = emit;
            emit.audit.retain(|e| {
                e.event
                    .payload_json()
                    .map_or(true, |p| !skipped.iter().any(|id| names_call(&p, *id)))
            });
            emit.notifications.retain(|n| {
                !skipped
                    .iter()
                    .any(|id| n.source_call_id == Some(*id) || names_call(&n.r#ref, *id))
            });
            // A `tool_calls` outbox row names its call by `entity_id`.
            emit.outbox.retain(|o| {
                o.target != AnalyticsTable::ToolCalls
                    || !skipped.iter().any(|id| o.entity_id == id.as_uuid())
            });
            let report = AbandonReport {
                repaired: repaired.clone(),
                cancelled_approvals: Vec::new(),
                provider_uncertified: false,
            };
            Ok((
                ws,
                MutPlan::write(report, emit, move |st: &mut MemState| {
                    if let Some(r) = st.runs.get_mut(&run) {
                        r.last_change_seq = seq;
                    }
                    for row in repaired {
                        st.calls.insert(row.call_id, row);
                    }
                    Ok(())
                }),
            ))
        })
    }
}
