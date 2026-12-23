//! Spec 13's `RunStore` methods on [`MemControlStore`] (spec 13 §6.3, §7.3, §10.2, §10.3, §12, §13; spec 12 §3),
//! except `request_cancel` and the cascades of `set_run_status` to `failed`, which P13' adds with the approvals
//! (the table in [`super::control`]).
//!
//! Each method has its trait's signature and runs as an inherent method until the `impl RunStore for MemControlStore`
//! block lands. Every write runs in [`MemControlStore::transact`]; the run's workspace (immutable) names the audit
//! chain.
//!
//! Rules:
//! - `create_run` dedupes by `run_id` within the workspace (a `run_id` of another workspace → `AlreadyExists`), then
//!   by `(workspace, client_request_id)`; a replay returns `Created::Existing` and applies no `Emit`. A new run starts
//!   `queued` with its initial messages at seq 1..n. Until `m4-runtime` the one taint source is `TaintSource::None`
//!   (spec 12 §3.3, D-92): a fresh run, taint 0, no inherited origins. A `NewRun` that names a parent run or a
//!   schedule with it would be a derived run started untainted (INV-10), so it is refused with the input rule
//!   `Constraint { name: "runs_taint_source" }` ([`RUNS_TAINT_SOURCE_RULE`]), nothing written.
//! - The foreign key `runs_policy_version_id_fkey` is not checked here yet: spec 07's `MemPolicyVersionState` has
//!   no lookup by id without side effects (its reads record MAC findings). So this store accepts a run whose policy
//!   version has no row, which the PostgreSQL store refuses; a contract case records a version before its first
//!   run (`store::contract::runs`), and the direct tests here do not. The check belongs after
//!   `runs_workspace_id_fkey` once the policy crate offers such a lookup.
//! - `set_run_status` is the CAS of spec 13 §13 in this order: an identical change (status, `wait`, `fail_kind`,
//!   `blocked_reason`, `status_detail`) is a replay without `Emit`; a current status outside `c.from` →
//!   `StaleState { entity: "run" }`; a move the `runs_guard` trigger refuses (out of a terminal status, back to
//!   `queued`) → `IllegalTransition`; then the `CHECK`s (`runs_check2`: `fail_kind` iff `failed`; `runs_check3`:
//!   `wait` iff a waiting status; `runs_status_detail_check`; `runs_wait_key_check`) → `Constraint`. A waiting
//!   status may be rewritten to itself with another `wait`, and any non-terminal status to itself with another
//!   detail (spec 12 §9.1 records the provider-error decision in `status_detail` while `running`).
//! - Taint and both origin sets only grow (spec 14 INV-10): a change that adds nothing is a replay without `Emit`.

use daromadar_types::{EpochMs, ProviderId, RunId, TaintSet, TriggerOrigin, WorkspaceId};

use super::control::Planned;
use super::tenancy::{chars_in, check, constraint, not_found, pattern};
use super::transcript::message_row;
use super::{MemControlStore, MemState};
use crate::store::conventions::RUNS_TAINT_SOURCE_RULE;
use crate::store::{
    Created, Cursor, Emit, MessageRecord, NewMessage, NewRun, Page, PageReq, RunFilter, RunRecord,
    RunStatus, RunStatusChange, StoreError, StoreResult, TaintSource, TaintState,
};

/// SQLSTATE `22003` (numeric value out of range): what PostgreSQL raises when a counter would overflow.
pub(super) const OUT_OF_RANGE_SQLSTATE: &str = "22003";

/// `n + by`, or the out-of-range error PostgreSQL gives for a counter that cannot grow further.
pub(super) fn bump(n: u64, by: u64) -> StoreResult<u64> {
    n.checked_add(by).ok_or_else(|| StoreError::Backend {
        sqlstate: OUT_OF_RANGE_SQLSTATE.to_owned(),
    })
}

/// `^[A-Za-z0-9._:-]{1,128}$` (`runs_client_request_id_check`).
fn client_request_id_ok(s: &str) -> bool {
    let class = |b: u8| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b':' | b'-');
    pattern(s, class, class, 0, 127)
}

/// `^[a-z0-9_-]{1,64}$` (`runs_routing_role_check`).
fn routing_role_ok(s: &str) -> bool {
    let class = |b: u8| b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'_' | b'-');
    pattern(s, class, class, 0, 63)
}

/// `^[a-z][a-z0-9_]{0,63}$` (`runs_workflow_name_check`).
fn workflow_name_ok(s: &str) -> bool {
    pattern(
        s,
        |b| b.is_ascii_lowercase(),
        |b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_',
        0,
        63,
    )
}

/// `^[a-z_]+(:[A-Za-z0-9_-]{1,64}){0,3}$` (`runs_wait_key_check`): every key of spec 12 §9.1 has this shape.
pub(super) fn wait_key_ok(s: &str) -> bool {
    let mut parts = s.split(':');
    let head_ok = parts
        .next()
        .is_some_and(|h| !h.is_empty() && h.bytes().all(|b| b.is_ascii_lowercase() || b == b'_'));
    let segment = |b: u8| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-');
    let tail: Vec<&str> = parts.collect();
    head_ok && tail.len() <= 3 && tail.iter().all(|p| pattern(p, segment, segment, 0, 63))
}

/// The `runs_guard` trigger's status rules (spec 13 §6.3, §7.3): nothing leaves a terminal status, and nothing
/// returns to `queued`. Every other move, a status to itself included, passes.
pub(super) fn run_status_edge(from: RunStatus, to: RunStatus) -> bool {
    !from.is_terminal() && (to != RunStatus::Queued || from == RunStatus::Queued)
}

/// `true` when `c` would write exactly the row's current status columns (spec 13 §7: an idempotent replay).
fn is_replay(cur: &RunRecord, c: &RunStatusChange) -> bool {
    cur.status == c.to
        && cur.wait() == c.wait
        && cur.fail_kind == c.fail_kind
        && cur.blocked_reason == c.blocked_reason
        && cur.status_detail == c.status_detail
}

/// The row after `set_run_status(c)`, or `None` for a replay, checked in the order of the module docs. P13' adds
/// the cascade of a change to `failed` on top of this (spec 12 §3.2).
pub(super) fn plan_status(cur: &RunRecord, c: &RunStatusChange) -> StoreResult<Option<RunRecord>> {
    if is_replay(cur, c) {
        return Ok(None);
    }
    if !c.from.contains(&cur.status) {
        return Err(StoreError::StaleState {
            entity: "run",
            expected: c.from.iter().map(|s| s.as_str()).collect(),
            actual: cur.status.as_str().to_owned(),
        });
    }
    if !run_status_edge(cur.status, c.to) {
        return Err(StoreError::IllegalTransition {
            entity: "run",
            from: cur.status.as_str().to_owned(),
            to: c.to.as_str().to_owned(),
        });
    }
    check(&[
        (
            (c.to == RunStatus::Failed) == c.fail_kind.is_some(),
            "runs_check2",
        ),
        (c.to.is_waiting() == c.wait.is_some(), "runs_check3"),
        (c.status_detail.is_object(), "runs_status_detail_check"),
        (
            c.wait.as_ref().is_none_or(|w| wait_key_ok(&w.key)),
            "runs_wait_key_check",
        ),
    ])?;
    let mut next = cur.clone();
    next.status = c.to;
    next.wait_key = c.wait.as_ref().map(|w| w.key.clone());
    next.wait_deadline_ms = c.wait.as_ref().and_then(|w| w.deadline_ms);
    next.fail_kind = c.fail_kind;
    next.blocked_reason = c.blocked_reason;
    next.status_detail = c.status_detail.clone();
    next.updated_at_ms = c.now;
    if c.to == RunStatus::Running && next.started_at_ms.is_none() {
        next.started_at_ms = Some(c.now);
    }
    if c.to.is_terminal() {
        next.finished_at_ms = Some(c.now);
    }
    Ok(Some(next))
}

