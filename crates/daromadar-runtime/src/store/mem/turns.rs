//! `TurnStore` on [`MemControlStore`] (spec 13 §6.3, §7.2, §12, §13; spec 12 §4, §11.5): attempts, pauses, the
//! token lookup, stop facts and `end_turn`. `abandon_turn` is module `abandon`'s.
//!
//! The methods are inherent and crate-private, with the trait's signatures; the `impl TurnStore for
//! MemControlStore` that delegates to them lands with the contract cases. Every write runs under the state lock (the
//! run lock of spec 13 §13) and takes the next `runs.last_change_seq` for each `turns` or `tool_calls` row it
//! inserts or updates (spec 13 §9.2). A write with an `Emit` goes through [`MemControlStore::transact`], so its
//! rows and events commit together or not at all.
//!
//! A refused write is reported under the name of the spec 13 constraint that PostgreSQL would name. Two input rules
//! of `end_turn` have no column constraint: a `not_started` end with a run vendor session
//! (`end_turn_not_started_vendor_session`) and one whose `Emit` carries an `llm_turns` outbox row
//! (`end_turn_not_started_outbox`).

use daromadar_otel::outbox::AnalyticsTable;
use daromadar_providers::StopFacts;
use daromadar_types::usage::{Usage, UsageSource};
use daromadar_types::{EpochMs, RunId, TurnId, WorkspaceId};
use serde_json::{Map, Value};

use super::MemState;
use super::control::{MemControlStore, Planned};
use crate::store::error::{Sha256, StoreError, StoreResult};
use crate::store::{
    AttemptEnd, AttemptOutcome, AttemptState, CallRecord, Emit, NewAttempt, PauseReason, RunRecord,
    TurnAuth, TurnRecord,
};

/// `NotFound` for `entity`.
pub(super) fn not_found(entity: &'static str) -> StoreError {
    StoreError::NotFound { entity }
}

/// `Constraint` with the constraint's name.
pub(super) fn constraint(name: &str) -> StoreError {
    StoreError::Constraint {
        name: name.to_owned(),
    }
}

/// A `u64` count of milliseconds as an `EpochMs` offset, saturating.
pub(super) fn ms(value: u64) -> EpochMs {
    i64::try_from(value).unwrap_or(i64::MAX)
}

/// Takes the run's next row version for a `turns` or `tool_calls` write (spec 13 §9.2).
pub(super) fn next_change_seq(run: &mut RunRecord) -> u64 {
    run.last_change_seq = run.last_change_seq.saturating_add(1);
    run.last_change_seq
}

/// The run row, or `NotFound { entity: "run" }`.
pub(super) fn run_row(st: &MemState, run: RunId) -> StoreResult<&RunRecord> {
    st.runs.get(&run).ok_or_else(|| not_found("run"))
}

/// The attempt row, or `NotFound { entity: "turn" }`.
pub(super) fn turn_row(st: &MemState, turn: TurnId) -> StoreResult<&TurnRecord> {
    st.turns.get(&turn).ok_or_else(|| not_found("turn"))
}

/// The workspace of an attempt, read before its transaction (an attempt never changes workspace).
fn turn_workspace(st: &MemState, turn: TurnId) -> StoreResult<WorkspaceId> {
    turn_row(st, turn).map(|t| t.workspace_id)
}

/// The paused copy of an attempt in `starting` or `running` that has no pause reason yet (spec 13 §7.2: the first
/// reason wins); `None` when the pause writes nothing. The caller sets the row version.
pub(super) fn paused(turn: &TurnRecord, reason: PauseReason, now: EpochMs) -> Option<TurnRecord> {
    let open = matches!(turn.state, AttemptState::Starting | AttemptState::Running);
    (open && turn.pause_reason.is_none()).then(|| TurnRecord {
        state: AttemptState::Paused,
        pause_reason: Some(reason),
        paused_at_ms: Some(now),
        ..turn.clone()
    })
}

