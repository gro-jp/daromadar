//! [`MemControlStore`] and its state layout (spec 13 §12, spec 12 §18).
//!
//! `MemControlStore` keeps one [`MemState`] behind one `std::sync::Mutex`, never held across an `.await`, uses its
//! injected `Clock` as the store clock (spec 13 §2) and appends `Emit.audit` through `daromadar_audit::MemAuditLog`
//! inside the same lock, so that a state change and its audit events are atomic and chain hashes match the
//! PostgreSQL store byte for byte. It also holds the `MemProviderStateStore` (spec 05 §3.3) that `abandon_turn`
//! writes under the same lock. The mem store is always compiled: other crates' fast tests use it.
//!
//! Each table is one `BTreeMap` keyed by its primary key, so iteration order is deterministic. The uniqueness rules
//! are spec 13's constraints, checked by the methods. Spec 07's three supertraits run on the policy crate's own
//! state structs, kept here under the same lock, so a grant consumed by an `executing` marker and the marker commit
//! together. A record that a lookup returns with the actor's joined `role` stores the role current at insert; the
//! v1 tables never change a role.
//!
//! Module [`control`] holds the store itself, which trait impl each M2 package adds, and the one transaction every
//! write method runs in.

use std::collections::BTreeMap;
use std::ops::Bound;

use daromadar_otel::outbox::OutboxRecord;
use daromadar_policy::mem::{MemBudgetState, MemGrantState, MemPolicyVersionState};
use daromadar_types::{
    ActorId, ApiTokenId, ApprovalId, ArtifactId, CallId, CredentialId, NotificationId, RunId,
    SessionId, TurnId, WorkspaceId,
};

use crate::store::records::{
    ActorRecord, ApiTokenRecord, ApprovalRecord, ArtifactRecord, CallRecord, CredentialRecord,
    MessageRecord, NotificationRecord, RunRecord, SchemaStatusRow, SessionRecord, TurnRecord,
    WorkspaceRecord,
};

pub mod control;
mod force;
mod ledger;
mod maintenance;
mod orphans;
mod policy;
mod runs;
mod tenancy;
mod transcript;

pub use control::MemControlStore;
pub use tenancy::{DAEMON_DISPLAY_NAME, DAEMON_HANDLE, OWNER_HANDLE};
pub use transcript::{TURN_INPUT_RECEIPTS_KEY, redacted_content};

/// Every M2 table of the `daromadar` schema, in memory (spec 13 §6.1 to §6.7), plus the state of spec 07's mem
/// stores. The audit tables are `MemAuditLog`'s and the provider tables `MemProviderStateStore`'s.
#[derive(Debug, Default)]
pub struct MemState {
    /// `workspaces`.
    pub workspaces: BTreeMap<WorkspaceId, WorkspaceRecord>,
    /// `actors`.
    pub actors: BTreeMap<ActorId, ActorRecord>,
    /// `console_credentials`.
    pub credentials: BTreeMap<CredentialId, CredentialRecord>,
    /// `console_sessions`.
    pub sessions: BTreeMap<SessionId, SessionRecord>,
    /// `api_tokens`.
    pub api_tokens: BTreeMap<ApiTokenId, ApiTokenRecord>,
    /// `runs`.
    pub runs: BTreeMap<RunId, RunRecord>,
    /// `turns`, one row per attempt.
    pub turns: BTreeMap<TurnId, TurnRecord>,
    /// `messages`, keyed `(run_id, seq)` like its primary key.
    pub messages: BTreeMap<(RunId, u64), MessageRecord>,
    /// `tool_calls`.
    pub calls: BTreeMap<CallId, CallRecord>,
    /// `approvals`.
    pub approvals: BTreeMap<ApprovalId, ApprovalRecord>,
    /// `notifications` (questions included).
    pub notifications: BTreeMap<NotificationId, NotificationRecord>,
    /// `artifacts`.
    pub artifacts: BTreeMap<ArtifactId, ArtifactRecord>,
    /// `_migrations`, by version.
    pub migrations: BTreeMap<i32, SchemaStatusRow>,
    /// `telemetry_outbox`, in insertion order (the identity `id` is the position + 1). M2 has no producer and no
    /// consumer (spec 12 §17.2); the store inserts what an `Emit` carries.
    pub outbox: Vec<OutboxRecord>,
    /// `grants` (spec 07's `MemGrantState`).
    pub grants: MemGrantState,
    /// `budget_reservations` and the run budget counters (spec 07's `MemBudgetState`).
    pub budget: MemBudgetState,
    /// `policy_versions` (spec 07's `MemPolicyVersionState`).
    pub policy_versions: MemPolicyVersionState,
}

