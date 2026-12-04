//! `MemGrantStore` (spec 07 §11.5, §9.5).

use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Mutex};

use daromadar_types::control_mac::{ControlMacKey, ControlTable, MacStatus};
use daromadar_types::{ActorId, CallId, GrantId};

use super::{CHECK_VIOLATION, PROGRAM_LIMIT_EXCEEDED, UNIQUE_VIOLATION, backend};
use crate::error::{ConsumeError, StoreError};
use crate::facts::PolicyAuditFact;
use crate::grants::{
    Grant, GrantConstraint, GrantFilter, GrantQuery, GrantScope, GrantStore, grant_digest,
};
use crate::vocab::ObligationKind;

/// One stored grant, column by column as spec 13's `daromadar.grants` holds it, reduced to what the rules
/// read: `consumed_by_call_id`, `last_used_at_ms`, `revoked_by_actor_id` and `revoke_reason` have no reader
/// in memory (`Grant` carries none of them).
#[derive(Clone, Debug)]
struct GrantRow {
    /// Every column except `resource_constraint`. `grant.constraint` keeps the inserted value and is not
    /// read back: reads decode `constraint_json`, as the PostgreSQL store decodes the jsonb column.
    grant: Grant,
    /// `resource_constraint`, the §11.6 serde form. Its key order does not matter: like `jsonb`, which
    /// keeps no key order, the text is only decoded.
    constraint_json: String,
    /// `grant_digest`.
    grant_digest: [u8; 32],
    /// `control_mac` (NOT NULL in PostgreSQL; `None` only after a tamper).
    control_mac: Option<[u8; 32]>,
}

impl GrantRow {
    /// The stored grant with its constraint decoded; `None` when the constraint does not decode.
    fn decode(&self) -> Option<Grant> {
        let constraint: GrantConstraint = serde_json::from_str(&self.constraint_json).ok()?;
        Some(Grant {
            constraint,
            ..self.grant.clone()
        })
    }

    /// The SQL filter of `GrantStore::candidates` (spec 13 §8), on the stored columns.
    fn is_candidate_for(&self, q: &GrantQuery) -> bool {
        let g = &self.grant;
        let own_run = g.scope.run_id() == Some(q.run_id);
        g.workspace_id == q.workspace_id
            && g.actor_id == q.actor_id
            && g.revoked_at_ms.is_none()
            && g.expires_at_ms.is_none_or(|e| e > q.now_ms)
            && g.uses_remaining != Some(0)
            && ((g.action == q.action && (g.scope == GrantScope::Permanent || own_run))
                || (g.obligation == ObligationKind::SoftBudget && own_run))
    }
}

/// The grant store's state, without its lock (see the [module docs](crate::mem)).
#[derive(Debug, Default)]
pub struct MemGrantState {
    rows: BTreeMap<GrantId, GrantRow>,
    mac_reported: BTreeSet<GrantId>,
    corrupt_reported: BTreeSet<GrantId>,
    facts: Vec<PolicyAuditFact>,
    warnings: Vec<StoreError>,
}

impl MemGrantState {
    /// An empty store.
    pub fn new() -> Self {
        Self::default()
    }

    /// [`GrantStore::insert`]: all grants or none. Shape rules are spec 13's `CHECK`s on
    /// `daromadar.grants` (a violation is `Backend { sqlstate: "23514" }`); a duplicate id is
    /// `Backend { sqlstate: "23505" }`; a sealed key is `KeyUnavailable`.
    ///
    /// # Errors
    ///
    /// As listed; nothing is written on any error.
    pub fn insert(&mut self, grants: &[Grant], mac: &dyn ControlMacKey) -> Result<(), StoreError> {
        let mut rows = Vec::with_capacity(grants.len());
        let mut ids = BTreeSet::new();
        for g in grants {
            if !shape_ok(g) {
                return Err(backend(CHECK_VIOLATION));
            }
            let digest = grant_digest(g).map_err(|_| backend(PROGRAM_LIMIT_EXCEEDED))?;
            let control_mac = mac
                .mac(ControlTable::Grants, &digest)
                .ok_or(StoreError::KeyUnavailable)?;
            if self.rows.contains_key(&g.id) || !ids.insert(g.id) {
                return Err(backend(UNIQUE_VIOLATION));
            }
            rows.push(GrantRow {
                grant: g.clone(),
                constraint_json: g.constraint.to_json().to_string(),
                grant_digest: digest,
                control_mac: Some(control_mac),
            });
        }
        for row in rows {
            self.rows.insert(row.grant.id, row);
        }
        Ok(())
    }