/// Spec 13's `^[a-z][a-z0-9_]{0,63}$` (`turns.end_kind`).
fn is_snake_ident(text: &str) -> bool {
    let bytes = text.as_bytes();
    bytes.first().is_some_and(u8::is_ascii_lowercase)
        && bytes.len() <= 64
        && bytes
            .iter()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || *b == b'_')
}

/// The usage fields by name with their sources (`turns.usage_field_sources`, spec 00 §15.3).
fn field_sources(usage: &Usage) -> Value {
    let fields = [
        ("input_tokens", &usage.input_tokens),
        ("cache_read_input_tokens", &usage.cache_read_input_tokens),
        ("cache_write_input_tokens", &usage.cache_write_input_tokens),
        ("output_tokens", &usage.output_tokens),
        ("reasoning_output_tokens", &usage.reasoning_output_tokens),
        ("total_tokens", &usage.total_tokens),
        ("cost_estimate_usd_micros", &usage.cost_estimate_usd_micros),
        ("context_window", &usage.context_window),
    ];
    let map: Map<String, Value> = fields
        .into_iter()
        .map(|(name, f)| (name.to_owned(), Value::from(f.source.as_str())))
        .collect();
    Value::Object(map)
}

/// Spec 12 §11.5 (d): the turn ended `quota_exhausted`, `provider_error` or `interrupted`, by its outcome or by its
/// harness end.
fn owes_by_rule_d(end: &AttemptEnd) -> bool {
    let failed_kind = matches!(
        end.end_kind.as_deref(),
        Some("quota_exhausted" | "provider_error" | "interrupted")
    );
    failed_kind
        || matches!(
            end.outcome,
            AttemptOutcome::QuotaExhausted
                | AttemptOutcome::ProviderError
                | AttemptOutcome::Interrupted
        )
}

/// An outcome that makes the turn a failed one: its input delivered nothing (spec 12 §11.5).
fn is_failed_outcome(outcome: AttemptOutcome) -> bool {
    matches!(
        outcome,
        AttemptOutcome::QuotaExhausted
            | AttemptOutcome::ProviderError
            | AttemptOutcome::Interrupted
            | AttemptOutcome::NotStarted
    )
}

/// The checks of an `end_turn` input against the open attempt `row`, in this order: the `not_started` rules (only
/// from `starting`, no run vendor session, no `llm_turns` outbox row), then the `turns` `CHECK`s the update would
/// break, in constraint-name order as PostgreSQL runs them.
fn check_end(row: &TurnRecord, end: &AttemptEnd, emit: &Emit) -> StoreResult<()> {
    let not_started = end.outcome == AttemptOutcome::NotStarted;
    if not_started && row.state != AttemptState::Starting {
        return Err(StoreError::stale("turn", &["starting"], row.state.as_str()));
    }
    let llm_turns = emit
        .outbox
        .iter()
        .any(|r| r.target == AnalyticsTable::LlmTurns);
    let model = end.model.as_ref().or(row.model.as_ref());
    let vendor_id = end.vendor_session.as_ref().map(|v| &v.vendor_session_id);
    let usage = stored_usage(end);
    let token_columns = [
        usage.input_tokens.value,
        usage.cache_read_input_tokens.value,
        usage.cache_write_input_tokens.value,
        usage.output_tokens.value,
        usage.reasoning_output_tokens.value,
    ];
    let rules: [(bool, &str); 9] = [
        (
            !(not_started && end.run_vendor_session.is_some()),
            "end_turn_not_started_vendor_session",
        ),
        (!(not_started && llm_turns), "end_turn_not_started_outbox"),
        (not_started || end.step_result.is_some(), "turns_check2"),
        (
            usage.source() != UsageSource::Unavailable || token_columns.iter().all(Option::is_none),
            "turns_check7",
        ),
        (
            end.end_kind.as_deref().is_none_or(is_snake_ident),
            "turns_end_kind_check",
        ),
        (
            model.is_none_or(|m| m.chars().count() <= 128),
            "turns_model_check",
        ),
        (end.outcome_detail.is_object(), "turns_outcome_detail_check"),
        (
            end.step_result.as_ref().is_none_or(Value::is_object),
            "turns_step_result_check",
        ),
        (
            vendor_id.is_none_or(|v| (1..=200).contains(&v.chars().count())),
            "turns_vendor_session_id_check",
        ),
    ];
    match rules.into_iter().find(|(ok, _)| !ok) {
        Some((_, name)) => Err(constraint(name)),
        None => Ok(()),
    }
}