impl MemState {
    /// Empty tables.
    pub fn new() -> Self {
        Self::default()
    }

    /// The attempts of `(run, turn_no)`, ordered by attempt (scan of `turns`).
    pub fn attempts(&self, run: RunId, turn_no: u32) -> Vec<&TurnRecord> {
        let mut rows: Vec<&TurnRecord> = self
            .turns
            .values()
            .filter(|t| t.run_id == run && t.turn_no == turn_no)
            .collect();
        rows.sort_by_key(|t| t.attempt);
        rows
    }

    /// The run's newest attempt: the highest `turn_no`, then the highest attempt.
    pub fn newest_attempt(&self, run: RunId) -> Option<&TurnRecord> {
        self.turns
            .values()
            .filter(|t| t.run_id == run)
            .max_by_key(|t| (t.turn_no, t.attempt))
    }

    /// The row of `(turn_id, vendor_call_id)` (spec 13's `tool_calls_vendor_dedupe`).
    pub fn call_by_vendor_id(&self, turn: TurnId, vendor_call_id: &str) -> Option<&CallRecord> {
        self.calls
            .values()
            .find(|c| c.turn_id == turn && c.vendor_call_id.as_deref() == Some(vendor_call_id))
    }

    /// The transcript rows of `run` after `after_seq`, in `seq` order.
    pub fn messages_after(
        &self,
        run: RunId,
        after_seq: u64,
    ) -> impl Iterator<Item = &MessageRecord> {
        self.messages
            .range((
                Bound::Excluded((run, after_seq)),
                Bound::Included((run, u64::MAX)),
            ))
            .map(|(_, m)| m)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::fixtures::{self, run_id, turn_id, uuid};

    #[test]
    fn attempt_and_message_scans() {
        let (run, other) = (run_id(50), run_id(51));
        let mut st = MemState::new();
        for t in [
            fixtures::turn(run, turn_id(10), 1, 2),
            fixtures::turn(run, turn_id(11), 1, 1),
            fixtures::turn(run, turn_id(12), 2, 1),
            fixtures::turn(other, turn_id(13), 3, 1),
        ] {
            st.turns.insert(t.turn_id, t);
        }
        let attempts: Vec<u32> = st.attempts(run, 1).iter().map(|t| t.attempt).collect();
        assert_eq!(attempts, [1, 2]);
        let newest = st.newest_attempt(run).unwrap();
        assert_eq!((newest.turn_no, newest.attempt), (2, 1));
        assert!(st.newest_attempt(run_id(52)).is_none());

        for seq in 1..=3 {
            st.messages.insert((run, seq), fixtures::message(run, seq));
        }
        st.messages.insert((other, 1), fixtures::message(other, 1));
        let seqs: Vec<u64> = st.messages_after(run, 1).map(|m| m.seq).collect();
        assert_eq!(seqs, [2, 3]);
        assert_eq!(st.messages_after(run, u64::MAX).count(), 0);
        st.messages
            .insert((run, u64::MAX), fixtures::message(run, u64::MAX));
        assert_eq!(st.messages_after(run, u64::MAX).count(), 0);
        assert_eq!(st.messages_after(run, u64::MAX - 1).count(), 1);
    }

    #[test]
    fn vendor_dedupe_scan_is_per_attempt() {
        let run = run_id(60);
        let (t1, t2) = (turn_id(61), turn_id(62));
        let call = |n| CallId::from_uuid(uuid(n));
        let mut st = MemState::new();
        for c in [
            fixtures::call(call(1), run, t1, Some("toolu_a")),
            fixtures::call(call(2), run, t2, Some("toolu_a")),
            fixtures::call(call(3), run, t1, None),
        ] {
            st.calls.insert(c.call_id, c);
        }
        assert_eq!(
            st.call_by_vendor_id(t1, "toolu_a").unwrap().call_id,
            call(1)
        );
        assert_eq!(
            st.call_by_vendor_id(t2, "toolu_a").unwrap().call_id,
            call(2)
        );
        assert!(st.call_by_vendor_id(t1, "toolu_b").is_none());
    }
}
