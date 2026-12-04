//! The call ledger's states and transition table (spec 12 §5).
//!
//! [`TRANSITIONS`] is table 5.2 written once. [`can_transition`] reads it; `MemControlStore` and `PgControlStore`
//! call it before every write, and spec 13's `call_transition_ok` trigger is the same table in SQL. Each row also
//! names the spec 08 §4.3 / §4.4 events of its move: the event named after the target state, always, and the
//! events the same transaction may also carry. There is no verdict event and no settle event: a policy
//! `evaluation` rides in the payload of the state event (spec 08 §4.12).

use daromadar_types::ToolClass;

string_enum! {
    /// `tool_calls.state` (spec 12 §5.1; spec 13's `CHECK` lists the same twelve values).
    pub enum CallState {
        /// Validated and bound; inserted by the dispatcher (step 3).
        Requested => "requested",
        /// Refused before any effect (terminal).
        Denied => "denied",
        /// Waiting for the owner's decision after the turn.
        PendingApproval => "pending_approval",
        /// Admitted by policy or by an inline approval; the handler may start.
        Allowed => "allowed",
        /// Approved by the owner after the turn; `exec:{id}` runs it.
        Approved => "approved",
        /// The start marker: committed before the handler of a marked call runs.
        Executing => "executing",
        /// The handler returned and its result is stored (terminal).
        Done => "done",
        /// Ended without a result of its own handler, or with a handler error (terminal).
        Failed => "failed",
        /// An `Effect` whose marker exists without a result: never retried (terminal).
        Indeterminate => "indeterminate",
        /// Denied by the owner after the turn (terminal).
        Rejected => "rejected",
        /// No decision before the approval's deadline (terminal).
        Expired => "expired",
        /// Closed by a run cancel or by a run that ended failed (terminal).
        Cancelled => "cancelled",
    }
}

string_enum! {
    /// `tool_calls.deny_source`: why a call was `denied` (spec 12 §5.1).
    pub enum DenySource {
        /// Policy verdict `Deny` (step 6).
        Policy => "policy",
        /// The owner denied inside the inline wait.
        Approval => "approval",
        /// The inline re-check of spec 12 §7.5 blocked the call, or the approval MAC did not verify.
        PolicyRecheck => "policy_recheck",
        /// The attempt was paused, or the sealed policy hold paused it (steps 4, 5).
        TurnPaused => "turn_paused",
        /// The tool is outside the pinned skill's `allowed_tools` (step 4b).
        SkillScope => "skill_scope",
        /// An `Effect` call while the workspace's audit chain is held (step 4c, spec 12 §17.6).
        AuditIntegrity => "audit_integrity",
        /// The attempt ended or was abandoned before the call was admitted.
        AttemptAbandoned => "attempt_abandoned",
        /// The run was cancelled or ended before the call was admitted.
        RunCancelled => "run_cancelled",
    }
}

string_enum! {
    /// `tool_calls.reject_source`: who rejected a call (spec 12 §5.1). Only the owner rejects.
    pub enum RejectSource {
        /// The owner's `Deny` decision, settled after the turn.
        Owner => "owner",
    }
}

string_enum! {
    /// `tool_calls.fail_kind` (spec 12 §5.1). A separate type from the run's [`FailKind`](crate::FailKind).
    pub enum CallFailKind {
        /// The handler returned an error.
        Handler => "handler",
        /// The handler ran past its timeout.
        Timeout => "timeout",
        /// The client cancelled a Read that had no `executing` marker.
        ClientCancelled => "client_cancelled",
        /// No effect started, or a Read was cut off; never `indeterminate`.
        Interrupted => "interrupted",
        /// An `IdempotentWrite` cut off after its marker: safe to repeat.
        InterruptedIdempotent => "interrupted_idempotent",
        /// The handler needed plaintext while the vault was sealed, before any effect.
        VaultSealed => "vault_sealed",
        /// The approved intent's binding or digest changed before execution (spec 12 §7.5 step 2).
        BindingChanged => "binding_changed",
        /// The execution re-check, its claiming transaction or the audit hold blocked the call (spec 12 §7.5).
        ReevalBlocked => "reeval_blocked",
    }
}