/// The usage `end_turn` stores: unavailable for `not_started` (spec 13 §12), else the input's.
fn stored_usage(end: &AttemptEnd) -> Usage {
    if end.outcome == AttemptOutcome::NotStarted {
        Usage::default()
    } else {
        end.usage.clone()
    }
}

/// The receipt columns of `call` after `end_turn` of attempt `turn` (spec 12 §11.5 (d), (f) and "Failed turns
/// deliver nothing"; spec 13 §12): `None` when the row does not change.
fn receipt_change(
    call: &CallRecord,
    turn: &TurnRecord,
    end: &AttemptEnd,
    rule_d: bool,
) -> Option<CallRecord> {
    let mut next = call.clone();
    if rule_d && call.turn_no == turn.turn_no {
        next.receipt_required = true;
    }
    let delivered = !rule_d
        && call.turn_id == turn.turn_id
        && end.delivered.contains(&call.call_id)
        && call.state == crate::ledger::CallState::Done
        && call.is_error == Some(false)
        && call.receipt_turn_no.is_none();
    if delivered {
        next.receipt_required = false;
    }
    if is_failed_outcome(end.outcome) && call.receipt_turn_no == Some(turn.turn_no) {
        next.receipt_turn_no = None;
    }
    (next != *call).then_some(next)
}

#[allow(
    dead_code,
    reason = "the TurnStore impl that delegates to these lands with the contract cases (M2 plan, P06b decision)"
)]
impl MemControlStore {
    /// `TurnStore::begin_turn`: under the run lock, a run with a cancel request or a terminal status → `Closed`,
    /// nothing written; else the attempt `max + 1` of its turn in state `starting`, the token's expiry from the
    /// store clock, `runs.current_provider_id`, and `emit`.
    pub(crate) async fn begin_turn(&self, t: NewAttempt, emit: Emit) -> StoreResult<TurnRecord> {
        let ws = run_row(&self.state(), t.run_id)?.workspace_id;
        let db_now = self.store_now_ms();
        self.transact(ws, move |st| {
            let run = run_row(st, t.run_id)?;
            if run.cancel_requested_at_ms.is_some() || run.status.is_terminal() {
                return Err(StoreError::Closed);
            }
            if t.model.as_ref().is_some_and(|m| m.chars().count() > 128) {
                return Err(constraint("turns_model_check"));
            }
            if t.turn_no == 0 {
                return Err(constraint("turns_turn_no_check"));
            }
            let token: Option<Sha256> = t.mcp_token_hash.map(|h| h.0);
            let taken = st.turns.contains_key(&t.turn_id)
                || token.is_some_and(|h| st.turns.values().any(|o| o.mcp_token_hash == Some(h)));
            if taken {
                return Err(StoreError::AlreadyExists { entity: "turns" });
            }
            let attempt = st
                .attempts(t.run_id, t.turn_no)
                .last()
                .map_or(1, |a| a.attempt.saturating_add(1));
            let mut run = run.clone();
            let change_seq = next_change_seq(&mut run);
            run.current_provider_id = Some(t.provider.clone());
            let row = TurnRecord {
                turn_id: t.turn_id,
                workspace_id: ws,
                run_id: t.run_id,
                turn_no: t.turn_no,
                attempt,
                provider_id: t.provider,
                model: t.model,
                state: AttemptState::Starting,
                pause_reason: None,
                session_mode: t.session_mode,
                provider_pid: None,
                outcome: None,
                outcome_detail: Value::Object(Map::new()),
                end_kind: None,
                step_result: None,
                mcp_token_hash: token,
                mcp_token_expires_at_ms: token
                    .map(|_| db_now.saturating_add(ms(t.mcp_token_ttl_ms))),
                mcp_token_revoked_at_ms: None,
                stop_violation: false,
                stop_refusal: false,
                vendor_session_id: None,
                input_digest: t.input_digest,
                context_manifest: t.context_manifest,
                skill_id: t.skill_id,
                last_call_seq: 0,
                change_seq,
                input_tokens: None,
                cache_read_input_tokens: None,
                cache_write_input_tokens: None,
                output_tokens: None,
                reasoning_output_tokens: None,
                usage_source: UsageSource::Unavailable,
                usage_field_sources: Value::Object(Map::new()),
                usage_raw: None,
                cost_estimate_usd_micros: None,
                compacted: false,
                exit_code: None,
                ttft_ms: None,
                latency_ms: None,
                trace_id: t.trace_id,
                span_id: t.span_id,
                started_at_ms: t.now,
                running_at_ms: None,
                paused_at_ms: None,
                ended_at_ms: None,
            };
            let stored = row.clone();
            Ok(Planned::write(row, emit, move |st: &mut MemState| {
                st.runs.insert(run.run_id, run);
                st.turns.insert(stored.turn_id, stored);
            }))
        })
    }