    /// [`GrantStore::candidates`]: the rows the query selects, decoded, digest re-checked and MAC
    /// verified, ordered by `created_at_ms` then id. Empty while the key is sealed. A row that fails is
    /// skipped and reported once: `StoreError::Corrupt` on the warning channel and, for a MAC failure, a
    /// `ControlMacInvalid` fact.
    pub fn candidates(&mut self, q: &GrantQuery, mac: &dyn ControlMacKey) -> Vec<Grant> {
        if mac.mac(ControlTable::Grants, &[0; 32]).is_none() {
            return Vec::new();
        }
        let mut selected: Vec<GrantRow> = self
            .rows
            .values()
            .filter(|r| r.is_candidate_for(q))
            .cloned()
            .collect();
        selected.sort_by_key(|r| (r.grant.created_at_ms, r.grant.id));
        let mut out = Vec::with_capacity(selected.len());
        for row in selected {
            let id = row.grant.id;
            let Some(grant) = row.decode() else {
                self.report_corrupt(id);
                continue;
            };
            let Ok(digest) = grant_digest(&grant) else {
                self.report_corrupt(id);
                continue;
            };
            let status = match mac.verify(ControlTable::Grants, &digest, row.control_mac.as_ref()) {
                MacStatus::KeyUnavailable => return Vec::new(),
                MacStatus::Valid if digest != row.grant_digest => MacStatus::Invalid,
                other => other,
            };
            if status == MacStatus::Valid {
                out.push(grant);
            } else {
                self.report_mac(id, status);
            }
        }
        out
    }

    /// [`GrantStore::consume_once`]: all or nothing. A grant that does not exist is
    /// `Store(NotFound { entity: "grant" })`; one that is not a once grant of `call` with
    /// `uses_remaining = Some(1)` (or is listed twice) is `AlreadyConsumed`.
    ///
    /// # Errors
    ///
    /// As listed; nothing is written on any error.
    pub fn consume_once(
        &mut self,
        ids: &[GrantId],
        call: CallId,
        _now_ms: i64,
    ) -> Result<(), ConsumeError> {
        let mut seen = BTreeSet::new();
        for id in ids {
            let row = self
                .rows
                .get(id)
                .ok_or(StoreError::NotFound { entity: "grant" })?;
            let for_call =
                matches!(row.grant.scope, GrantScope::Once { call_id, .. } if call_id == call);
            if !for_call || row.grant.uses_remaining != Some(1) || !seen.insert(*id) {
                return Err(ConsumeError::AlreadyConsumed(*id));
            }
        }
        for id in ids {
            if let Some(row) = self.rows.get_mut(id) {
                row.grant.uses_remaining = Some(0);
            }
        }
        Ok(())
    }

    /// [`GrantStore::revoke`]. A reason over 1,000 characters is the `revoke_reason` `CHECK`
    /// (`Backend { sqlstate: "23514" }`).
    ///
    /// # Errors
    ///
    /// `NotFound { entity: "grant" }`, or the `CHECK` above.
    pub fn revoke(
        &mut self,
        id: GrantId,
        _by: ActorId,
        reason: &str,
        now_ms: i64,
    ) -> Result<bool, StoreError> {
        let row = self
            .rows
            .get_mut(&id)
            .ok_or(StoreError::NotFound { entity: "grant" })?;
        if reason.chars().count() > 1_000 {
            return Err(backend(CHECK_VIOLATION));
        }
        if row.grant.revoked_at_ms.is_some() {
            return Ok(false);
        }
        row.grant.revoked_at_ms = Some(now_ms);
        Ok(true)
    }

    /// [`GrantStore::list`]: newest first, no MAC filtering; an undecodable row is skipped and reported.
    pub fn list(&mut self, filter: &GrantFilter) -> Vec<Grant> {
        let mut selected: Vec<GrantRow> = self
            .rows
            .values()
            .filter(|r| {
                let g = &r.grant;
                g.workspace_id == filter.workspace_id
                    && filter.scope.is_none_or(|s| g.scope.kind() == s)
                    && filter
                        .run_id
                        .is_none_or(|run| g.scope.run_id() == Some(run))
                    && (filter.include_revoked || g.revoked_at_ms.is_none())
            })
            .cloned()
            .collect();
        selected.sort_by_key(|r| std::cmp::Reverse((r.grant.created_at_ms, r.grant.id)));
        let limit = usize::try_from(filter.limit).unwrap_or(usize::MAX);
        let mut out = Vec::new();
        for row in selected {
            if out.len() >= limit {
                break;
            }
            match row.decode() {
                Some(g) => out.push(g),
                None => self.report_corrupt(row.grant.id),
            }
        }
        out
    }

