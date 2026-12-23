//! Spec 07's three stores on [`MemControlStore`] by delegation (spec 13 §12: the supertraits "delegating to spec
//! 07's mem semantics"): the methods of `GrantStore`, `BudgetStore` and `PolicyVersionStore`, written as inherent
//! methods with the traits' signatures and a prefix (`grants_`, `budget_`, `policy_`), since two of the traits name a
//! method `list`.
//!
//! The policy crate's state structs live in [`MemState`] under the store's one lock, so a once grant consumed by an
//! `executing` marker and the marker commit together ([`transition_call`](MemControlStore::transition_call)). Each
//! state records its [`PolicyAuditFact`]s in a list, as spec 07 §15 says of the mem stores; the facts are readable
//! here (`grant_facts`, `budget_facts`, `policy_version_facts`) and are not appended to the audit chains.
//!
//! What the delegation adds to spec 07's mem rules is what spec 13's tables add in PostgreSQL:
//! - a grant insert while the key is sealed is `KeyUnavailable` before anything else (the MAC is computed before
//!   the insert); then the `grants_guard` insert branch (the granting actor is the workspace's enabled owner, the
//!   source approval is an `approved` approval of the workspace; `Backend { 23514 }`) and the foreign keys of the
//!   actor, the run and the once call (`Backend { 23503 }`);
//! - a reservation of a turn names an attempt of its run (`budget_reservations` foreign key, `Backend { 23503 }`);
//! - the run counters are the `runs` columns: before each budget call every run of [`MemState::runs`] is registered
//!   with the budget state and its turn count brought up to `runs.turns_used` (which `end_turn` advances), and after
//!   it the budget state's counters are written back to `runs` (`tokens_used`, `turns_used`,
//!   `consecutive_tool_errors`, `consecutive_unknown_usage`), so both views agree under the lock.

use daromadar_policy::mem::MemBudgetState;
use daromadar_policy::{
    ApprovalState, BudgetConfig, BudgetView, ChargedUsage, ConsumeError, Grant, GrantFilter,
    GrantQuery, GrantScope, NewPolicyVersion, OrphanScope, PolicyAuditFact, PolicyHash,
    PolicyVersionInfo, ReconcileOutcome, ReserveOutcome, ReserveRequest,
    StoreError as PolicyStoreError, StoredPolicyVersion, ToolOutcomeClass,
};
use daromadar_types::control_mac::ControlTable;
use daromadar_types::{ActorId, CallId, GrantId, ReservationId, RunId};

use super::MemState;
use super::control::MemControlStore;

#[cfg(test)]
mod tests;

/// SQLSTATE of a `CHECK` or guard-trigger violation.
const CHECK_VIOLATION: &str = "23514";
/// SQLSTATE of a foreign-key violation.
const FK_VIOLATION: &str = "23503";

fn backend(sqlstate: &str) -> PolicyStoreError {
    PolicyStoreError::Backend {
        sqlstate: sqlstate.to_owned(),
    }
}

/// The `grants_guard` insert branch and the foreign keys of spec 13 §6.4 for `grants`, in PostgreSQL's order (the
/// `BEFORE INSERT` trigger, then the foreign keys).
fn check_grant_rows(st: &MemState, grants: &[Grant]) -> Result<(), PolicyStoreError> {
    for g in grants {
        let ws = g.workspace_id;
        let owner = st
            .actors
            .get(&g.created_by)
            .is_some_and(|a| a.workspace_id == ws && a.is_enabled_owner());
        let approved = st
            .approvals
            .get(&g.created_from_approval)
            .is_some_and(|a| a.workspace_id == ws && a.state == ApprovalState::Approved);
        if !owner || !approved {
            return Err(backend(CHECK_VIOLATION));
        }
    }
    for g in grants {
        let ws = g.workspace_id;
        let actor = st
            .actors
            .get(&g.actor_id)
            .is_some_and(|a| a.workspace_id == ws);
        let run = g
            .scope
            .run_id()
            .is_none_or(|r| st.runs.get(&r).is_some_and(|x| x.workspace_id == ws));
        let call = match g.scope {
            GrantScope::Once { call_id, .. } => {
                st.calls.get(&call_id).is_some_and(|c| c.workspace_id == ws)
            }
            GrantScope::Run { .. } | GrantScope::Permanent => true,
        };
        if !(actor && run && call) {
            return Err(backend(FK_VIOLATION));
        }
    }
    Ok(())
}