    /// `TurnStore::turn_by_mcp_token`: the attempt whose token hash is `h`, only in `starting`, `running` or
    /// `paused`, unrevoked and unexpired by the store clock, joined with its run (spec 13 §8).
    pub(crate) async fn turn_by_mcp_token(&self, h: &Sha256) -> StoreResult<Option<TurnAuth>> {
        let db_now = self.store_now_ms();
        let st = self.state();
        let live = st.turns.values().find(|t| {
            t.mcp_token_hash.as_ref() == Some(h)
                && t.state.is_open()
                && t.mcp_token_revoked_at_ms.is_none()
                && t.mcp_token_expires_at_ms.is_some_and(|e| e > db_now)
        });
        let Some((t, run)) = live.and_then(|t| st.runs.get(&t.run_id).map(|r| (t, r))) else {
            return Ok(None);
        };
        Ok(Some(TurnAuth {
            workspace_id: t.workspace_id,
            actor_id: run.actor_id,
            run_id: t.run_id,
            turn_id: t.turn_id,
            turn_no: t.turn_no,
            attempt: t.attempt,
            provider: t.provider_id.clone(),
            state: t.state,
            skill_id: t.skill_id,
            expires_at_ms: t.mcp_token_expires_at_ms.unwrap_or(db_now),
            trigger_origin: run.trigger_origin,
            run_status: run.status,
            run_taint: run.taint,
        }))
    }

    /// `TurnStore::turn`.
    pub(crate) async fn turn(&self, turn: TurnId) -> StoreResult<TurnRecord> {
        turn_row(&self.state(), turn).cloned()
    }

    /// `TurnStore::list_attempts`: the attempts of `(run, turn_no)`, ordered by attempt.
    pub(crate) async fn list_attempts(
        &self,
        run: RunId,
        turn_no: u32,
    ) -> StoreResult<Vec<TurnRecord>> {
        let st = self.state();
        Ok(st.attempts(run, turn_no).into_iter().cloned().collect())
    }

    /// `TurnStore::list_turns`: every attempt of the run, ordered by `(turn_no, attempt)`.
    pub(crate) async fn list_turns(&self, run: RunId) -> StoreResult<Vec<TurnRecord>> {
        let st = self.state();
        let mut rows: Vec<TurnRecord> = st
            .turns
            .values()
            .filter(|t| t.run_id == run)
            .cloned()
            .collect();
        rows.sort_by_key(|t| (t.turn_no, t.attempt));
        Ok(rows)
    }