/// `into ∪= add`, keeping the first occurrence of each origin; `true` when something was added.
pub(super) fn grow_origins(into: &mut Vec<String>, add: impl IntoIterator<Item = String>) -> bool {
    let before = into.len();
    for origin in add {
        if !into.contains(&origin) {
            into.push(origin);
        }
    }
    into.len() > before
}

/// The run row and initial messages `create_run` inserts, checked in PostgreSQL's order: the taint source, the
/// `runs_guard` insert rule, the `CHECK`s by name, then the foreign keys, then each message.
fn new_run_rows(
    st: &MemState,
    r: &NewRun,
    initial: Vec<NewMessage>,
) -> StoreResult<(RunRecord, Vec<MessageRecord>)> {
    match r.taint_source {
        TaintSource::None => {
            if r.parent_run_id.is_some() || r.schedule_id.is_some() {
                return Err(constraint(RUNS_TAINT_SOURCE_RULE));
            }
        }
    }
    if r.trigger_origin == TriggerOrigin::Followup && r.parent_run_id.is_none() {
        return Err(constraint("runs_guard"));
    }
    let scheduled = r.trigger_origin == TriggerOrigin::Scheduled;
    let schedule_kind = matches!(
        r.trigger_origin,
        TriggerOrigin::Scheduled | TriggerOrigin::Followup
    );
    check(&[
        (r.budget_limits.is_object(), "runs_budget_limits_check"),
        (!scheduled || r.schedule_id.is_some(), "runs_check6"),
        (schedule_kind || r.schedule_id.is_none(), "runs_check7"),
        (
            r.client_request_id
                .as_deref()
                .is_none_or(client_request_id_ok),
            "runs_client_request_id_check",
        ),
        (routing_role_ok(&r.routing_role), "runs_routing_role_check"),
        (chars_in(&r.title, 1, 300), "runs_title_check"),
        (
            workflow_name_ok(&r.workflow_name),
            "runs_workflow_name_check",
        ),
        (r.workflow_version >= 1, "runs_workflow_version_check"),
    ])?;
    // Foreign keys in the order the migrations create them (runs_policy_version_id_fkey: see the module docs).
    if !st.workspaces.contains_key(&r.workspace_id) {
        return Err(constraint("runs_workspace_id_fkey"));
    }
    if !st
        .actors
        .get(&r.actor_id)
        .is_some_and(|a| a.workspace_id == r.workspace_id)
    {
        return Err(constraint("runs_workspace_id_actor_id_fkey"));
    }
    if r.skill_id.is_some() {
        // No skill row exists before `m4-runtime` (`SkillStore`).
        return Err(constraint("runs_workspace_id_skill_id_fkey"));
    }
    let mut trusted = Vec::new();
    grow_origins(&mut trusted, r.trusted_origins.iter().cloned());
    let run = RunRecord {
        run_id: r.run_id,
        workspace_id: r.workspace_id,
        actor_id: r.actor_id,
        parent_run_id: r.parent_run_id,
        trigger_origin: r.trigger_origin,
        schedule_id: r.schedule_id,
        skill_id: r.skill_id,
        client_request_id: r.client_request_id.clone(),
        title: r.title.clone(),
        routing_role: r.routing_role.clone(),
        workflow_name: r.workflow_name.clone(),
        workflow_version: r.workflow_version,
        policy_version_id: r.policy_version_id,
        rules_digest: r.rules_digest,
        status: RunStatus::Queued,
        status_detail: serde_json::Value::Object(serde_json::Map::new()),
        wait_key: None,
        wait_deadline_ms: None,
        blocked_reason: None,
        fail_kind: None,
        taint: TaintSet::EMPTY,
        tainted_at_ms: None,
        trusted_origins: trusted,
        workspace_origins: Vec::new(),
        budget_limits: r.budget_limits.clone(),
        tokens_used: 0,
        turns_used: 0,
        consecutive_tool_errors: 0,
        consecutive_unknown_usage: 0,
        usage_incomplete: false,
        last_message_seq: 0,
        last_change_seq: 0,
        current_provider_id: None,
        vendor_session: None,
        trace_id: r.trace_id,
        created_at_ms: r.now,
        engine_started_at_ms: None,
        started_at_ms: None,
        updated_at_ms: r.now,
        cancel_requested_at_ms: None,
        engine_cancelled_at_ms: None,
        finished_at_ms: None,
    };
    let mut messages: Vec<MessageRecord> = Vec::with_capacity(initial.len());
    for m in initial {
        let seq = bump(run.last_message_seq, 1 + messages.len() as u64)?;
        let row = message_row(st, &run, &messages, seq, m, None)?;
        messages.push(row);
    }
    let mut run = run;
    run.last_message_seq = messages.len() as u64;
    Ok((run, messages))
}

#[allow(
    dead_code,
    reason = "inherent `RunStore` methods; the trait impl that calls them lands with P13' (module docs)"
)]
impl MemControlStore {
    /// `RunStore::create_run` (spec 13 §10.2 step 1, §10.3; spec 12 §3.3 step 2).
    pub(crate) async fn create_run(
        &self,
        r: NewRun,
        initial: Vec<NewMessage>,
        emit: Emit,
    ) -> StoreResult<Created<RunRecord>> {
        self.transact(r.workspace_id, move |st| {
            if let Some(found) = st.runs.get(&r.run_id) {
                if found.workspace_id != r.workspace_id {
                    return Err(StoreError::AlreadyExists { entity: "runs" });
                }
                return Ok(Planned::nothing(Created::Existing(found.clone())));
            }
            if let Some(crid) = &r.client_request_id {
                let same = st.runs.values().find(|o| {
                    o.workspace_id == r.workspace_id && o.client_request_id.as_ref() == Some(crid)
                });
                if let Some(found) = same {
                    return Ok(Planned::nothing(Created::Existing(found.clone())));
                }
            }
            let (run, messages) = new_run_rows(st, &r, initial)?;
            let out = run.clone();
            Ok(Planned::write(
                Created::Created(out),
                emit,
                move |st: &mut MemState| {
                    for m in messages {
                        st.messages.insert((m.run_id, m.seq), m);
                    }
                    st.runs.insert(run.run_id, run);
                },
            ))
        })
    }

    /// `RunStore::mark_engine_started`: sets `engine_started_at_ms`; a no-op when set.
    pub(crate) async fn mark_engine_started(&self, run: RunId, now: EpochMs) -> StoreResult<()> {
        let ws = self.run_ws(run)?;
        self.transact(ws, move |st| {
            let r = st.runs.get(&run).ok_or_else(|| not_found("run"))?;
            if r.engine_started_at_ms.is_some() {
                return Ok(Planned::nothing(()));
            }
            Ok(Planned::write(
                (),
                Emit::none(),
                move |st: &mut MemState| {
                    if let Some(r) = st.runs.get_mut(&run) {
                        r.engine_started_at_ms = Some(now);
                    }
                },
            ))
        })
    }