/// Registers every run with the budget state and brings its turn count up to `runs.turns_used`.
fn sync_budget(st: &mut MemState) {
    let MemState { runs, budget, .. } = st;
    for r in runs.values() {
        budget.register_run(r.run_id);
        while budget
            .view(r.run_id)
            .is_ok_and(|v| v.turn_count < r.turns_used)
        {
            if budget.count_turn(r.run_id).is_err() {
                break;
            }
        }
    }
}

/// Writes the budget state's counters back to the `runs` rows.
fn mirror_budget(st: &mut MemState) {
    let MemState { runs, budget, .. } = st;
    for r in runs.values_mut() {
        if let Ok(v) = budget.view(r.run_id) {
            r.tokens_used = v.tokens_used;
            r.turns_used = v.turn_count;
            r.consecutive_tool_errors = v.consecutive_tool_errors;
            r.consecutive_unknown_usage = v.consecutive_unknown_usage;
        }
    }
}

#[allow(
    dead_code,
    reason = "the spec 07 trait impls of the package that completes ControlStore call these (module docs)"
)]
impl MemControlStore {
    /// One budget call under the lock: `check` reads the tables first (a foreign key), then `f` runs between
    /// [`sync_budget`] and [`mirror_budget`].
    fn with_budget<T>(
        &self,
        check: impl FnOnce(&MemState) -> Result<(), PolicyStoreError>,
        f: impl FnOnce(&mut MemBudgetState) -> Result<T, PolicyStoreError>,
    ) -> Result<T, PolicyStoreError> {
        let mut st = self.state();
        check(&st)?;
        sync_budget(&mut st);
        let out = f(&mut st.budget);
        mirror_budget(&mut st);
        out
    }

    /// `GrantStore::insert` (spec 07 §11.5, §9.5): all grants or none, each with its `grant_digest` and control MAC;
    /// `KeyUnavailable` while sealed (module docs for the table rules).
    pub(crate) async fn grants_insert(&self, grants: &[Grant]) -> Result<(), PolicyStoreError> {
        if self.mac().mac(ControlTable::Grants, &[0; 32]).is_none() {
            return Err(PolicyStoreError::KeyUnavailable);
        }
        let mut st = self.state();
        check_grant_rows(&st, grants)?;
        st.grants.insert(grants, self.mac())
    }

    /// `GrantStore::candidates`: only rows whose control MAC verifies; empty while sealed.
    pub(crate) async fn grants_candidates(
        &self,
        q: &GrantQuery,
    ) -> Result<Vec<Grant>, PolicyStoreError> {
        Ok(self.state().grants.candidates(q, self.mac()))
    }

    /// `GrantStore::consume_once`: all or nothing, only by the call the once grants were made for. Works while
    /// sealed (it only removes authority).
    pub(crate) async fn grants_consume_once(
        &self,
        ids: &[GrantId],
        call: CallId,
        now_ms: i64,
    ) -> Result<(), ConsumeError> {
        self.state().grants.consume_once(ids, call, now_ms)
    }

    /// `GrantStore::revoke`: `Ok(false)` when already revoked; works while sealed.
    pub(crate) async fn grants_revoke(
        &self,
        id: GrantId,
        by: ActorId,
        reason: &str,
        now_ms: i64,
    ) -> Result<bool, PolicyStoreError> {
        self.state().grants.revoke(id, by, reason, now_ms)
    }

    /// `GrantStore::list`: for display, no MAC filtering.
    pub(crate) async fn grants_list(
        &self,
        filter: &GrantFilter,
    ) -> Result<Vec<Grant>, PolicyStoreError> {
        Ok(self.state().grants.list(filter))
    }

    /// `BudgetStore::try_reserve` (spec 07 §12.3).
    pub(crate) async fn budget_try_reserve(
        &self,
        r: ReserveRequest,
    ) -> Result<ReserveOutcome, PolicyStoreError> {
        let attempt_of_run = |st: &MemState| match r.turn_id {
            Some(turn) if !st.turns.get(&turn).is_some_and(|t| t.run_id == r.run_id) => {
                Err(backend(FK_VIOLATION))
            }
            _ => Ok(()),
        };
        self.with_budget(attempt_of_run, |b| b.try_reserve(&r))
    }

    /// `BudgetStore::reconcile`.
    pub(crate) async fn budget_reconcile(
        &self,
        id: ReservationId,
        u: ChargedUsage,
        cfg: &BudgetConfig,
        now_ms: i64,
    ) -> Result<ReconcileOutcome, PolicyStoreError> {
        self.with_budget(|_| Ok(()), |b| b.reconcile(id, u, cfg, now_ms))
    }