    /// `true` when the grant exists, is not revoked and has not expired at `now_ms` (the grant half of
    /// spec 07 §13.4 step 3's basis check, which spec 13's `transition_call` runs under the run lock).
    pub fn is_live(&self, id: GrantId, now_ms: i64) -> bool {
        self.rows.get(&id).is_some_and(|r| {
            r.grant.revoked_at_ms.is_none() && r.grant.expires_at_ms.is_none_or(|e| now_ms < e)
        })
    }

    /// Every fact recorded so far.
    pub fn facts(&self) -> &[PolicyAuditFact] {
        &self.facts
    }

    /// Takes the facts recorded since the last drain.
    pub fn drain_facts(&mut self) -> Vec<PolicyAuditFact> {
        std::mem::take(&mut self.facts)
    }

    /// The warning channel: one `StoreError::Corrupt` per skipped row.
    pub fn warnings(&self) -> &[StoreError] {
        &self.warnings
    }

    fn report_mac(&mut self, id: GrantId, status: MacStatus) {
        if self.mac_reported.insert(id) {
            self.facts.push(PolicyAuditFact::ControlMacInvalid {
                table: ControlTable::Grants,
                row_id: id.as_uuid(),
                status,
            });
        }
        self.report_corrupt(id);
    }

    fn report_corrupt(&mut self, id: GrantId) {
        if self.corrupt_reported.insert(id) {
            self.warnings.push(StoreError::Corrupt { grant_id: id });
        }
    }

    /// Edits a stored row directly, as a database writer would (spec 14 ADV-04a); `false` when the grant
    /// does not exist. Test helper (feature `test-util`).
    #[cfg(any(test, feature = "test-util"))]
    pub fn tamper(&mut self, id: GrantId, t: &crate::contract::GrantTamper) -> bool {
        use crate::contract::GrantTamper;
        let Some(row) = self.rows.get_mut(&id) else {
            return false;
        };
        match t {
            GrantTamper::Action(a) => row.grant.action = *a,
            GrantTamper::Constraint(c) => row.constraint_json = c.to_json().to_string(),
            GrantTamper::ConstraintJson(text) => row.constraint_json.clone_from(text),
            GrantTamper::MakePermanent => row.grant.scope = GrantScope::Permanent,
            GrantTamper::RunId(run) => match &mut row.grant.scope {
                GrantScope::Once { run_id, .. } | GrantScope::Run { run_id } => *run_id = *run,
                GrantScope::Permanent => return false,
            },
            GrantTamper::ExpiresAt(e) => row.grant.expires_at_ms = *e,
            GrantTamper::TaintSnapshot(t) => row.grant.taint_snapshot = Some(*t),
            GrantTamper::GrantDigest(d) => row.grant_digest = *d,
            GrantTamper::ControlMac(m) => row.control_mac = *m,
            GrantTamper::Unrevoke => row.grant.revoked_at_ms = None,
            GrantTamper::ResetConsumed => {
                if row.grant.uses_remaining.is_none() {
                    return false;
                }
                row.grant.uses_remaining = Some(1);
            }
        }
        true
    }
}

/// Spec 13's `CHECK`s on `daromadar.grants` that an insert can violate.
fn shape_ok(g: &Grant) -> bool {
    let once = matches!(g.scope, GrantScope::Once { .. });
    let rule_id_ok = match &g.obligation {
        ObligationKind::RuleAsk { rule_id } => {
            (1..=128).contains(&rule_id.len())
                && rule_id
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b':' | b'-'))
        }
        ObligationKind::TaintStepUp | ObligationKind::SoftBudget => true,
    };
    let step_up = g.obligation == ObligationKind::TaintStepUp;
    let soft = g.obligation == ObligationKind::SoftBudget;
    once == matches!(g.constraint, GrantConstraint::CallDigest(_))
        && g.uses_remaining == once.then_some(1)
        && rule_id_ok
        && step_up == g.taint_snapshot.is_some()
        && g.taint_snapshot.is_none_or(|t| !t.is_empty())
        && soft == g.soft_threshold.is_some()
        && g.soft_threshold.is_none_or(|t| t > 0)
        && (matches!(g.obligation, ObligationKind::RuleAsk { .. })
            || g.scope != GrantScope::Permanent)
        && g.revoked_at_ms.is_none()
}