impl CallState {
    /// `true` for denied, done, failed, indeterminate, rejected, expired and cancelled (spec 12 §5.1).
    pub const fn is_terminal(self) -> bool {
        matches!(
            self,
            CallState::Denied
                | CallState::Done
                | CallState::Failed
                | CallState::Indeterminate
                | CallState::Rejected
                | CallState::Expired
                | CallState::Cancelled
        )
    }
}

/// One row of table 5.2: the move `from → to`, allowed for every class or only for `only`.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct Transition {
    /// The state the row leaves.
    pub from: CallState,
    /// The state the row enters.
    pub to: CallState,
    /// `None`: every tool class; `Some(c)`: only class `c`.
    pub only: Option<ToolClass>,
    /// The spec 08 §4.3 event every such move appends: `tool_call.<to>`.
    pub event: &'static str,
    /// Further spec 08 events the same transaction carries when they apply (the approval that closes with the
    /// call, the once-grants that the marker consumes, the new approval of a re-approval).
    pub companions: &'static [&'static str],
}

const fn t(
    from: CallState,
    to: CallState,
    only: Option<ToolClass>,
    event: &'static str,
    companions: &'static [&'static str],
) -> Transition {
    Transition {
        from,
        to,
        only,
        event,
        companions,
    }
}

use CallState as S;

/// Table 5.2 of spec 12, the only edges of the ledger. `requested → requested` (an approval opened, state
/// unchanged, [`APPROVAL_OPENED_EVENT`]) is not a state change and so not in this table.
pub const TRANSITIONS: &[Transition] = &[
    // requested → denied: every DenySource; an approval in its inline wait or opened for the call is cancelled by
    // recovery (`attempt_abandoned`) and by `request_cancel` (`run_cancelled`).
    t(
        S::Requested,
        S::Denied,
        None,
        "tool_call.denied",
        &["approval.cancelled"],
    ),
    t(
        S::Requested,
        S::PendingApproval,
        None,
        "tool_call.pending_approval",
        &[],
    ),
    t(S::Requested, S::Allowed, None, "tool_call.allowed", &[]),
    t(
        S::PendingApproval,
        S::Approved,
        None,
        "tool_call.approved",
        &[],
    ),
    t(
        S::PendingApproval,
        S::Rejected,
        None,
        "tool_call.rejected",
        &[],
    ),
    t(
        S::PendingApproval,
        S::Expired,
        None,
        "tool_call.expired",
        &["approval.expired"],
    ),
    t(
        S::PendingApproval,
        S::Cancelled,
        None,
        "tool_call.cancelled",
        &["approval.cancelled"],
    ),
    t(
        S::Allowed,
        S::Executing,
        None,
        "tool_call.executing",
        &["grant.consumed"],
    ),
    t(S::Allowed, S::Failed, None, "tool_call.failed", &[]),
    t(
        S::Allowed,
        S::Done,
        Some(ToolClass::Read),
        "tool_call.done",
        &[],
    ),
    t(
        S::Approved,
        S::Executing,
        None,
        "tool_call.executing",
        &["grant.consumed"],
    ),
    t(S::Approved, S::Failed, None, "tool_call.failed", &[]),
    t(
        S::Approved,
        S::PendingApproval,
        None,
        "tool_call.pending_approval",
        &["approval.requested"],
    ),
    t(S::Approved, S::Cancelled, None, "tool_call.cancelled", &[]),
    t(S::Executing, S::Done, None, "tool_call.done", &[]),
    t(S::Executing, S::Failed, None, "tool_call.failed", &[]),
    t(
        S::Executing,
        S::Indeterminate,
        Some(ToolClass::Effect),
        "tool_call.indeterminate",
        &[],
    ),
];