    /// `TurnStore::mark_turn_running`: `starting → running` with the pid and `running_at_ms`; on a `paused` attempt
    /// only those two (state stays `paused`); on any other state a no-op returning the record. Each write takes a
    /// new `change_seq`.
    pub(crate) async fn mark_turn_running(
        &self,
        turn: TurnId,
        pid: Option<u32>,
        now: EpochMs,
    ) -> StoreResult<TurnRecord> {
        let mut st = self.state();
        let row = turn_row(&st, turn)?.clone();
        let state = match row.state {
            AttemptState::Starting => AttemptState::Running,
            AttemptState::Paused => AttemptState::Paused,
            AttemptState::Running | AttemptState::Finished | AttemptState::Abandoned => {
                return Ok(row);
            }
        };
        if pid == Some(0) {
            return Err(constraint("turns_provider_pid_check"));
        }
        let mut run = run_row(&st, row.run_id)?.clone();
        let next = TurnRecord {
            state,
            provider_pid: pid,
            running_at_ms: Some(now),
            change_seq: next_change_seq(&mut run),
            ..row
        };
        st.runs.insert(run.run_id, run);
        st.turns.insert(turn, next.clone());
        Ok(next)
    }

    /// `TurnStore::set_turn_paused`: `starting | running → paused` with `emit`. A stored reason wins and is returned
    /// to every caller without a write; an ended attempt without one → `StaleState { entity: "turn" }`.
    pub(crate) async fn set_turn_paused(
        &self,
        turn: TurnId,
        reason: PauseReason,
        now: EpochMs,
        emit: Emit,
    ) -> StoreResult<PauseReason> {
        let ws = turn_workspace(&self.state(), turn)?;
        self.transact(ws, move |st| {
            let row = turn_row(st, turn)?;
            if let Some(stored) = row.pause_reason {
                return Ok(Planned::nothing(stored));
            }
            let Some(mut next) = paused(row, reason, now) else {
                return Err(StoreError::stale(
                    "turn",
                    &["starting", "running", "paused"],
                    row.state.as_str(),
                ));
            };
            let mut run = run_row(st, row.run_id)?.clone();
            next.change_seq = next_change_seq(&mut run);
            Ok(Planned::write(reason, emit, move |st: &mut MemState| {
                st.runs.insert(run.run_id, run);
                st.turns.insert(next.turn_id, next);
            }))
        })
    }

    /// `TurnStore::revoke_turn_token`: closes an open attempt to admission (`mcp_token_revoked_at_ms`, kept once
    /// set, also without a token hash) and ORs `facts` into the two sticky flags. Writes only what changes; an ended
    /// attempt is unchanged.
    pub(crate) async fn revoke_turn_token(
        &self,
        turn: TurnId,
        facts: StopFacts,
        now: EpochMs,
    ) -> StoreResult<()> {
        let mut st = self.state();
        let row = turn_row(&st, turn)?.clone();
        if !row.state.is_open() {
            return Ok(());
        }
        let mut next = TurnRecord {
            mcp_token_revoked_at_ms: row.mcp_token_revoked_at_ms.or(Some(now)),
            stop_violation: row.stop_violation || facts.violation,
            stop_refusal: row.stop_refusal || facts.refusal,
            ..row.clone()
        };
        if next == row {
            return Ok(());
        }
        let mut run = run_row(&st, row.run_id)?.clone();
        next.change_seq = next_change_seq(&mut run);
        st.runs.insert(run.run_id, run);
        st.turns.insert(turn, next);
        Ok(())
    }