/// The in-memory [`GrantStore`]: a [`MemGrantState`] behind one mutex, with its control-MAC key.
pub struct MemGrantStore {
    state: Mutex<MemGrantState>,
    mac: Arc<dyn ControlMacKey>,
}

impl std::fmt::Debug for MemGrantStore {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MemGrantStore").finish_non_exhaustive()
    }
}

impl MemGrantStore {
    /// An empty store that MACs and verifies rows with `mac` (spec 07 §9.5).
    pub fn new(mac: Arc<dyn ControlMacKey>) -> Self {
        MemGrantStore {
            state: Mutex::new(MemGrantState::new()),
            mac,
        }
    }

    /// Every fact recorded so far.
    pub fn facts(&self) -> Vec<PolicyAuditFact> {
        super::lock(&self.state).facts().to_vec()
    }

    /// The warning channel: one `StoreError::Corrupt` per skipped row.
    pub fn warnings(&self) -> Vec<StoreError> {
        super::lock(&self.state).warnings().to_vec()
    }

    /// See [`MemGrantState::tamper`]. Test helper (feature `test-util`).
    #[cfg(any(test, feature = "test-util"))]
    pub fn tamper(&self, id: GrantId, t: &crate::contract::GrantTamper) -> bool {
        super::lock(&self.state).tamper(id, t)
    }
}

#[async_trait::async_trait]
impl GrantStore for MemGrantStore {
    async fn insert(&self, grants: &[Grant]) -> Result<(), StoreError> {
        super::lock(&self.state).insert(grants, self.mac.as_ref())
    }

    async fn candidates(&self, q: &GrantQuery) -> Result<Vec<Grant>, StoreError> {
        Ok(super::lock(&self.state).candidates(q, self.mac.as_ref()))
    }

    async fn consume_once(
        &self,
        ids: &[GrantId],
        call: CallId,
        now_ms: i64,
    ) -> Result<(), ConsumeError> {
        super::lock(&self.state).consume_once(ids, call, now_ms)
    }

    async fn revoke(
        &self,
        id: GrantId,
        by: ActorId,
        reason: &str,
        now_ms: i64,
    ) -> Result<bool, StoreError> {
        super::lock(&self.state).revoke(id, by, reason, now_ms)
    }