/// The event of an approval opened for a call that stays `requested` (spec 12 §5.2, dispatcher step 7).
pub const APPROVAL_OPENED_EVENT: &str = "approval.requested";

/// The row of table 5.2 for `from → to` and `class`, if the move is allowed.
pub fn transition(from: CallState, to: CallState, class: ToolClass) -> Option<&'static Transition> {
    TRANSITIONS
        .iter()
        .find(|r| r.from == from && r.to == to && r.only.is_none_or(|c| c == class))
}

/// Table 5.2: may a call of `class` move from `from` to `to`? Checked by both stores before any write.
pub fn can_transition(from: CallState, to: CallState, class: ToolClass) -> bool {
    transition(from, to, class).is_some()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::{BTreeSet, HashSet};

    const CLASSES: [ToolClass; 3] = [
        ToolClass::Read,
        ToolClass::IdempotentWrite,
        ToolClass::Effect,
    ];

    /// Table 5.2 written a second time, independently of [`TRANSITIONS`]: (from, to, classes).
    fn expected_edges() -> HashSet<(CallState, CallState, ToolClass)> {
        let any: &[(CallState, CallState)] = &[
            (S::Requested, S::Denied),
            (S::Requested, S::PendingApproval),
            (S::Requested, S::Allowed),
            (S::PendingApproval, S::Approved),
            (S::PendingApproval, S::Rejected),
            (S::PendingApproval, S::Expired),
            (S::PendingApproval, S::Cancelled),
            (S::Allowed, S::Executing),
            (S::Allowed, S::Failed),
            (S::Approved, S::Executing),
            (S::Approved, S::Failed),
            (S::Approved, S::PendingApproval),
            (S::Approved, S::Cancelled),
            (S::Executing, S::Done),
            (S::Executing, S::Failed),
        ];
        let mut set = HashSet::new();
        for &(from, to) in any {
            for class in CLASSES {
                set.insert((from, to, class));
            }
        }
        set.insert((S::Executing, S::Indeterminate, ToolClass::Effect));
        set.insert((S::Allowed, S::Done, ToolClass::Read));
        set
    }

    #[test]
    fn table_exhaustive() {
        let expected = expected_edges();
        let mut checked = 0;
        for &from in CallState::ALL {
            for &to in CallState::ALL {
                for class in CLASSES {
                    checked += 1;
                    assert_eq!(
                        can_transition(from, to, class),
                        expected.contains(&(from, to, class)),
                        "{from} -> {to} for {class}"
                    );
                }
            }
        }
        assert_eq!(checked, 12 * 12 * 3);
        assert_eq!(expected.len(), 15 * 3 + 2);
    }

    #[test]
    fn edges_brief_and_spec_forbid() {
        for class in CLASSES {
            assert!(
                !can_transition(S::Requested, S::Cancelled, class),
                "run cancel denies instead"
            );
            assert!(
                !can_transition(S::Allowed, S::Cancelled, class),
                "an allowed call fails as interrupted"
            );
            assert!(
                !can_transition(S::Approved, S::Denied, class),
                "a post-turn recheck fails as reeval_blocked"
            );
            assert!(
                !can_transition(S::Allowed, S::Denied, class),
                "once allowed, every failure is failed"
            );
            assert!(
                !can_transition(S::Approved, S::Done, class),
                "post-turn execution always commits executing"
            );
            assert!(!can_transition(S::Requested, S::Executing, class));
            assert!(!can_transition(S::PendingApproval, S::Executing, class));
        }
        assert!(!can_transition(
            S::Allowed,
            S::Done,
            ToolClass::IdempotentWrite
        ));
        assert!(!can_transition(S::Allowed, S::Done, ToolClass::Effect));
        assert!(!can_transition(
            S::Executing,
            S::Indeterminate,
            ToolClass::Read
        ));
        assert!(!can_transition(
            S::Executing,
            S::Indeterminate,
            ToolClass::IdempotentWrite
        ));
        for &terminal in CallState::ALL.iter().filter(|s| s.is_terminal()) {
            for &to in CallState::ALL {
                for class in CLASSES {
                    assert!(
                        !can_transition(terminal, to, class),
                        "{terminal} is terminal"
                    );
                }
            }
        }
    }

    #[test]
    fn terminal_states_are_spec_12_s_seven() {
        let terminal: Vec<&str> = CallState::ALL
            .iter()
            .filter(|s| s.is_terminal())
            .map(|s| s.as_str())
            .collect();
        assert_eq!(
            terminal,
            [
                "denied",
                "done",
                "failed",
                "indeterminate",
                "rejected",
                "expired",
                "cancelled"
            ]
        );
    }

    #[test]
    fn audit_event_per_edge() {
        let catalog: BTreeSet<&str> = daromadar_audit::EVENT_TYPES.iter().copied().collect();
        for row in TRANSITIONS {
            assert_eq!(
                row.event,
                format!("tool_call.{}", row.to.as_str()),
                "{row:?}"
            );
            assert!(
                catalog.contains(row.event),
                "{} not in spec 08's catalog",
                row.event
            );
            for companion in row.companions {
                assert!(
                    catalog.contains(companion),
                    "{companion} not in spec 08's catalog"
                );
                assert!(
                    !companion.starts_with("tool_call."),
                    "one ledger event per move: {row:?}"
                );
            }
        }
        assert!(catalog.contains(APPROVAL_OPENED_EVENT));
        let companions = |from, to| {
            transition(from, to, ToolClass::Effect)
                .map(|r| r.companions)
                .unwrap()
        };
        assert_eq!(
            companions(S::PendingApproval, S::Expired),
            ["approval.expired"]
        );
        assert_eq!(
            companions(S::PendingApproval, S::Cancelled),
            ["approval.cancelled"]
        );
        assert_eq!(companions(S::Requested, S::Denied), ["approval.cancelled"]);
        assert_eq!(
            companions(S::Approved, S::PendingApproval),
            ["approval.requested"]
        );
        assert_eq!(companions(S::Allowed, S::Executing), ["grant.consumed"]);
        assert_eq!(companions(S::Approved, S::Executing), ["grant.consumed"]);
        assert!(companions(S::Approved, S::Cancelled).is_empty());
        assert!(companions(S::PendingApproval, S::Approved).is_empty());
    }

    /// Spec 08's catalog test: the four names that the event model replaced occur nowhere in this crate.
    #[test]
    fn replaced_event_names_absent_from_crate() {
        let forbidden = [
            concat!("tool_call", ".verdict"),
            concat!("tool_call", ".finished"),
            concat!("tool_call", ".settled"),
            concat!("approval", ".closed"),
        ];
        for name in forbidden {
            assert!(
                !daromadar_audit::EVENT_TYPES.contains(&name),
                "{name} in EVENT_TYPES"
            );
        }
        let mut stack = vec![std::path::PathBuf::from(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/src"
        ))];
        let mut files = 0;
        while let Some(dir) = stack.pop() {
            for entry in std::fs::read_dir(&dir).unwrap() {
                let path = entry.unwrap().path();
                if path.is_dir() {
                    stack.push(path);
                } else if path.extension().is_some_and(|e| e == "rs") {
                    files += 1;
                    let text = std::fs::read_to_string(&path).unwrap();
                    for name in forbidden {
                        assert!(!text.contains(name), "{name} in {}", path.display());
                    }
                }
            }
        }
        assert!(files > 1);
    }

    #[test]
    fn string_enums_round_trip() {
        assert_string_enums!(CallState, DenySource, RejectSource, CallFailKind);
    }
}