    /// `RunStore::runs_missing_engine_start`: no engine start, no cancel request, created before `older_than`; by
    /// `(created_at_ms, run_id)`, at most `limit`.
    pub(crate) async fn runs_missing_engine_start(
        &self,
        older_than: EpochMs,
        limit: u32,
    ) -> StoreResult<Vec<RunRecord>> {
        let st = self.state();
        let mut rows: Vec<&RunRecord> = st
            .runs
            .values()
            .filter(|r| {
                r.engine_started_at_ms.is_none()
                    && r.cancel_requested_at_ms.is_none()
                    && r.created_at_ms < older_than
            })
            .collect();
        rows.sort_by_key(|r| (r.created_at_ms, r.run_id));
        Ok(rows.into_iter().take(limit as usize).cloned().collect())
    }

    /// `RunStore::runs_cancel_undelivered`: a cancel request without `engine_cancelled_at_ms`; by
    /// `(cancel_requested_at_ms, run_id)`, at most `limit`.
    pub(crate) async fn runs_cancel_undelivered(&self, limit: u32) -> StoreResult<Vec<RunRecord>> {
        let st = self.state();
        let mut rows: Vec<&RunRecord> = st
            .runs
            .values()
            .filter(|r| r.cancel_requested_at_ms.is_some() && r.engine_cancelled_at_ms.is_none())
            .collect();
        rows.sort_by_key(|r| (r.cancel_requested_at_ms, r.run_id));
        Ok(rows.into_iter().take(limit as usize).cloned().collect())
    }

    /// `RunStore::mark_engine_cancelled`: sets `engine_cancelled_at_ms` once; a run without a cancel request →
    /// `Constraint { name: "runs_check5" }`.
    pub(crate) async fn mark_engine_cancelled(&self, run: RunId, now: EpochMs) -> StoreResult<()> {
        let ws = self.run_ws(run)?;
        self.transact(ws, move |st| {
            let r = st.runs.get(&run).ok_or_else(|| not_found("run"))?;
            if r.engine_cancelled_at_ms.is_some() {
                return Ok(Planned::nothing(()));
            }
            check(&[(r.cancel_requested_at_ms.is_some(), "runs_check5")])?;
            Ok(Planned::write(
                (),
                Emit::none(),
                move |st: &mut MemState| {
                    if let Some(r) = st.runs.get_mut(&run) {
                        r.engine_cancelled_at_ms = Some(now);
                    }
                },
            ))
        })
    }

    /// `RunStore::run`: only a run of `ws`.
    pub(crate) async fn run(&self, ws: WorkspaceId, run: RunId) -> StoreResult<RunRecord> {
        self.state()
            .runs
            .get(&run)
            .filter(|r| r.workspace_id == ws)
            .cloned()
            .ok_or_else(|| not_found("run"))
    }

    /// `RunStore::list_runs`: the runs of `f.workspace` that match the filter, newest first by the keyset
    /// `(created_at_ms, run_id)` (spec 13 §8), after `page.after`; `next` is the cursor of the last row when more
    /// rows follow.
    pub(crate) async fn list_runs(
        &self,
        f: RunFilter,
        page: PageReq,
    ) -> StoreResult<Page<RunRecord>> {
        let st = self.state();
        let mut rows: Vec<&RunRecord> = st
            .runs
            .values()
            .filter(|r| {
                r.workspace_id == f.workspace
                    && (f.statuses.is_empty() || f.statuses.contains(&r.status))
                    && f.origin.is_none_or(|o| r.trigger_origin == o)
                    && f.provider
                        .as_ref()
                        .is_none_or(|p| r.current_provider_id.as_ref() == Some(p))
                    && f.since_ms.is_none_or(|s| r.created_at_ms >= s)
                    && page
                        .after
                        .is_none_or(|c| (r.created_at_ms, r.run_id.as_uuid()) < (c.sort_key, c.id))
            })
            .collect();
        rows.sort_by_key(|r| std::cmp::Reverse((r.created_at_ms, r.run_id)));
        let limit = page.effective_limit() as usize;
        let next = (rows.len() > limit).then(|| {
            let last = rows[limit - 1];
            Cursor {
                sort_key: last.created_at_ms,
                id: last.run_id.as_uuid(),
            }
        });
        Ok(Page {
            items: rows.into_iter().take(limit).cloned().collect(),
            next,
        })
    }

    /// `RunStore::set_run_status` without the cascade of a change to `failed` (P13'; module docs).
    pub(crate) async fn set_run_status(
        &self,
        run: RunId,
        c: RunStatusChange,
        emit: Emit,
    ) -> StoreResult<RunRecord> {
        let ws = self.run_ws(run)?;
        self.transact(ws, move |st| {
            let cur = st.runs.get(&run).ok_or_else(|| not_found("run"))?;
            match plan_status(cur, &c)? {
                None => Ok(Planned::nothing(cur.clone())),
                Some(next) => {
                    let out = next.clone();
                    Ok(Planned::write(out, emit, move |st: &mut MemState| {
                        st.runs.insert(run, next);
                    }))
                }
            }
        })
    }

    /// `RunStore::add_run_taint`: `taint |= bits`, `tainted_at_ms = now` when the taint becomes non-empty; a call
    /// that adds no bit writes nothing and applies no `Emit` (SEC-TNT-02).
    pub(crate) async fn add_run_taint(
        &self,
        run: RunId,
        bits: TaintSet,
        now: EpochMs,
        emit: Emit,
    ) -> StoreResult<TaintState> {
        let ws = self.run_ws(run)?;
        self.transact(ws, move |st| {
            let r = st.runs.get(&run).ok_or_else(|| not_found("run"))?;
            let taint = r.taint.union(bits);
            if taint == r.taint {
                return Ok(Planned::nothing(TaintState {
                    taint: r.taint,
                    tainted_at_ms: r.tainted_at_ms,
                }));
            }
            let after = TaintState {
                taint,
                tainted_at_ms: r.tainted_at_ms.or(Some(now)),
            };
            Ok(Planned::write(after, emit, move |st: &mut MemState| {
                if let Some(r) = st.runs.get_mut(&run) {
                    r.taint = after.taint;
                    r.tainted_at_ms = after.tainted_at_ms;
                }
            }))
        })
    }

    /// `RunStore::add_trusted_origins`: `trusted_origins ∪= origins`, without duplicates and in first-seen order, so
    /// the length is the version `RecheckBasis` compares.
    pub(crate) async fn add_trusted_origins(
        &self,
        run: RunId,
        origins: Vec<String>,
        _now: EpochMs,
    ) -> StoreResult<()> {
        let ws = self.run_ws(run)?;
        self.transact(ws, move |st| {
            let r = st.runs.get(&run).ok_or_else(|| not_found("run"))?;
            let mut grown = r.trusted_origins.clone();
            if !grow_origins(&mut grown, origins) {
                return Ok(Planned::nothing(()));
            }
            Ok(Planned::write(
                (),
                Emit::none(),
                move |st: &mut MemState| {
                    if let Some(r) = st.runs.get_mut(&run) {
                        r.trusted_origins = grown;
                    }
                },
            ))
        })
    }