    async fn list(&self, filter: &GrantFilter) -> Result<Vec<Grant>, StoreError> {
        Ok(super::lock(&self.state).list(filter))
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use daromadar_types::control_mac::FakeControlMacKey;
    use daromadar_types::{ApprovalId, RunId, WorkspaceId};

    use super::*;
    use crate::action::PolicyAction;
    use crate::contract::{GrantTamper, block_on};
    use crate::vocab::PolicyHash;

    fn id(n: u128) -> uuid::Uuid {
        uuid::Uuid::from_u128(n)
    }

    fn grant(n: u128, scope: GrantScope, constraint: GrantConstraint) -> Grant {
        Grant {
            id: GrantId::from_uuid(id(n)),
            workspace_id: WorkspaceId::from_uuid(id(1)),
            actor_id: ActorId::from_uuid(id(2)),
            scope,
            obligation: ObligationKind::RuleAsk {
                rule_id: "bal-http-mutate".into(),
            },
            action: PolicyAction::HttpMutate,
            uses_remaining: matches!(scope, GrantScope::Once { .. }).then_some(1),
            constraint,
            soft_threshold: None,
            taint_snapshot: None,
            created_from_approval: ApprovalId::from_uuid(id(3)),
            created_by: ActorId::from_uuid(id(2)),
            created_at_ms: i64::try_from(n).unwrap(),
            expires_at_ms: None,
            revoked_at_ms: None,
            policy_hash_at_creation: PolicyHash([0; 32]),
        }
    }

    fn origin(o: &str) -> GrantConstraint {
        GrantConstraint::Origin {
            origin: o.into(),
            methods: Some(BTreeSet::from(["POST".to_owned()])),
            handle: None,
        }
    }

    fn query(now_ms: i64) -> GrantQuery {
        GrantQuery {
            workspace_id: WorkspaceId::from_uuid(id(1)),
            actor_id: ActorId::from_uuid(id(2)),
            run_id: RunId::from_uuid(id(4)),
            action: PolicyAction::HttpMutate,
            now_ms,
        }
    }

    #[test]
    fn real_threads_consume_once_exactly_once() {
        let store = Arc::new(MemGrantStore::new(Arc::new(FakeControlMacKey::new(
            [1; 32],
        ))));
        let call = CallId::from_uuid(id(5));
        let once = grant(
            10,
            GrantScope::Once {
                run_id: RunId::from_uuid(id(4)),
                call_id: call,
            },
            GrantConstraint::CallDigest([7; 32]),
        );
        block_on(store.insert(std::slice::from_ref(&once))).unwrap();
        let threads: Vec<_> = (0..8)
            .map(|_| {
                let store = store.clone();
                let ids = [once.id];
                std::thread::spawn(move || block_on(store.consume_once(&ids, call, 1)).is_ok())
            })
            .collect();
        let wins = threads
            .into_iter()
            .map(|t| t.join().unwrap())
            .filter(|ok| *ok)
            .count();
        assert_eq!(wins, 1);
    }

    #[test]
    fn warning_channel_reports_each_skipped_row_once() {
        let key = Arc::new(FakeControlMacKey::new([1; 32]));
        let store = MemGrantStore::new(key);
        let a = grant(10, GrantScope::Permanent, origin("https://a.test"));
        let b = grant(11, GrantScope::Permanent, origin("https://b.test"));
        let c = grant(12, GrantScope::Permanent, origin("https://c.test"));
        block_on(store.insert(&[a.clone(), b.clone(), c.clone()])).unwrap();
        assert!(store.tamper(a.id, &GrantTamper::ControlMac(Some([9; 32]))));
        assert!(store.tamper(
            b.id,
            &GrantTamper::ConstraintJson(r#"{"kind":"origin"}"#.into())
        ));
        for _ in 0..2 {
            let got = block_on(store.candidates(&query(100))).unwrap();
            assert_eq!(got, vec![c.clone()]);
        }
        assert_eq!(
            store.warnings(),
            vec![
                StoreError::Corrupt { grant_id: a.id },
                StoreError::Corrupt { grant_id: b.id }
            ]
        );
        // Only the MAC failure is a control.mac_invalid fact; the undecodable row is a warning only.
        assert_eq!(store.facts().len(), 1);
        assert!(!store.tamper(GrantId::from_uuid(id(99)), &GrantTamper::Unrevoke));
        assert!(
            !store.tamper(c.id, &GrantTamper::ResetConsumed),
            "not a once grant"
        );
        assert!(
            !store.tamper(c.id, &GrantTamper::RunId(RunId::from_uuid(id(4)))),
            "permanent has no run"
        );
    }

    #[test]
    fn state_is_live_and_drain_facts() {
        let key = FakeControlMacKey::new([1; 32]);
        let mut state = MemGrantState::new();
        let mut expiring = grant(10, GrantScope::Permanent, origin("https://a.test"));
        expiring.expires_at_ms = Some(50);
        let revoked = grant(11, GrantScope::Permanent, origin("https://b.test"));
        state
            .insert(&[expiring.clone(), revoked.clone()], &key)
            .unwrap();
        assert!(state.is_live(expiring.id, 49));
        assert!(!state.is_live(expiring.id, 50));
        assert!(
            state
                .revoke(revoked.id, ActorId::from_uuid(id(2)), "r", 1)
                .unwrap()
        );
        assert!(!state.is_live(revoked.id, 1));
        assert!(!state.is_live(GrantId::from_uuid(id(99)), 1));
        assert!(matches!(
            state.revoke(revoked.id, ActorId::from_uuid(id(2)), &"x".repeat(1_001), 1),
            Err(StoreError::Backend { .. })
        ));
        state.tamper(expiring.id, &GrantTamper::GrantDigest([0; 32]));
        assert!(state.candidates(&query(10), &key).is_empty());
        assert_eq!(state.facts().len(), 1);
        assert_eq!(state.drain_facts().len(), 1);
        assert!(state.facts().is_empty());
        assert_eq!(state.warnings().len(), 1);
        assert_eq!(
            format!("{:?}", MemGrantStore::new(Arc::new(key))),
            "MemGrantStore { .. }"
        );
    }
}