    /// `TurnStore::end_turn` (spec 13 §12, §13; spec 12 §4.2 steps 7 and 10): one transaction that finishes the
    /// attempt with its outcome, usage, timings, vendor session id, end kind and step result, revokes its token,
    /// writes `runs.vendor_session` (not for `not_started`), counts the turn in `turns_used` once, sets
    /// `usage_incomplete`, applies receipt rules (d) and (f) to the run's calls and clears `receipt_turn_no` after a
    /// failed outcome. A `finished` attempt returns its stored record and writes nothing; an abandoned one →
    /// `IllegalTransition`.
    pub(crate) async fn end_turn(
        &self,
        turn: TurnId,
        end: AttemptEnd,
        emit: Emit,
    ) -> StoreResult<TurnRecord> {
        let ws = turn_workspace(&self.state(), turn)?;
        self.transact(ws, move |st| {
            let row = turn_row(st, turn)?;
            match row.state {
                AttemptState::Finished => return Ok(Planned::nothing(row.clone())),
                AttemptState::Abandoned => {
                    return Err(StoreError::IllegalTransition {
                        entity: "turn",
                        from: row.state.as_str().to_owned(),
                        to: AttemptState::Finished.as_str().to_owned(),
                    });
                }
                AttemptState::Starting | AttemptState::Running | AttemptState::Paused => {}
            }
            check_end(row, &end, &emit)?;
            let not_started = end.outcome == AttemptOutcome::NotStarted;
            let mut run = run_row(st, row.run_id)?.clone();
            let usage = stored_usage(&end);
            let counted_before = st.turns.values().any(|t| {
                t.run_id == row.run_id
                    && t.turn_no == row.turn_no
                    && t.turn_id != turn
                    && t.state == AttemptState::Finished
                    && t.outcome != Some(AttemptOutcome::NotStarted)
            });
            let interrupted_unsent = end.outcome == AttemptOutcome::Interrupted && !end.prompt_sent;
            if !not_started && !interrupted_unsent && !counted_before {
                run.turns_used = run.turns_used.saturating_add(1);
            }
            if !not_started {
                if usage.source() == UsageSource::Unavailable {
                    run.usage_incomplete = true;
                }
                // NULL when None, as spec 13 §12 and §13 say; spec 12 §4.1 and §18 read "None leaves it
                // unchanged". The gap is reported for the specs to settle.
                run.vendor_session = match &end.run_vendor_session {
                    Some(v) => Some(
                        serde_json::to_value(v)
                            .map_err(|_| constraint("runs_vendor_session_check"))?,
                    ),
                    None => None,
                };
            }
            let next = TurnRecord {
                model: end.model.clone().or_else(|| row.model.clone()),
                state: AttemptState::Finished,
                outcome: Some(end.outcome),
                outcome_detail: end.outcome_detail.clone(),
                end_kind: end.end_kind.clone(),
                step_result: end.step_result.clone(),
                mcp_token_revoked_at_ms: row.mcp_token_revoked_at_ms.or(Some(end.now)),
                vendor_session_id: end
                    .vendor_session
                    .as_ref()
                    .map(|v| v.vendor_session_id.clone()),
                change_seq: next_change_seq(&mut run),
                input_tokens: usage.input_tokens.value,
                cache_read_input_tokens: usage.cache_read_input_tokens.value,
                cache_write_input_tokens: usage.cache_write_input_tokens.value,
                output_tokens: usage.output_tokens.value,
                reasoning_output_tokens: usage.reasoning_output_tokens.value,
                usage_source: usage.source(),
                usage_field_sources: field_sources(&usage),
                usage_raw: (!usage.raw.is_null()).then(|| usage.raw.clone()),
                cost_estimate_usd_micros: end.cost_estimate_usd_micros,
                compacted: end.compacted,
                exit_code: end.exit_code,
                ttft_ms: end.ttft_ms,
                latency_ms: end.latency_ms,
                ended_at_ms: Some(end.now),
                ..row.clone()
            };
            // The calls after the turn row (spec 13 §13: the guard reads the updated turn), in call-id order.
            let rule_d = owes_by_rule_d(&end);
            let mut calls: Vec<CallRecord> = st
                .calls
                .values()
                .filter(|c| c.run_id == row.run_id)
                .filter_map(|c| receipt_change(c, &next, &end, rule_d))
                .collect();
            for call in &mut calls {
                call.change_seq = next_change_seq(&mut run);
            }
            let stored = next.clone();
            Ok(Planned::write(next, emit, move |st: &mut MemState| {
                st.runs.insert(run.run_id, run);
                st.turns.insert(stored.turn_id, stored);
                for call in calls {
                    st.calls.insert(call.call_id, call);
                }
            }))
        })
    }
}

#[cfg(test)]
pub(super) mod seeds;
#[cfg(test)]
mod tests;