    /// `RunStore::set_current_provider`: `runs.current_provider_id`; the same provider again is a replay.
    pub(crate) async fn set_current_provider(
        &self,
        run: RunId,
        p: ProviderId,
        _now: EpochMs,
        emit: Emit,
    ) -> StoreResult<()> {
        let ws = self.run_ws(run)?;
        self.transact(ws, move |st| {
            let r = st.runs.get(&run).ok_or_else(|| not_found("run"))?;
            if r.current_provider_id.as_ref() == Some(&p) {
                return Ok(Planned::nothing(()));
            }
            Ok(Planned::write((), emit, move |st: &mut MemState| {
                if let Some(r) = st.runs.get_mut(&run) {
                    r.current_provider_id = Some(p);
                }
            }))
        })
    }

    /// The workspace of a run (immutable, `runs_guard`), for the transaction's audit chain.
    pub(super) fn run_ws(&self, run: RunId) -> StoreResult<WorkspaceId> {
        self.state()
            .runs
            .get(&run)
            .map(|r| r.workspace_id)
            .ok_or_else(|| not_found("run"))
    }
}

#[cfg(test)]
mod redteam;

#[cfg(test)]
mod tests {
    use daromadar_audit::AuditLog;
    use daromadar_otel::outbox::{AnalyticsTable, OutboxRecord};
    use daromadar_types::{ScheduleId, SkillId, TriggerOrigin, TrustLevel};
    use serde_json::json;

    use super::*;
    use crate::store::mem::tenancy::testkit::*;
    use crate::store::{
        BlockedReason, FailKind, MessageKind, NewNotification, NotificationKind, NotificationTrust,
        Severity, WaitRef,
    };
    use daromadar_types::{MessageId, NotificationId};

    fn message(n: u128, kind: MessageKind) -> NewMessage {
        NewMessage {
            message_id: MessageId::from_uuid(uuid(0x2000 + n)),
            kind,
            trust: TrustLevel::Owner,
            taint: TaintSet::EMPTY,
            content: json!({"text": format!("m{n}")}),
            content_digest: [u8::try_from(n).unwrap(); 32],
            turn_no: None,
            turn_id: None,
            call_id: None,
            artifact_id: None,
            provider_id: None,
            is_final: false,
            provider_visible: true,
            created_at_ms: T0,
        }
    }

    fn change(from: &[RunStatus], to: RunStatus, wait: Option<WaitRef>) -> RunStatusChange {
        RunStatusChange {
            from: from.to_vec(),
            to,
            wait,
            fail_kind: (to == RunStatus::Failed).then_some(FailKind::Internal),
            blocked_reason: None,
            status_detail: json!({}),
            now: T0 + 50,
        }
    }

    async fn store_with_run() -> MemControlStore {
        let store = store().await;
        store
            .create_run(new_run(1, 1), vec![], Emit::none())
            .await
            .unwrap();
        store
    }

    async fn status(store: &MemControlStore, c: RunStatusChange) -> StoreResult<RunRecord> {
        store
            .set_run_status(run_id(1), c, Emit::audit([ws_event(run_id(1))]))
            .await
    }

    fn stale(expected: &[RunStatus], actual: RunStatus) -> StoreResult<()> {
        Err(StoreError::StaleState {
            entity: "run",
            expected: expected.iter().map(|s| s.as_str()).collect(),
            actual: actual.as_str().into(),
        })
    }

    fn violates(name: &str) -> StoreResult<()> {
        Err(constraint(name))
    }

    #[test]
    fn patterns_follow_the_check_regexes() {
        for ok in [
            "approval:A",
            "answer:0193f2",
            "unseal:init:k",
            "unseal:exec:id:u",
            "resume:3",
            "a_b",
        ] {
            assert!(wait_key_ok(ok), "{ok}");
        }
        let long = format!("x:{}", "a".repeat(65));
        for bad in [
            "",
            ":a",
            "Approval:A",
            "a:",
            "a:b:c:d:e",
            "a:b c",
            long.as_str(),
            "a::b",
        ] {
            assert!(!wait_key_ok(bad), "{bad}");
        }
        assert!(wait_key_ok(&format!("x:{}", "a".repeat(64))));
        assert!(client_request_id_ok("sched:0193:1767225600000") && !client_request_id_ok("a b"));
        assert!(client_request_id_ok(&"a".repeat(128)) && !client_request_id_ok(&"a".repeat(129)));
        assert!(routing_role_ok("default") && !routing_role_ok("Default") && !routing_role_ok(""));
        assert!(
            workflow_name_ok("agent_run") && !workflow_name_ok("1run") && !workflow_name_ok("a-b")
        );
        assert!(run_status_edge(RunStatus::Queued, RunStatus::Queued));
        assert!(!run_status_edge(RunStatus::Running, RunStatus::Queued));
        assert!(!run_status_edge(RunStatus::Completed, RunStatus::Completed));
        assert!(bump(u64::MAX, 1).is_err() && bump(1, 2).unwrap() == 3);
    }

    #[tokio::test]
    async fn create_run_dedupes_run_id_and_client_request_id() {
        let store = store().await;
        let first = NewRun {
            client_request_id: Some("req-1".into()),
            ..new_run(1, 1)
        };
        let created = store
            .create_run(
                first.clone(),
                vec![message(1, MessageKind::OwnerInput)],
                Emit::audit([ws_event(run_id(1))]),
            )
            .await
            .unwrap();
        assert!(created.is_created());
        let run = created.into_inner();
        assert_eq!(
            (run.status, run.taint, run.tainted_at_ms),
            (RunStatus::Queued, TaintSet::EMPTY, None)
        );
        assert_eq!(
            (run.created_at_ms, run.updated_at_ms, run.last_message_seq),
            (T0 + 1, T0 + 1, 1)
        );
        // The same run id again, also with other contents: the stored row, no Emit, no message.
        let again = NewRun {
            title: "other".into(),
            ..first.clone()
        };
        let replay = store
            .create_run(
                again,
                vec![message(2, MessageKind::OwnerInput)],
                Emit::audit([ws_event(run_id(1))]),
            )
            .await
            .unwrap();
        assert_eq!(replay, Created::Existing(run.clone()));
        // Another run id with the same client request id: the first run.
        let by_crid = NewRun {
            run_id: run_id(2),
            ..first.clone()
        };
        let replay = store
            .create_run(by_crid, vec![], Emit::audit([sys_event()]))
            .await
            .unwrap();
        assert_eq!(replay, Created::Existing(run.clone()));
        // The same client request id in another workspace is another run.
        let other_ws = NewRun {
            run_id: run_id(3),
            ..new_run(2, 3)
        };
        let other_ws = NewRun {
            client_request_id: Some("req-1".into()),
            ..other_ws
        };
        assert!(
            store
                .create_run(other_ws, vec![], Emit::none())
                .await
                .unwrap()
                .is_created()
        );
        // A run id taken by another workspace is not returned across workspaces.
        let collide = NewRun {
            run_id: run_id(1),
            ..new_run(2, 4)
        };
        assert_same!(
            store
                .create_run(collide, vec![], Emit::none())
                .await
                .map(|_| ()),
            Err::<(), _>(StoreError::AlreadyExists { entity: "runs" })
        );
        assert_eq!(store.state().messages.len(), 1);
        assert_eq!(
            chain_types(&store, 1).await,
            ["audit.chain_created", "run.status_changed"]
        );
        assert_eq!(chain_types(&store, 2).await, ["audit.chain_created"]);
    }