    /// `BudgetStore::release`.
    pub(crate) async fn budget_release(
        &self,
        id: ReservationId,
        now_ms: i64,
    ) -> Result<(), PolicyStoreError> {
        self.with_budget(|_| Ok(()), |b| b.release(id, now_ms))
    }

    /// `BudgetStore::settle_orphans`.
    pub(crate) async fn budget_settle_orphans(
        &self,
        scope: OrphanScope,
        cfg: &BudgetConfig,
        now_ms: i64,
    ) -> Result<Vec<BudgetView>, PolicyStoreError> {
        self.with_budget(|_| Ok(()), |b| b.settle_orphans(&scope, cfg, now_ms))
    }

    /// `BudgetStore::record_tool_outcome` (spec 07 §12.6): the one writer of `runs.consecutive_tool_errors`.
    pub(crate) async fn budget_record_tool_outcome(
        &self,
        run_id: RunId,
        o: ToolOutcomeClass,
        cfg: &BudgetConfig,
    ) -> Result<BudgetView, PolicyStoreError> {
        self.with_budget(|_| Ok(()), |b| b.record_tool_outcome(run_id, o, cfg))
    }

    /// `BudgetStore::reset_error_breaker`.
    pub(crate) async fn budget_reset_error_breaker(
        &self,
        run_id: RunId,
        by: ActorId,
    ) -> Result<(), PolicyStoreError> {
        self.with_budget(|_| Ok(()), |b| b.reset_error_breaker(run_id, by))
    }

    /// `BudgetStore::view`: the `runs` counters and the sum of the run's open reservations.
    pub(crate) async fn budget_view(&self, run_id: RunId) -> Result<BudgetView, PolicyStoreError> {
        self.with_budget(|_| Ok(()), |b| b.view(run_id))
    }

    /// `PolicyVersionStore::record_and_activate` (spec 07 §9.1, §9.5).
    pub(crate) async fn policy_record_and_activate(
        &self,
        v: NewPolicyVersion,
    ) -> Result<PolicyVersionInfo, PolicyStoreError> {
        self.state()
            .policy_versions
            .record_and_activate(&v, self.mac(), self.ids())
    }

    /// `PolicyVersionStore::active`.
    pub(crate) async fn policy_active(
        &self,
    ) -> Result<Option<PolicyVersionInfo>, PolicyStoreError> {
        self.state().policy_versions.active(self.mac())
    }

    /// `PolicyVersionStore::get`.
    pub(crate) async fn policy_get(
        &self,
        hash: &PolicyHash,
    ) -> Result<Option<StoredPolicyVersion>, PolicyStoreError> {
        self.state().policy_versions.get(hash, self.mac())
    }

    /// `PolicyVersionStore::list`: newest first.
    pub(crate) async fn policy_list(
        &self,
        limit: u32,
    ) -> Result<Vec<PolicyVersionInfo>, PolicyStoreError> {
        self.state().policy_versions.list(limit, self.mac())
    }

    /// The facts the grant state recorded so far (`control.mac_invalid`), in order.
    pub(crate) fn grant_facts(&self) -> Vec<PolicyAuditFact> {
        self.state().grants.facts().to_vec()
    }

    /// The facts the budget state recorded so far, in order.
    pub(crate) fn budget_facts(&self) -> Vec<PolicyAuditFact> {
        self.state().budget.facts().to_vec()
    }

    /// The facts the policy-version state recorded so far, in order.
    pub(crate) fn policy_version_facts(&self) -> Vec<PolicyAuditFact> {
        self.state().policy_versions.facts().to_vec()
    }

    /// The grant state's warning channel (spec 07 §11.6: one `Corrupt` per skipped row).
    pub(crate) fn grant_warnings(&self) -> Vec<PolicyStoreError> {
        self.state().grants.warnings().to_vec()
    }

    /// Edits a stored grant row directly, as a database writer would (spec 07 Tests G5); `false` when it does not
    /// exist. Test helper.
    #[cfg(test)]
    pub(crate) fn tamper_grant(
        &self,
        id: GrantId,
        edit: &daromadar_policy::contract::GrantTamper,
    ) -> bool {
        self.state().grants.tamper(id, edit)
    }

    /// Edits a stored policy-version row directly (spec 07 Tests V3); `false` when it does not exist. Test helper.
    #[cfg(test)]
    pub(crate) fn tamper_policy_version(
        &self,
        id: daromadar_types::PolicyVersionId,
        edit: &daromadar_policy::contract::PolicyVersionTamper,
    ) -> bool {
        self.state().policy_versions.tamper(id, edit)
    }
}