    #[tokio::test]
    async fn create_run_appends_initial_messages_from_seq_1() {
        let store = store().await;
        let initial = vec![
            message(1, MessageKind::OwnerInput),
            message(2, MessageKind::Notice),
        ];
        let run = store
            .create_run(new_run(1, 1), initial, Emit::none())
            .await
            .unwrap()
            .into_inner();
        assert_eq!(run.last_message_seq, 2);
        let rows = store.messages_since(run_id(1), 0, 10).await.unwrap();
        let seqs: Vec<(u64, MessageKind)> = rows.iter().map(|m| (m.seq, m.kind)).collect();
        assert_eq!(
            seqs,
            [(1, MessageKind::OwnerInput), (2, MessageKind::Notice)]
        );
        assert!(
            rows.iter()
                .all(|m| m.workspace_id == ws(1) && m.redaction_no == 0)
        );
        // An invalid initial message refuses the whole run.
        let bad = NewMessage {
            content: json!("text"),
            ..message(3, MessageKind::OwnerInput)
        };
        assert_same!(
            store
                .create_run(new_run(1, 2), vec![bad], Emit::none())
                .await
                .map(|_| ()),
            violates("messages_content_check")
        );
        assert!(store.run(ws(1), run_id(2)).await.is_err());
        assert_eq!(store.state().messages.len(), 2);
    }

    #[tokio::test]
    async fn create_run_rows_follow_the_ddl() {
        let store = store().await;
        let base = || new_run(1, 1);
        let cases: Vec<(&str, NewRun, StoreResult<()>)> = vec![
            (
                "parent without a source",
                NewRun {
                    parent_run_id: Some(run_id(9)),
                    trigger_origin: TriggerOrigin::Followup,
                    ..base()
                },
                violates(RUNS_TAINT_SOURCE_RULE),
            ),
            (
                "schedule without a source",
                NewRun {
                    schedule_id: Some(ScheduleId::from_uuid(uuid(8))),
                    trigger_origin: TriggerOrigin::Scheduled,
                    ..base()
                },
                violates(RUNS_TAINT_SOURCE_RULE),
            ),
            (
                "followup without parent",
                NewRun {
                    trigger_origin: TriggerOrigin::Followup,
                    ..base()
                },
                violates("runs_guard"),
            ),
            (
                "scheduled without schedule",
                NewRun {
                    trigger_origin: TriggerOrigin::Scheduled,
                    ..base()
                },
                violates("runs_check6"),
            ),
            (
                "budget not an object",
                NewRun {
                    budget_limits: json!([]),
                    title: String::new(),
                    ..base()
                },
                violates("runs_budget_limits_check"),
            ),
            (
                "bad client request id",
                NewRun {
                    client_request_id: Some("a b".into()),
                    ..base()
                },
                violates("runs_client_request_id_check"),
            ),
            (
                "bad routing role",
                NewRun {
                    routing_role: "Default".into(),
                    ..base()
                },
                violates("runs_routing_role_check"),
            ),
            (
                "empty title",
                NewRun {
                    title: String::new(),
                    ..base()
                },
                violates("runs_title_check"),
            ),
            (
                "long title",
                NewRun {
                    title: "é".repeat(301),
                    ..base()
                },
                violates("runs_title_check"),
            ),
            (
                "bad workflow name",
                NewRun {
                    workflow_name: "Agent".into(),
                    ..base()
                },
                violates("runs_workflow_name_check"),
            ),
            (
                "workflow version 0",
                NewRun {
                    workflow_version: 0,
                    ..base()
                },
                violates("runs_workflow_version_check"),
            ),
            (
                "unknown workspace",
                NewRun {
                    workspace_id: ws(9),
                    ..base()
                },
                violates("runs_workspace_id_fkey"),
            ),
            (
                "actor of another workspace",
                NewRun {
                    actor_id: owner(2),
                    ..base()
                },
                violates("runs_workspace_id_actor_id_fkey"),
            ),
            (
                "unknown skill",
                NewRun {
                    skill_id: Some(SkillId::from_uuid(uuid(7))),
                    ..base()
                },
                violates("runs_workspace_id_skill_id_fkey"),
            ),
        ];
        for (what, r, want) in cases {
            assert_same!(
                store
                    .create_run(r, vec![], Emit::audit([ws_event(run_id(1))]))
                    .await
                    .map(|_| ()),
                want,
                "{what}"
            );
        }
        assert!(store.state().runs.is_empty());
        assert_eq!(chain_types(&store, 1).await, ["audit.chain_created"]);
        // Trusted origins are stored once each, in first-seen order; a title of 300 characters passes.
        let r = NewRun {
            title: "é".repeat(300),
            trusted_origins: vec![
                "https://b.example".into(),
                "https://a.example".into(),
                "https://b.example".into(),
            ],
            ..base()
        };
        let run = store
            .create_run(r, vec![], Emit::none())
            .await
            .unwrap()
            .into_inner();
        assert_eq!(
            run.trusted_origins,
            ["https://b.example", "https://a.example"]
        );
        assert!(
            run.workspace_origins.is_empty() && run.recheck_basis(vec![]).trusted_origins_len == 2
        );
    }

    #[tokio::test]
    async fn runs_missing_engine_start_until_marked() {
        let store = store().await;
        for n in [3, 1, 2] {
            store
                .create_run(new_run(1, n), vec![], Emit::none())
                .await
                .unwrap();
        }
        let listed = |rows: Vec<RunRecord>| rows.iter().map(|r| r.run_id).collect::<Vec<_>>();
        let all = store.runs_missing_engine_start(T0 + 10, 10).await.unwrap();
        assert_eq!(
            listed(all),
            [run_id(1), run_id(2), run_id(3)],
            "oldest first"
        );
        assert_eq!(
            listed(store.runs_missing_engine_start(T0 + 3, 10).await.unwrap()),
            [run_id(1), run_id(2)]
        );
        assert_eq!(
            listed(store.runs_missing_engine_start(T0 + 10, 1).await.unwrap()),
            [run_id(1)]
        );
        store.mark_engine_started(run_id(1), T0 + 5).await.unwrap();
        store.mark_engine_started(run_id(1), T0 + 6).await.unwrap();
        assert_eq!(
            store
                .run(ws(1), run_id(1))
                .await
                .unwrap()
                .engine_started_at_ms,
            Some(T0 + 5)
        );
        assert_eq!(
            listed(store.runs_missing_engine_start(T0 + 10, 10).await.unwrap()),
            [run_id(2), run_id(3)]
        );
        // A run with a cancel request is the cancel reconciler's, never started again.
        store
            .state()
            .runs
            .get_mut(&run_id(2))
            .unwrap()
            .cancel_requested_at_ms = Some(T0 + 7);
        assert_eq!(
            listed(store.runs_missing_engine_start(T0 + 10, 10).await.unwrap()),
            [run_id(3)]
        );
        assert_same!(
            store.mark_engine_started(run_id(9), T0).await,
            Err::<(), _>(not_found("run"))
        );
    }

    #[tokio::test]
    async fn engine_cancel_marked_once_after_a_cancel_request() {
        let store = store().await;
        for n in [1, 2, 3] {
            store
                .create_run(new_run(1, n), vec![], Emit::none())
                .await
                .unwrap();
        }
        assert_same!(
            store.mark_engine_cancelled(run_id(1), T0).await,
            violates("runs_check5")
        );
        {
            let mut st = store.state();
            st.runs.get_mut(&run_id(3)).unwrap().cancel_requested_at_ms = Some(T0 + 1);
            st.runs.get_mut(&run_id(1)).unwrap().cancel_requested_at_ms = Some(T0 + 2);
        }
        let listed = |rows: Vec<RunRecord>| rows.iter().map(|r| r.run_id).collect::<Vec<_>>();
        assert_eq!(
            listed(store.runs_cancel_undelivered(10).await.unwrap()),
            [run_id(3), run_id(1)]
        );
        assert_eq!(
            listed(store.runs_cancel_undelivered(1).await.unwrap()),
            [run_id(3)]
        );
        store
            .mark_engine_cancelled(run_id(3), T0 + 4)
            .await
            .unwrap();
        store
            .mark_engine_cancelled(run_id(3), T0 + 5)
            .await
            .unwrap();
        assert_eq!(
            store
                .run(ws(1), run_id(3))
                .await
                .unwrap()
                .engine_cancelled_at_ms,
            Some(T0 + 4)
        );
        assert_eq!(
            listed(store.runs_cancel_undelivered(10).await.unwrap()),
            [run_id(1)]
        );
        assert_same!(
            store.mark_engine_cancelled(run_id(9), T0).await,
            Err::<(), _>(not_found("run"))
        );
    }

    #[tokio::test]
    async fn list_runs_keyset_pagination_is_stable() {
        let store = store().await;
        // Five runs, two of them created in the same millisecond: the id breaks the tie.
        for n in 1..=5u128 {
            let r = NewRun {
                now: T0 + i64::try_from(n.min(4)).unwrap(),
                ..new_run(1, n)
            };
            store.create_run(r, vec![], Emit::none()).await.unwrap();
        }
        store
            .create_run(new_run(2, 6), vec![], Emit::none())
            .await
            .unwrap();
        let mut seen = Vec::new();
        let mut page = PageReq::first(2);
        loop {
            let p = store
                .list_runs(RunFilter::workspace(ws(1)), page)
                .await
                .unwrap();
            seen.extend(p.items.iter().map(|r| r.run_id));
            // A run created between two pages is newer than every cursor and never shifts the pages.
            store
                .create_run(
                    NewRun {
                        now: T0 + 100 + i64::try_from(seen.len()).unwrap(),
                        ..new_run(1, 10 + seen.len() as u128)
                    },
                    vec![],
                    Emit::none(),
                )
                .await
                .unwrap();
            match p.next {
                Some(c) => {
                    page = PageReq {
                        limit: 2,
                        after: Some(c),
                    }
                }
                None => break,
            }
        }
        assert_eq!(
            seen,
            [run_id(5), run_id(4), run_id(3), run_id(2), run_id(1)]
        );
        // Filters: status, origin, provider, since.
        store
            .set_current_provider(run_id(2), ProviderId::claude(), T0, Emit::none())
            .await
            .unwrap();
        store
            .set_run_status(
                run_id(3),
                change(&[RunStatus::Queued], RunStatus::Running, None),
                Emit::none(),
            )
            .await
            .unwrap();
        let ids = |f: RunFilter| {
            let store = &store;
            async move {
                let p = store.list_runs(f, PageReq::first(200)).await.unwrap();
                p.items
                    .iter()
                    .map(|r| r.run_id)
                    .filter(|r| *r <= run_id(5))
                    .collect::<Vec<_>>()
            }
        };
        let base = RunFilter::workspace(ws(1));
        assert_eq!(
            ids(RunFilter {
                statuses: vec![RunStatus::Running],
                ..base.clone()
            })
            .await,
            [run_id(3)]
        );
        assert_eq!(
            ids(RunFilter {
                provider: Some(ProviderId::claude()),
                ..base.clone()
            })
            .await,
            [run_id(2)]
        );
        assert_eq!(
            ids(RunFilter {
                origin: Some(TriggerOrigin::Api),
                ..base.clone()
            })
            .await,
            Vec::<RunId>::new()
        );
        assert_eq!(
            ids(RunFilter {
                since_ms: Some(T0 + 4),
                ..base.clone()
            })
            .await,
            [run_id(5), run_id(4)]
        );
        let last = store.list_runs(base, PageReq::first(0)).await.unwrap();
        assert_eq!(last.items.len(), 1, "a limit of 0 is clamped to 1");
    }

    #[tokio::test]
    async fn set_run_status_cas_rejects_unexpected_from() {
        let store = store_with_run().await;
        let before = chain_types(&store, 1).await;
        let refused = status(
            &store,
            change(&[RunStatus::Running], RunStatus::Completed, None),
        )
        .await;
        assert_same!(
            refused.map(|_| ()),
            stale(&[RunStatus::Running], RunStatus::Queued)
        );
        assert_eq!(
            chain_types(&store, 1).await,
            before,
            "a refused CAS appends nothing"
        );
        let running = status(
            &store,
            change(&[RunStatus::Queued], RunStatus::Running, None),
        )
        .await
        .unwrap();
        assert_eq!(
            (running.status, running.started_at_ms, running.updated_at_ms),
            (RunStatus::Running, Some(T0 + 50), T0 + 50)
        );
        let waiting = RunStatusChange {
            now: T0 + 60,
            ..change(
                &[RunStatus::Running],
                RunStatus::WaitingUser,
                Some(WaitRef::new("resume:2")),
            )
        };
        let waiting = status(&store, waiting).await.unwrap();
        let back = RunStatusChange {
            now: T0 + 70,
            ..change(&[RunStatus::WaitingUser], RunStatus::Running, None)
        };
        let back = status(&store, back).await.unwrap();
        assert_eq!(
            (waiting.wait_key.as_deref(), back.wait_key.as_deref()),
            (Some("resume:2"), None)
        );
        assert_eq!(back.started_at_ms, Some(T0 + 50), "started once");
        // Back to queued is no edge, and an unknown run is NotFound.
        assert_same!(
            status(
                &store,
                change(&[RunStatus::Running], RunStatus::Queued, None)
            )
            .await
            .map(|_| ()),
            Err::<(), _>(StoreError::IllegalTransition {
                entity: "run",
                from: "running".into(),
                to: "queued".into()
            })
        );
        assert_same!(
            store
                .set_run_status(
                    run_id(9),
                    change(&[], RunStatus::Running, None),
                    Emit::none()
                )
                .await
                .map(|_| ()),
            Err::<(), _>(not_found("run"))
        );
        assert_eq!(chain_types(&store, 1).await.len(), before.len() + 3);
    }

    #[tokio::test]
    async fn terminal_run_status_is_final() {
        let store = store_with_run().await;
        status(
            &store,
            change(&[RunStatus::Queued], RunStatus::Running, None),
        )
        .await
        .unwrap();
        let done = status(
            &store,
            change(&[RunStatus::Running], RunStatus::Completed, None),
        )
        .await
        .unwrap();
        assert_eq!((done.finished_at_ms, done.fail_kind), (Some(T0 + 50), None));
        let all = RunStatus::ALL.to_vec();
        for to in RunStatus::ALL
            .iter()
            .copied()
            .filter(|s| *s != RunStatus::Completed)
        {
            let wait = to.is_waiting().then(|| WaitRef::new("backoff:1"));
            let got = status(&store, change(&all, to, wait)).await.map(|_| ());
            let want = Err::<(), _>(StoreError::IllegalTransition {
                entity: "run",
                from: "completed".into(),
                to: to.as_str().into(),
            });
            assert_same!(got, want, "{to}");
        }
        // completed with another detail is a change too; the identical change is a replay.
        let other = RunStatusChange {
            status_detail: json!({"x": 1}),
            ..change(&all, RunStatus::Completed, None)
        };
        assert!(matches!(
            status(&store, other).await,
            Err(StoreError::IllegalTransition { .. })
        ));
        assert_eq!(
            status(
                &store,
                change(&[RunStatus::Running], RunStatus::Completed, None)
            )
            .await
            .unwrap(),
            done
        );
        // The failed and cancelled terminals are as final.
        let store = store_with_run().await;
        let failed = status(
            &store,
            change(&[RunStatus::Queued], RunStatus::Failed, None),
        )
        .await
        .unwrap();
        assert_eq!(failed.fail_kind, Some(FailKind::Internal));
        assert!(matches!(
            status(&store, change(&all, RunStatus::Cancelled, None)).await,
            Err(StoreError::IllegalTransition { .. })
        ));
    }

    #[tokio::test]
    async fn replayed_status_change_is_noop_without_audit() {
        let store = store_with_run().await;
        let c = RunStatusChange {
            status_detail: json!({"excluded_providers": ["codex"]}),
            ..change(&[RunStatus::Queued], RunStatus::Running, None)
        };
        let first = status(&store, c.clone()).await.unwrap();
        let entries = chain_types(&store, 1).await.len();
        // A replay of the step (its `from` no longer matches, its `now` differs): the stored row, no event.
        let replay = RunStatusChange {
            now: T0 + 99,
            ..c.clone()
        };
        assert_eq!(status(&store, replay).await.unwrap(), first);
        assert_eq!(chain_types(&store, 1).await.len(), entries);
        // The same status with another detail is a change (spec 12 §9.1 records decisions while running).
        let detail = RunStatusChange {
            from: vec![RunStatus::Running],
            status_detail: json!({"retries": 1}),
            ..c
        };
        let next = status(&store, detail).await.unwrap();
        assert_eq!(next.status_detail, json!({"retries": 1}));
        assert_eq!(chain_types(&store, 1).await.len(), entries + 1);
        // A replay with another fail kind or blocked reason is not one.
        let blocked = RunStatusChange {
            blocked_reason: Some(BlockedReason::VersionMissing),
            from: vec![RunStatus::Running],
            ..change(&[], RunStatus::Running, None)
        };
        let blocked_row = status(
            &store,
            RunStatusChange {
                status_detail: json!({"retries": 1}),
                ..blocked
            },
        )
        .await
        .unwrap();
        assert_eq!(
            blocked_row.blocked_reason,
            Some(BlockedReason::VersionMissing)
        );
    }

    #[tokio::test]
    async fn set_run_status_wait_ref() {
        let store = store_with_run().await;
        status(
            &store,
            change(&[RunStatus::Queued], RunStatus::Running, None),
        )
        .await
        .unwrap();
        let before = chain_types(&store, 1).await.len();
        let cases: Vec<(&str, RunStatusChange, &str)> = vec![
            (
                "waiting without wait",
                change(&[RunStatus::Running], RunStatus::WaitingApproval, None),
                "runs_check3",
            ),
            (
                "running with wait",
                change(
                    &[RunStatus::Running],
                    RunStatus::Running,
                    Some(WaitRef::new("resume:1")),
                ),
                "runs_check3",
            ),
            (
                "sleeping without wait",
                change(&[RunStatus::Running], RunStatus::Sleeping, None),
                "runs_check3",
            ),
            (
                "bad wait key",
                change(
                    &[RunStatus::Running],
                    RunStatus::WaitingUser,
                    Some(WaitRef::new("Resume:1")),
                ),
                "runs_wait_key_check",
            ),
            (
                "failed without fail kind",
                RunStatusChange {
                    fail_kind: None,
                    ..change(&[RunStatus::Running], RunStatus::Failed, None)
                },
                "runs_check2",
            ),
            (
                "fail kind while running",
                RunStatusChange {
                    fail_kind: Some(FailKind::Refused),
                    ..change(&[RunStatus::Running], RunStatus::Completed, None)
                },
                "runs_check2",
            ),
            (
                "detail not an object",
                RunStatusChange {
                    status_detail: json!(1),
                    ..change(&[RunStatus::Running], RunStatus::Completed, None)
                },
                "runs_status_detail_check",
            ),
        ];
        for (what, c, name) in cases {
            assert_same!(
                status(&store, c).await.map(|_| ()),
                violates(name),
                "{what}"
            );
        }
        assert_eq!(
            store.run(ws(1), run_id(1)).await.unwrap().status,
            RunStatus::Running
        );
        assert_eq!(
            chain_types(&store, 1).await.len(),
            before,
            "nothing written"
        );
        // wait_key and wait_deadline_ms are stored verbatim; a non-waiting status clears both.
        let quota = change(
            &[RunStatus::Running],
            RunStatus::WaitingQuota,
            Some(WaitRef::until("quota:4", T0 + 3_600_000)),
        );
        let row = status(&store, quota).await.unwrap();
        assert_eq!(
            (row.wait_key.as_deref(), row.wait_deadline_ms),
            (Some("quota:4"), Some(T0 + 3_600_000))
        );
        assert_eq!(row.wait(), Some(WaitRef::until("quota:4", T0 + 3_600_000)));
        let row = status(
            &store,
            change(&[RunStatus::WaitingQuota], RunStatus::Running, None),
        )
        .await
        .unwrap();
        assert_eq!((row.wait_key, row.wait_deadline_ms), (None, None));
    }

    #[tokio::test]
    async fn waiting_status_rewritten_with_new_wait_key() {
        let store = store_with_run().await;
        status(
            &store,
            change(&[RunStatus::Queued], RunStatus::Running, None),
        )
        .await
        .unwrap();
        let a = change(
            &[RunStatus::Running],
            RunStatus::WaitingApproval,
            Some(WaitRef::until("approval:A", T0 + 10)),
        );
        status(&store, a).await.unwrap();
        let entries = chain_types(&store, 1).await.len();
        let b = change(
            &[RunStatus::WaitingApproval],
            RunStatus::WaitingApproval,
            Some(WaitRef::until("approval:B", T0 + 20)),
        );
        let row = status(&store, b.clone()).await.unwrap();
        assert_eq!(row.wait(), Some(WaitRef::until("approval:B", T0 + 20)));
        assert_eq!(chain_types(&store, 1).await.len(), entries + 1);
        assert_eq!(
            status(&store, b).await.unwrap(),
            row,
            "the same change replayed"
        );
        assert_eq!(
            chain_types(&store, 1).await.len(),
            entries + 1,
            "without audit"
        );
    }

    #[tokio::test]
    async fn taint_only_grows_and_tainted_at_set_once() {
        let store = store_with_run().await;
        let after = store
            .add_run_taint(
                run_id(1),
                TaintSet::EMPTY,
                T0 + 1,
                Emit::audit([ws_event(run_id(1))]),
            )
            .await
            .unwrap();
        assert_eq!(
            after,
            TaintState {
                taint: TaintSet::EMPTY,
                tainted_at_ms: None
            }
        );
        let after = store
            .add_run_taint(run_id(1), web(), T0 + 2, Emit::audit([ws_event(run_id(1))]))
            .await
            .unwrap();
        assert_eq!(
            after,
            TaintState {
                taint: web(),
                tainted_at_ms: Some(T0 + 2)
            }
        );
        let both = web().union(TaintSet::HTTP);
        let after = store
            .add_run_taint(
                run_id(1),
                TaintSet::HTTP,
                T0 + 3,
                Emit::audit([ws_event(run_id(1))]),
            )
            .await
            .unwrap();
        assert_eq!(
            after,
            TaintState {
                taint: both,
                tainted_at_ms: Some(T0 + 2)
            },
            "tainted_at_ms is set once"
        );
        let row = store.run(ws(1), run_id(1)).await.unwrap();
        assert_eq!((row.taint, row.tainted_at_ms), (both, Some(T0 + 2)));
        assert_eq!(
            chain_types(&store, 1).await.len(),
            3,
            "the call that added nothing appended nothing"
        );
        assert_same!(
            store
                .add_run_taint(run_id(9), web(), T0, Emit::none())
                .await
                .map(|_| ()),
            Err::<(), _>(not_found("run"))
        );
    }

    #[tokio::test]
    async fn trusted_origins_and_provider_only_change_forward() {
        let store = store_with_run().await;
        store
            .add_trusted_origins(
                run_id(1),
                vec!["https://b.example".into(), "https://a.example".into()],
                T0,
            )
            .await
            .unwrap();
        store
            .add_trusted_origins(run_id(1), vec!["https://a.example".into()], T0)
            .await
            .unwrap();
        let row = store.run(ws(1), run_id(1)).await.unwrap();
        assert_eq!(
            row.trusted_origins,
            ["https://a.example", "https://b.example"]
        );
        store
            .set_current_provider(
                run_id(1),
                ProviderId::claude(),
                T0,
                Emit::audit([ws_event(run_id(1))]),
            )
            .await
            .unwrap();
        store
            .set_current_provider(
                run_id(1),
                ProviderId::claude(),
                T0,
                Emit::audit([ws_event(run_id(1))]),
            )
            .await
            .unwrap();
        assert_eq!(
            store
                .run(ws(1), run_id(1))
                .await
                .unwrap()
                .current_provider_id,
            Some(ProviderId::claude())
        );
        assert_eq!(
            chain_types(&store, 1).await.len(),
            2,
            "the repeated provider is a replay"
        );
        assert_same!(
            store.add_trusted_origins(run_id(9), vec![], T0).await,
            Err::<(), _>(not_found("run"))
        );
        assert_same!(
            store
                .set_current_provider(run_id(9), ProviderId::claude(), T0, Emit::none())
                .await,
            Err::<(), _>(not_found("run"))
        );
    }

    fn notice(n: u128) -> NewNotification {
        NewNotification {
            notification_id: NotificationId::from_uuid(uuid(0x3000 + n)),
            workspace_id: ws(1),
            recipient_actor_id: owner(1),
            run_id: Some(run_id(1)),
            kind: NotificationKind::RunCompleted,
            severity: Severity::Info,
            trust: NotificationTrust::Daemon,
            source_taint: TaintSet::EMPTY,
            title: "Run completed".into(),
            body: String::new(),
            r#ref: json!({}),
            source_call_id: None,
            now: T0,
        }
    }

    fn outbox(n: u128) -> OutboxRecord {
        OutboxRecord {
            event_id: uuid(0x4000 + n),
            workspace_id: Some(ws(1)),
            target: AnalyticsTable::LlmTurns,
            entity_id: uuid(1),
            row: json!({}),
        }
    }

    /// Spec 13 Tests `failed_cas_appends_no_audit_and_no_outbox`, for this package's methods.
    #[tokio::test]
    async fn failed_cas_appends_no_audit_and_no_outbox() {
        let store = store_with_run().await;
        let full = || Emit {
            audit: vec![ws_event(run_id(1)), sys_event()],
            outbox: vec![outbox(1)],
            notifications: vec![notice(1)],
        };
        let heads = |store: &MemControlStore| {
            let st = store.state();
            (st.notifications.len(), st.outbox.len())
        };
        assert!(
            status(
                &store,
                change(&[RunStatus::Running], RunStatus::Completed, None)
            )
            .await
            .is_err()
        );
        assert!(
            store
                .set_run_status(
                    run_id(1),
                    change(&[RunStatus::Running], RunStatus::Completed, None),
                    full()
                )
                .await
                .is_err()
        );
        assert!(
            store
                .create_run(
                    NewRun {
                        title: String::new(),
                        ..new_run(1, 2)
                    },
                    vec![],
                    full()
                )
                .await
                .is_err()
        );
        // Replays write nothing either.
        store
            .create_run(new_run(1, 1), vec![], full())
            .await
            .unwrap();
        store
            .add_run_taint(run_id(1), TaintSet::EMPTY, T0, full())
            .await
            .unwrap();
        assert_eq!(heads(&store), (0, 0));
        assert_eq!(chain_types(&store, 1).await, ["audit.chain_created"]);
        assert_eq!(chain_types(&store, 2).await, ["audit.chain_created"]);
        // A write applies all of it.
        store
            .set_run_status(
                run_id(1),
                change(&[RunStatus::Queued], RunStatus::Running, None),
                full(),
            )
            .await
            .unwrap();
        assert_eq!(heads(&store), (1, 1));
        assert_eq!(chain_types(&store, 1).await.len(), 3);
        assert_eq!(chain_types(&store, 2).await.len(), 2);
    }

    /// Spec 13 Tests `emit_appends_gapless_chain_with_prev_hash` and `audit_per_mutation`: each mutating method of
    /// this package appends exactly its `Emit.audit`, gapless, each entry chained to the one before.
    #[tokio::test]
    async fn emit_appends_gapless_chain_with_prev_hash() {
        let store = store().await;
        let run = run_id(1);
        let one = || Emit::audit([ws_event(run)]);
        store
            .create_run(
                new_run(1, 1),
                vec![message(1, MessageKind::OwnerInput)],
                one(),
            )
            .await
            .unwrap();
        status(
            &store,
            change(&[RunStatus::Queued], RunStatus::Running, None),
        )
        .await
        .unwrap();
        store.add_run_taint(run, web(), T0, one()).await.unwrap();
        store
            .set_current_provider(run, ProviderId::claude(), T0, one())
            .await
            .unwrap();
        store
            .append_messages(run, vec![message(2, MessageKind::Notice)], one())
            .await
            .unwrap();
        store
            .redact_message(run, 1, "personal_data".into(), T0, one())
            .await
            .unwrap();
        let entries = chain(&store, 1).await;
        assert_eq!(entries.len(), 7, "genesis plus one event per mutation");
        let genesis = store.audit_log().chain(ws(1)).await.unwrap().genesis_hash;
        let mut prev = genesis;
        for (i, e) in entries.iter().enumerate() {
            assert_eq!(e.header.seq, i as u64 + 1);
            assert_eq!(e.header.prev_hash, prev);
            prev = e.header.entry_hash;
        }
        assert_eq!(store.audit_log().head(ws(1)).await.unwrap().hash, prev);
    }
}
