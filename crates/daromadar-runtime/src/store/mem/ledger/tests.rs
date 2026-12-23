//! The single-group ledger cases of spec 13 Tests on `MemControlStore` (spec 13 §6.4, §7.1, §9; spec 12 §5), run
//! against the inherent methods with rows set up in the tables directly. The cases that need another group's methods
//! (`request_cancel`, `abandon_turn`, approvals) run with the package that completes `ControlStore`.

use daromadar_audit::payloads::RunStatusChanged;
use daromadar_audit::{AuditLog, AuditTarget, NewAuditEvent};
use daromadar_policy::contract::PolicyVersionTamper;
use daromadar_types::{
    ArtifactId, CallId, PolicyVersionId, TaintSet, ToolClass, TrustLevel, TurnId,
};
use serde_json::json;

use super::support::*;
use super::{MutPlan, check_call_row};
use crate::ledger::{
    CallFailKind, CallState, DenySource, RejectSource, TRANSITIONS, can_transition,
};
use crate::store::enums::{
    AnnotationVerdict, AttemptState, ExecutingFrom, PauseReason, VerdictKind,
};
use crate::store::inputs::{CallTransition, NewCall, OwnerAnnotation, PolicyStamp, VolumeTaint};
use crate::store::mem::MemState;
use crate::store::records::{ArtifactRecord, CallInsert, RunChange, TurnRecord};
use crate::store::{ArtifactSensitivity, Emit, RunId, RunStatus, StoreError, WorkspaceId};

mod model;

fn n(i: usize) -> u128 {
    u128::try_from(i).unwrap()
}

/// A `run.status_changed` event (an event that names no call).
fn status_event() -> NewAuditEvent {
    NewAuditEvent {
        event: RunStatusChanged {
            run_id: crate::store::fixtures::run_id(50),
            from: "running".into(),
            to: "waiting_user".into(),
            reason_code: "test".into(),
        }
        .into(),
        run_id: None,
        actor_id: Some(daemon()),
    }
}

/// A transaction whose writes fail after its append: it rolls back whole.
fn rolled_back(env: &Env) -> Result<(), StoreError> {
    env.store.transact_mut(|_| {
        let plan = MutPlan::write((), Emit::audit([status_event()]), |_: &mut MemState| {
            Err(StoreError::Backend {
                sqlstate: "40001".into(),
            })
        });
        Ok((ws(), plan))
    })
}

fn all_grants(env: &Env) -> Vec<daromadar_policy::Grant> {
    block_on(env.store.grants_list(&daromadar_policy::GrantFilter {
        workspace_id: ws(),
        scope: None,
        run_id: None,
        include_revoked: true,
        limit: 100,
    }))
    .unwrap()
}

#[test]
fn insert_call_allocates_gapless_call_seq() {
    let env = Env::new();
    let run = env.add_run(50);
    env.edit_run(run, |r| {
        r.taint = TaintSet::WEB;
        r.tainted_at_ms = Some(5);
    });
    let t1 = env.add_turn(run, 60, 1, 1);
    let t2 = env.add_turn(run, 61, 2, 1);
    let seqs: Vec<u32> = (0..3)
        .map(|i| {
            env.insert(env.new_call(70 + i, run, t1, None, ToolClass::Read))
                .call_seq
        })
        .collect();
    assert_eq!(seqs, [1, 2, 3]);
    let other = env.insert(env.new_call(80, run, t2, None, ToolClass::Read));
    assert_eq!((other.call_seq, other.turn_no, other.attempt), (1, 2, 1));
    let st = env.store.state();
    assert_eq!(st.turns[&t1].last_call_seq, 3);
    assert_eq!(st.turns[&t2].last_call_seq, 1);
    let row = &st.calls[&call_id(70)];
    assert_eq!(row.state, CallState::Requested);
    assert_eq!(
        row.taint_at_request,
        TaintSet::WEB,
        "taint_at_request = runs.taint"
    );
    assert_eq!((row.workspace_id, row.requested_at_ms), (ws(), env.now()));
}

#[test]
fn insert_call_dedupes_vendor_call_id_within_attempt_only() {
    let env = Env::new();
    let run = env.add_run(50);
    let a1 = env.add_turn(run, 60, 1, 1);
    let a2 = env.add_turn(run, 61, 1, 2);
    let first = env.insert(env.new_call(70, run, a1, Some("toolu_1"), ToolClass::Read));
    let again = block_on(env.store.insert_call(
        env.new_call(71, run, a1, Some("toolu_1"), ToolClass::Read),
        Emit::none(),
    ))
    .unwrap();
    assert_eq!(again, CallInsert::Duplicate { call: first });
    let next_attempt = env.insert(env.new_call(72, run, a2, Some("toolu_1"), ToolClass::Read));
    assert_eq!((next_attempt.attempt, next_attempt.call_seq), (2, 1));
}

#[test]
fn insert_call_request_scoped_ids_are_distinct() {
    // API providers scope a tool-use id to the model request (spec 05 §8.1, RESOLUTIONS R6): three rows.
    let env = Env::new();
    let run = env.add_run(50);
    let turn = env.add_turn(run, 60, 1, 1);
    for (i, id) in [(70, "r1:call_0"), (71, "r2:call_0"), (72, "r1#1")] {
        env.insert(env.new_call(i, run, turn, Some(id), ToolClass::Read));
    }
    assert_eq!(env.store.state().calls.len(), 3);
    let again = block_on(env.store.insert_call(
        env.new_call(73, run, turn, Some("r1:call_0"), ToolClass::Read),
        Emit::none(),
    ))
    .unwrap();
    assert!(matches!(again, CallInsert::Duplicate { call } if call.call_id == call_id(70)));
}

#[test]
fn insert_call_duplicate_writes_nothing() {
    let env = Env::new();
    let run = env.add_run(50);
    let turn = env.add_turn(run, 60, 1, 1);
    let first = env.insert(env.new_call(70, run, turn, Some("toolu_1"), ToolClass::Effect));
    for &state in CallState::ALL {
        let stored = env.store.force_call_state(first.call_id, state).unwrap();
        let (head, change, call_seq) = (
            env.head(),
            env.run(run).last_change_seq,
            env.store.state().turns[&turn].last_call_seq,
        );
        // Same id, another tool and other arguments.
        let mut c = env.new_call(71, run, turn, Some("toolu_1"), ToolClass::Read);
        c.tool_name = "notify_user".into();
        c.args = json!({"other": true});
        let emit = Emit::audit([requested(&c)]);
        let got = block_on(env.store.insert_call(c, emit)).unwrap();
        assert_eq!(got, CallInsert::Duplicate { call: stored }, "{state}");
        assert_eq!(env.head(), head, "no audit event ({state})");
        assert_eq!(
            env.run(run).last_change_seq,
            change,
            "no change_seq ({state})"
        );
        assert_eq!(env.store.state().turns[&turn].last_call_seq, call_seq);
        assert!(!env.store.state().calls.contains_key(&call_id(71)));
    }
    // The next insert continues without a gap.
    let before = env.run(run).last_change_seq;
    let next = env.insert(env.new_call(72, run, turn, Some("toolu_2"), ToolClass::Read));
    assert_eq!(next.call_seq, 2);
    assert_eq!(next.change_seq, before + 2, "the turn update, then the row");

    // Two concurrent inserts of one id: one Inserted, one Duplicate with the stored row.
    let threads: Vec<_> = (0..2u128)
        .map(|i| {
            let store = env.store.clone();
            let c = env.new_call(80 + i, run, turn, Some("toolu_race"), ToolClass::Read);
            std::thread::spawn(move || block_on(store.insert_call(c, Emit::none())).unwrap())
        })
        .collect();
    let results: Vec<CallInsert> = threads.into_iter().map(|t| t.join().unwrap()).collect();
    let inserted: Vec<_> = results
        .iter()
        .filter_map(|r| match r {
            CallInsert::Inserted { call, .. } => Some(call.clone()),
            CallInsert::Duplicate { .. } => None,
        })
        .collect();
    assert_eq!(inserted.len(), 1);
    assert!(results.iter().any(
        |r| matches!(r, CallInsert::Duplicate { call } if call.call_id == inserted[0].call_id)
    ));
    assert_eq!(env.store.state().turns[&turn].last_call_seq, 3);
}

#[test]
fn insert_call_refused_for_ended_attempt() {
    let env = Env::new();
    let run = env.add_run(50);
    type Edit = fn(&mut TurnRecord);
    let cases: [(&str, Edit); 3] = [
        ("finished", |t| {
            t.state = AttemptState::Finished;
            t.ended_at_ms = Some(1);
        }),
        ("abandoned", |t| {
            t.state = AttemptState::Abandoned;
            t.ended_at_ms = Some(1);
        }),
        ("revoked", |t| t.mcp_token_revoked_at_ms = Some(1)),
    ];
    for (i, (what, edit)) in cases.into_iter().enumerate() {
        let turn = env.add_turn(run, 60 + n(i), 1 + u32::try_from(i).unwrap(), 1);
        let existing =
            env.insert(env.new_call(70 + n(i), run, turn, Some("toolu_1"), ToolClass::Read));
        env.edit_turn(turn, edit);
        let head = env.head();
        // Also with the vendor call id of an existing row: the fence comes before the dedupe.
        for vendor in [Some("toolu_1"), Some("toolu_2"), None] {
            let got = block_on(env.store.insert_call(
                env.new_call(80 + n(i), run, turn, vendor, ToolClass::Read),
                Emit::audit([denied_event(call_id(80 + n(i)))]),
            ));
            assert!(is_stale(&got, "attempt_ended"), "{what}: {got:?}");
        }
        assert_eq!(env.head(), head);
        assert_eq!(
            env.store.state().turns[&turn].last_call_seq,
            existing.call_seq
        );
        assert!(!env.store.state().calls.contains_key(&call_id(80 + n(i))));
    }
    // A paused attempt still takes calls (the dispatcher denies them as `turn_paused`).
    let paused = env.add_turn(run, 69, 9, 1);
    env.edit_turn(paused, |t| {
        t.state = AttemptState::Paused;
        t.pause_reason = Some(PauseReason::Approval);
        t.paused_at_ms = Some(1);
    });
    env.insert(env.new_call(89, run, paused, None, ToolClass::Read));
}

#[test]
fn insert_call_reports_paused_attempt() {
    let env = Env::new();
    let run = env.add_run(50);
    let turn = env.add_turn(run, 60, 1, 1);
    let insert = |i| {
        block_on(env.store.insert_call(
            env.new_call(i, run, turn, None, ToolClass::Read),
            Emit::none(),
        ))
        .unwrap()
    };
    assert!(matches!(
        insert(70),
        CallInsert::Inserted {
            attempt_state: AttemptState::Starting,
            ..
        }
    ));
    env.edit_turn(turn, |t| {
        t.state = AttemptState::Paused;
        t.pause_reason = Some(PauseReason::UserQuestion);
        t.paused_at_ms = Some(2);
    });
    assert!(matches!(
        insert(71),
        CallInsert::Inserted {
            attempt_state: AttemptState::Paused,
            ..
        }
    ));
}

#[test]
fn insert_call_run_fence_and_row_rules() {
    let env = Env::new();
    let run = env.add_run(50);
    let turn = env.add_turn(run, 60, 1, 1);
    for (status, cancel) in [
        (RunStatus::Running, Some(9)),
        (RunStatus::Completed, None),
        (RunStatus::Failed, None),
        (RunStatus::Cancelled, Some(9)),
    ] {
        env.edit_run(run, |r| {
            r.status = status;
            r.cancel_requested_at_ms = cancel;
        });
        let got = block_on(env.store.insert_call(
            env.new_call(70, run, turn, None, ToolClass::Read),
            Emit::none(),
        ));
        assert!(is_stale(&got, "run_cancelled"), "{status}: {got:?}");
    }
    env.edit_run(run, |r| {
        r.status = RunStatus::Running;
        r.cancel_requested_at_ms = None;
    });
    let base = || env.new_call(70, run, turn, None, ToolClass::Read);
    let cases: Vec<(&str, NewCall, &str)> = vec![
        (
            "empty vendor id",
            NewCall {
                vendor_call_id: Some(String::new()),
                ..base()
            },
            "tool_calls_vendor_call_id_check",
        ),
        (
            "long vendor id",
            NewCall {
                vendor_call_id: Some("é".repeat(201)),
                ..base()
            },
            "tool_calls_vendor_call_id_check",
        ),
        (
            "tool name",
            NewCall {
                tool_name: "Notify".into(),
                ..base()
            },
            "tool_calls_tool_name_check",
        ),
        (
            "cedar action",
            NewCall {
                cedar_action: "9x".into(),
                ..base()
            },
            "tool_calls_cedar_action_check",
        ),
        (
            "binding",
            NewCall {
                resource_binding: json!([]),
                ..base()
            },
            "tool_calls_resource_binding_check",
        ),
        // Two violations: the first in constraint-name order wins.
        (
            "binding and tool name",
            NewCall {
                resource_binding: json!([]),
                tool_name: "X".into(),
                ..base()
            },
            "tool_calls_resource_binding_check",
        ),
    ];
    for (what, c, name) in cases {
        let got = block_on(env.store.insert_call(c, Emit::none()));
        assert!(is_constraint(&got, name), "{what}: {got:?}");
    }
    env.insert(NewCall {
        vendor_call_id: Some("é".repeat(200)),
        ..base()
    });
    let dup = block_on(env.store.insert_call(base(), Emit::none()));
    assert_same!(
        dup,
        Err::<(), _>(StoreError::AlreadyExists {
            entity: "tool_calls"
        })
    );
    let unknown_run = NewCall {
        run_id: crate::store::fixtures::run_id(99),
        ..base()
    };
    assert_same!(
        block_on(env.store.insert_call(unknown_run, Emit::none())),
        Err::<(), _>(StoreError::NotFound { entity: "run" })
    );
    let other_run = env.add_run(51);
    let foreign_turn = env.add_turn(other_run, 61, 1, 1);
    let wrong_turn = NewCall {
        turn_id: foreign_turn,
        ..base()
    };
    assert_same!(
        block_on(env.store.insert_call(wrong_turn, Emit::none())),
        Err::<(), _>(StoreError::NotFound { entity: "turn" })
    );
}

#[test]
fn call_by_vendor_id_within_attempt_only() {
    let env = Env::new();
    let run = env.add_run(50);
    let a1 = env.add_turn(run, 60, 1, 1);
    let a2 = env.add_turn(run, 61, 1, 2);
    let row = env.insert(env.new_call(70, run, a1, Some("toolu_1"), ToolClass::Read));
    let by_id = |t, v| block_on(env.store.call_by_vendor_id(t, v)).unwrap();
    assert_eq!(by_id(a1, "toolu_1"), Some(row.clone()));
    assert_eq!(by_id(a2, "toolu_1"), None);
    assert_eq!(by_id(a1, "toolu_2"), None);
    assert_eq!(block_on(env.store.call(row.call_id)).unwrap(), row);
    assert_same!(
        block_on(env.store.call(call_id(99))),
        Err::<(), _>(StoreError::NotFound {
            entity: "tool_call"
        })
    );
}

/// The CHECK columns a forced `from` state needs before a transition out of it.
fn fixup_for(env: &Env, call: CallId, from: CallState) {
    let mut st = env.store.state();
    let r = st.calls.get_mut(&call).unwrap();
    if matches!(
        from,
        CallState::Allowed | CallState::Approved | CallState::PendingApproval
    ) {
        r.verdict = Some(VerdictKind::Allow);
        r.decided_at_ms.get_or_insert(1);
    }
    if from == CallState::Executing {
        r.executing_at_ms = Some(1);
        r.executing_from = Some(ExecutingFrom::Allowed);
    }
}

/// Every (from, to, class) with `to` one of `transition_call`'s six targets: the table allows it (`Ok`) or the
/// store refuses it with `IllegalTransition` before anything else.
#[test]
fn call_transitions_match_table_exhaustively() {
    let env = Env::new();
    let run = env.add_run(50);
    let turn = env.add_turn(run, 60, 1, 1);
    let mut i = 1000;
    let mut checked = 0;
    for &from in CallState::ALL {
        for to in TARGETS {
            for class in CLASSES {
                i += 1;
                let row = env.insert(env.new_call(i, run, turn, None, class));
                env.store.force_call_state(row.call_id, from).unwrap();
                fixup_for(&env, row.call_id, from);
                let got = env.try_step(row.call_id, from, step_to(&env, run, to));
                if can_transition(from, to, class) {
                    let moved = got.unwrap_or_else(|e| panic!("{from} -> {to} ({class}): {e:?}"));
                    assert_eq!(moved.state, to);
                    assert!(check_call_row(&moved).is_ok());
                } else {
                    assert!(
                        matches!(
                            &got,
                            Err(StoreError::IllegalTransition {
                                entity: "tool_call",
                                ..
                            })
                        ),
                        "{from} -> {to} ({class}): {got:?}"
                    );
                }
                checked += 1;
            }
        }
    }
    assert_eq!(checked, 12 * 6 * 3);
}

/// Spec 12's `ledger_table`: every row of table 5.2 whose target `transition_call` takes moves a fresh row and
/// appends exactly the given event; the rows it does not take belong to `park_call_for_approval`,
/// `settle_approval` and `reapprove_call`.
#[test]
fn ledger_table() {
    let env = Env::new();
    let run = env.add_run(50);
    let turn = env.add_turn(run, 60, 1, 1);
    let mut covered = 0;
    let mut i = 2000;
    for row in TRANSITIONS.iter().filter(|r| TARGETS.contains(&r.to)) {
        let class = row.only.unwrap_or(ToolClass::Effect);
        i += 1;
        let call = env.insert(env.new_call(i, run, turn, None, class));
        env.store.force_call_state(call.call_id, row.from).unwrap();
        fixup_for(&env, call.call_id, row.from);
        let head = env.head();
        let moved = env
            .try_step(call.call_id, row.from, step_to(&env, run, row.to))
            .unwrap();
        assert_eq!(moved.state, row.to, "{row:?}");
        assert_eq!(env.head(), head + 1, "one event, in the same commit");
        covered += 1;
    }
    let others = TRANSITIONS
        .iter()
        .filter(|r| !TARGETS.contains(&r.to))
        .count();
    assert!(
        TRANSITIONS
            .iter()
            .filter(|r| !TARGETS.contains(&r.to))
            .all(|r| matches!(
                r.to,
                CallState::PendingApproval
                    | CallState::Approved
                    | CallState::Rejected
                    | CallState::Expired
                    | CallState::Cancelled
            ))
    );
    assert_eq!(covered + others, TRANSITIONS.len());
}

#[test]
fn idempotent_write_cannot_skip_executing() {
    let env = Env::new();
    let run = env.add_run(50);
    let turn = env.add_turn(run, 60, 1, 1);
    let write = env.call_in(
        70,
        run,
        turn,
        ToolClass::IdempotentWrite,
        CallState::Allowed,
    );
    let got = env.try_step(write.call_id, CallState::Allowed, done(true));
    assert!(matches!(got, Err(StoreError::IllegalTransition { .. })));
    assert_eq!(env.row(write.call_id).state, CallState::Allowed);
    let read = env.call_in(71, run, turn, ToolClass::Read, CallState::Allowed);
    assert_eq!(
        env.step(read.call_id, CallState::Allowed, done(true)).state,
        CallState::Done
    );
}

#[test]
fn effect_call_cannot_finish_without_executing() {
    let env = Env::new();
    let run = env.add_run(50);
    let turn = env.add_turn(run, 60, 1, 1);
    let effect = env.call_in(70, run, turn, ToolClass::Effect, CallState::Allowed);
    for step in [done(true), CallTransition::Indeterminate] {
        let got = env.try_step(effect.call_id, CallState::Allowed, step);
        assert!(matches!(got, Err(StoreError::IllegalTransition { .. })));
    }
    env.step(
        effect.call_id,
        CallState::Allowed,
        env.executing(run, &[], &[]),
    );
    assert_eq!(
        env.step(effect.call_id, CallState::Executing, done(true))
            .state,
        CallState::Done
    );
}

#[test]
fn approved_never_goes_to_done() {
    let env = Env::new();
    let run = env.add_run(50);
    let turn = env.add_turn(run, 60, 1, 1);
    // `exec:{id}` runs after the turn ended: the attempt fence does not apply to `approved → executing`.
    for (i, class) in CLASSES.into_iter().enumerate() {
        let call = env.call_in(70 + n(i), run, turn, class, CallState::Approved);
        let got = env.try_step(call.call_id, CallState::Approved, done(true));
        assert!(
            matches!(got, Err(StoreError::IllegalTransition { .. })),
            "{class}"
        );
        env.edit_turn(turn, |t| t.mcp_token_revoked_at_ms = Some(1));
        let marked = env.step(
            call.call_id,
            CallState::Approved,
            env.executing(run, &[], &[]),
        );
        assert_eq!(marked.executing_from, Some(ExecutingFrom::Approved));
        env.edit_turn(turn, |t| t.mcp_token_revoked_at_ms = None);
    }
}

#[test]
fn reject_source_is_owner_only() {
    // Only the owner rejects (spec 12 §5.1, INV-08): the enum has one value, and no `transition_call` writes it.
    assert_eq!(RejectSource::ALL, &[RejectSource::Owner]);
    let env = Env::new();
    let run = env.add_run(50);
    let turn = env.add_turn(run, 60, 1, 1);
    for (i, source) in DenySource::ALL.iter().enumerate() {
        let call = env.call_in(70 + n(i), run, turn, ToolClass::Read, CallState::Requested);
        let row = env.step(call.call_id, CallState::Requested, denied(*source, true));
        assert_eq!((row.deny_source, row.reject_source), (Some(*source), None));
    }
    let rejected = env.call_in(90, run, turn, ToolClass::Read, CallState::Rejected);
    assert!(rejected.reject_source.is_none());
    assert!(is_constraint(
        &check_call_row(&rejected),
        "tool_calls_check3"
    ));
}

#[test]
fn receipt_flag_sets_receipt_required() {
    let env = Env::new();
    let run = env.add_run(50);
    let turn = env.add_turn(run, 60, 1, 1);
    type Step = fn(bool) -> CallTransition;
    let cases: [(CallState, Step); 3] = [
        (CallState::Requested, |r| denied(DenySource::TurnPaused, r)),
        (CallState::Executing, done),
        (CallState::Executing, |r| failed(CallFailKind::Handler, r)),
    ];
    let mut i = 70;
    for (from, step) in cases {
        for receipt in [true, false] {
            i += 1;
            let call = env.call_in(i, run, turn, ToolClass::IdempotentWrite, from);
            let row = env.step(call.call_id, from, step(receipt));
            assert_eq!(row.receipt_required, receipt, "{from} receipt {receipt}");
        }
        // `false` never clears a flag that is already set.
        i += 1;
        let call = env.call_in(i, run, turn, ToolClass::IdempotentWrite, from);
        env.store
            .state()
            .calls
            .get_mut(&call.call_id)
            .unwrap()
            .receipt_required = true;
        assert!(env.step(call.call_id, from, step(false)).receipt_required);
    }
}

#[test]
fn executing_to_failed_interrupted_every_class() {
    let env = Env::new();
    let run = env.add_run(50);
    let turn = env.add_turn(run, 60, 1, 1);
    for (i, class) in CLASSES.into_iter().enumerate() {
        let call = env.call_in(70 + n(i), run, turn, class, CallState::Executing);
        let row = env.step(
            call.call_id,
            CallState::Executing,
            failed(CallFailKind::Interrupted, true),
        );
        assert_eq!(
            (row.state, row.fail_kind, row.is_error, row.receipt_required),
            (
                CallState::Failed,
                Some(CallFailKind::Interrupted),
                Some(true),
                true
            ),
            "{class}"
        );
        assert_eq!(row.finished_at_ms, Some(env.now()));
    }
    // `interrupted_idempotent` only for an idempotent write.
    let read = env.call_in(80, run, turn, ToolClass::Read, CallState::Executing);
    let got = env.try_step(
        read.call_id,
        CallState::Executing,
        failed(CallFailKind::InterruptedIdempotent, true),
    );
    assert!(is_constraint(&got, "tool_calls_check6"), "{got:?}");
}

#[test]
fn close_moves_accepted_after_token_revoked() {
    let env = Env::new();
    let run = env.add_run(50);
    let turn = env.add_turn(run, 60, 1, 1);
    let requested = env.call_in(70, run, turn, ToolClass::Effect, CallState::Requested);
    let allowed_row = env.call_in(71, run, turn, ToolClass::Effect, CallState::Allowed);
    let executing = env.call_in(72, run, turn, ToolClass::Effect, CallState::Executing);
    let admit_req = env.call_in(73, run, turn, ToolClass::Effect, CallState::Requested);
    let admit_all = env.call_in(74, run, turn, ToolClass::Effect, CallState::Allowed);
    env.edit_turn(turn, |t| t.mcp_token_revoked_at_ms = Some(1));
    let head = env.head();
    let refused = [
        env.try_step(admit_req.call_id, CallState::Requested, env.allowed()),
        env.try_step(
            admit_all.call_id,
            CallState::Allowed,
            env.executing(run, &[], &[]),
        ),
    ];
    for got in &refused {
        assert!(is_stale(got, "attempt_ended"), "{got:?}");
    }
    assert_eq!(env.head(), head, "a fenced CAS appends nothing");
    let closes = [
        (
            requested.call_id,
            CallState::Requested,
            denied(DenySource::AttemptAbandoned, true),
        ),
        (
            allowed_row.call_id,
            CallState::Allowed,
            failed(CallFailKind::Interrupted, true),
        ),
        (
            executing.call_id,
            CallState::Executing,
            failed(CallFailKind::Interrupted, true),
        ),
    ];
    for (call, from, step) in closes {
        assert!(env.step(call, from, step).state.is_terminal());
    }
}

#[test]
fn executing_refused_for_revoked_attempt() {
    let env = Env::new();
    type Edit = fn(&Env, RunId, TurnId);
    let edits: [(&str, Edit); 3] = [
        ("revoked", |env, _, t| {
            env.edit_turn(t, |t| t.mcp_token_revoked_at_ms = Some(1));
        }),
        ("finished", |env, _, t| {
            env.edit_turn(t, |t| {
                t.state = AttemptState::Finished;
                t.ended_at_ms = Some(1);
                t.mcp_token_revoked_at_ms = Some(1);
            });
        }),
        ("superseded", |env, run, _| {
            env.add_turn(run, 99, 1, 2);
        }),
    ];
    for (i, (what, edit)) in edits.into_iter().enumerate() {
        let run = env.add_run(51 + n(i));
        let turn = env.add_turn(run, 60 + n(i), 1, 1);
        let call = env.call_in(70 + n(i), run, turn, ToolClass::Effect, CallState::Allowed);
        edit(&env, run, turn);
        let got = env.try_step(
            call.call_id,
            CallState::Allowed,
            env.executing(run, &[], &[]),
        );
        assert!(is_stale(&got, "attempt_ended"), "{what}: {got:?}");
        assert_eq!(env.row(call.call_id).state, CallState::Allowed);
    }
    // `Executing` from `approved` (`exec:{id}`) is not subject to the attempt fence.
    let run = env.add_run(50);
    let turn = env.add_turn(run, 90, 1, 1);
    let approved = env.call_in(91, run, turn, ToolClass::Effect, CallState::Approved);
    env.edit_turn(turn, |t| {
        t.state = AttemptState::Finished;
        t.ended_at_ms = Some(1);
        t.mcp_token_revoked_at_ms = Some(1);
    });
    let marked = env.step(
        approved.call_id,
        CallState::Approved,
        env.executing(run, &[], &[]),
    );
    assert_eq!(marked.state, CallState::Executing);
}

#[test]
fn admissions_refused_for_cancelled_or_terminal_run() {
    let env = Env::new();
    let run = env.add_run(50);
    let turn = env.add_turn(run, 60, 1, 1);
    let requested = env.call_in(70, run, turn, ToolClass::Effect, CallState::Requested);
    let allowed_row = env.call_in(71, run, turn, ToolClass::Effect, CallState::Allowed);
    let approved = env.call_in(72, run, turn, ToolClass::Effect, CallState::Approved);
    let once = env.once_grant(500, run, approved.call_id);
    for (status, cancel) in [
        (RunStatus::Cancelled, Some(1)),
        (RunStatus::Running, Some(1)),
        (RunStatus::Completed, None),
    ] {
        env.edit_run(run, |r| {
            r.status = status;
            r.cancel_requested_at_ms = cancel;
        });
        let head = env.head();
        let got = [
            env.try_step(requested.call_id, CallState::Requested, env.allowed()),
            env.try_step(
                allowed_row.call_id,
                CallState::Allowed,
                env.executing(run, &[], &[]),
            ),
            env.try_step(
                approved.call_id,
                CallState::Approved,
                env.executing(run, &[once.id], &[once.id]),
            ),
        ];
        for g in &got {
            assert!(is_stale(g, "run_cancelled"), "{status}: {g:?}");
        }
        assert_eq!(env.head(), head, "no audit");
        assert_eq!(
            env.row(approved.call_id).state,
            CallState::Approved,
            "no marker"
        );
    }
    assert_eq!(
        all_grants(&env)[0].uses_remaining,
        Some(1),
        "no consumption"
    );
}

#[test]
fn done_extends_run_taint_in_same_commit() {
    let env = Env::new();
    let run = env.add_run(50);
    let turn = env.add_turn(run, 60, 1, 1);
    let call = env.call_in(70, run, turn, ToolClass::Read, CallState::Allowed);
    let with_taint = |taint_added, artifact: Option<ArtifactId>| CallTransition::Done {
        result: Some(json!({"content": []})),
        artifact,
        result_trust: TrustLevel::Untrusted,
        is_error: false,
        taint_added,
        execution_ms: 4,
        receipt: true,
    };
    // A failed append writes neither the row nor the taint.
    env.store.audit_log().fail_next_appends(1);
    assert!(
        env.try_step(
            call.call_id,
            CallState::Allowed,
            with_taint(TaintSet::WEB, None)
        )
        .is_err()
    );
    assert_eq!(env.run(run).taint, TaintSet::EMPTY);
    assert_eq!(env.row(call.call_id).state, CallState::Allowed);
    env.clock.advance_ms(10);
    let row = env
        .try_step(
            call.call_id,
            CallState::Allowed,
            with_taint(TaintSet::WEB, None),
        )
        .unwrap();
    assert_eq!(row.taint_added, TaintSet::WEB);
    let r = env.run(run);
    assert_eq!((r.taint, r.tainted_at_ms), (TaintSet::WEB, Some(env.now())));
    // A later taint grows the set and keeps the first time.
    let second = env.call_in(71, run, turn, ToolClass::Read, CallState::Allowed);
    env.clock.advance_ms(10);
    env.step(
        second.call_id,
        CallState::Allowed,
        with_taint(TaintSet::HTTP, None),
    );
    let r2 = env.run(run);
    assert_eq!(
        (r2.taint, r2.tainted_at_ms),
        (TaintSet::WEB | TaintSet::HTTP, r.tainted_at_ms)
    );
    // An unknown artifact is the foreign key.
    let third = env.call_in(72, run, turn, ToolClass::Read, CallState::Allowed);
    let unknown = Some(ArtifactId::from_uuid(uuid::Uuid::from_u128(5)));
    let got = env.try_step(
        third.call_id,
        CallState::Allowed,
        with_taint(TaintSet::EMPTY, unknown),
    );
    assert!(
        is_constraint(&got, "tool_calls_workspace_id_result_artifact_id_fkey"),
        "{got:?}"
    );
}

#[test]
fn executing_consumes_once_grants_atomically() {
    let env = Env::new();
    let run = env.add_run(50);
    let turn = env.add_turn(run, 60, 1, 1);
    let call = env.call_in(70, run, turn, ToolClass::Effect, CallState::Approved);
    let g = env.once_grant(500, run, call.call_id);
    // A failed append consumes nothing.
    env.store.audit_log().fail_next_appends(1);
    let step = env.executing(run, &[g.id], &[g.id]);
    assert!(
        env.try_step(call.call_id, CallState::Approved, step)
            .is_err()
    );
    assert_eq!(all_grants(&env)[0].uses_remaining, Some(1));
    assert_eq!(env.row(call.call_id).state, CallState::Approved);
    // The marker and the consumption commit together, with `grant.consumed` in the same Emit.
    let consumed_event = NewAuditEvent {
        event: daromadar_audit::payloads::GrantConsumed {
            grant_id: g.id,
            call_id: call.call_id,
        }
        .into(),
        run_id: Some(run),
        actor_id: Some(daemon()),
    };
    let head = env.head();
    let row = block_on(env.store.transition_call(
        call.call_id,
        CallState::Approved,
        env.executing(run, &[g.id], &[g.id]),
        env.now(),
        Emit::audit([
            executing_event(call.call_id, ToolClass::Effect),
            consumed_event,
        ]),
    ))
    .unwrap();
    assert_eq!(row.state, CallState::Executing);
    assert_eq!(all_grants(&env)[0].uses_remaining, Some(0));
    assert_eq!(
        env.types_from(head + 1),
        ["tool_call.executing", "grant.consumed"]
    );
}

#[test]
fn consume_once_rejects_other_call() {
    let env = Env::new();
    let run = env.add_run(50);
    let turn = env.add_turn(run, 60, 1, 1);
    let approved = env.call_in(70, run, turn, ToolClass::Effect, CallState::Approved);
    // A sibling with the same call digest, admitted inline.
    let sibling = env.call_in(71, run, turn, ToolClass::Effect, CallState::Allowed);
    assert_eq!(approved.call_digest, sibling.call_digest);
    let g = env.once_grant(500, run, approved.call_id);
    let head = env.head();
    let got = env.try_step(
        sibling.call_id,
        CallState::Allowed,
        env.executing(run, &[g.id], &[g.id]),
    );
    assert!(is_stale(&got, "once_grant"), "{got:?}");
    assert_eq!(env.head(), head);
    assert_eq!(env.row(sibling.call_id).state, CallState::Allowed);
    assert_eq!(
        block_on(
            env.store
                .grants_consume_once(&[g.id], sibling.call_id, env.now())
        ),
        Err(daromadar_policy::ConsumeError::AlreadyConsumed(g.id))
    );
    // Listed twice, or revoked: refused as well.
    let twice = env.try_step(
        approved.call_id,
        CallState::Approved,
        env.executing(run, &[], &[g.id, g.id]),
    );
    assert!(is_stale(&twice, "once_grant"));
    block_on(env.store.grants_revoke(g.id, owner(), "test", env.now())).unwrap();
    let revoked = env.try_step(
        approved.call_id,
        CallState::Approved,
        env.executing(run, &[], &[g.id]),
    );
    assert!(is_stale(&revoked, "once_grant"));
    // The grant's own call consumes it.
    let fresh = env.once_grant(501, run, approved.call_id);
    env.step(
        approved.call_id,
        CallState::Approved,
        env.executing(run, &[fresh.id], &[fresh.id]),
    );
}

#[test]
fn executing_recheck_basis_stale() {
    let env = Env::new();
    let run = env.add_run(50);
    let turn = env.add_turn(run, 60, 1, 1);
    let call = env.call_in(70, run, turn, ToolClass::Effect, CallState::Approved);
    type Change = fn(&Env, RunId, &[daromadar_policy::Grant]);
    let changes: [(&str, Change); 7] = [
        ("taint grown", |env, run, _| {
            env.edit_run(run, |r| r.taint = TaintSet::WEB);
        }),
        ("tainted_at set", |env, run, _| {
            env.edit_run(run, |r| r.tainted_at_ms = Some(3));
        }),
        ("trusted origin added", |env, run, _| {
            env.edit_run(run, |r| r.trusted_origins.push("https://a.example".into()));
        }),
        ("workspace origin added", |env, run, _| {
            env.edit_run(run, |r| {
                r.workspace_origins.push("https://b.example".into());
            });
        }),
        ("grant revoked", |env, _, g| {
            block_on(env.store.grants_revoke(g[0].id, owner(), "r", env.now())).unwrap();
        }),
        ("grant expired", |env, _, g| {
            let edit = daromadar_policy::contract::GrantTamper::ExpiresAt(Some(1));
            assert!(env.store.tamper_grant(g[0].id, &edit));
        }),
        ("once grant consumed", |env, _, g| {
            block_on(
                env.store
                    .grants_consume_once(&[g[1].id], call_id(70), env.now()),
            )
            .unwrap();
        }),
    ];
    let mut i = 600;
    for (what, change) in changes {
        i += 2;
        let run_g = env.run_grant(i, run, call.call_id);
        let once_g = env.once_grant(i + 1, run, call.call_id);
        let consumed_by_change = what == "once grant consumed";
        // The step consumes the once grant, except where the change already did.
        let consume = if consumed_by_change {
            Vec::new()
        } else {
            vec![once_g.id]
        };
        let step = env.executing(run, &[run_g.id, once_g.id], &consume);
        change(&env, run, &[run_g, once_g.clone()]);
        let head = env.head();
        let got = env.try_step(call.call_id, CallState::Approved, step);
        assert!(is_stale(&got, "recheck_basis"), "{what}: {got:?}");
        assert_eq!(env.head(), head, "{what}: no audit");
        assert_eq!(env.row(call.call_id).state, CallState::Approved, "{what}");
        let uses = all_grants(&env)
            .into_iter()
            .find(|g| g.id == once_g.id)
            .and_then(|g| g.uses_remaining);
        let want = if consumed_by_change { 0 } else { 1 };
        assert_eq!(uses, Some(want), "{what}: no consumption");
        env.edit_run(run, |r| {
            r.taint = TaintSet::EMPTY;
            r.tainted_at_ms = None;
            r.trusted_origins.clear();
            r.workspace_origins.clear();
        });
    }
    // An unknown grant in the basis is stale too.
    let got = env.try_step(
        call.call_id,
        CallState::Approved,
        env.executing(run, &[grant_id(999)], &[]),
    );
    assert!(is_stale(&got, "recheck_basis"));
}

#[test]
fn calls_for_turn_no_spans_attempts_in_order() {
    let env = Env::new();
    let run = env.add_run(50);
    let a2 = env.add_turn(run, 61, 1, 2);
    let a1 = env.add_turn(run, 60, 1, 1);
    let other = env.add_turn(run, 62, 2, 1);
    env.insert(env.new_call(75, run, a2, None, ToolClass::Read));
    env.insert(env.new_call(74, run, a1, None, ToolClass::Read));
    env.insert(env.new_call(73, run, a1, None, ToolClass::Read));
    env.insert(env.new_call(72, run, other, None, ToolClass::Read));
    let rows = block_on(env.store.calls_for_turn_no(run, 1)).unwrap();
    let got: Vec<(u32, u32)> = rows.iter().map(|c| (c.attempt, c.call_seq)).collect();
    assert_eq!(got, [(1, 1), (1, 2), (2, 1)]);
    assert_eq!(rows[0].call_id, call_id(74));
    let all = block_on(env.store.calls_for_run(run)).unwrap();
    assert_eq!(all.len(), 4);
    assert_eq!(all[3].call_id, call_id(72));
    assert!(
        block_on(env.store.calls_for_turn_no(run, 3))
            .unwrap()
            .is_empty()
    );
}

#[test]
fn owed_receipts_and_rows_changed_since() {
    let env = Env::new();
    let run = env.add_run(50);
    let turn = env.add_turn(run, 60, 1, 1);
    let start = env.run(run).last_change_seq;
    let a = env.call_in(70, run, turn, ToolClass::Read, CallState::Allowed);
    let b = env.call_in(71, run, turn, ToolClass::Read, CallState::Requested);
    env.step(a.call_id, CallState::Allowed, done(true));
    env.step(
        b.call_id,
        CallState::Requested,
        denied(DenySource::Policy, false),
    );
    let owed = block_on(env.store.owed_receipts(run)).unwrap();
    assert_eq!(
        owed.iter().map(|c| c.call_id).collect::<Vec<_>>(),
        [a.call_id]
    );
    env.store
        .state()
        .calls
        .get_mut(&a.call_id)
        .unwrap()
        .receipt_turn_no = Some(2);
    assert!(block_on(env.store.owed_receipts(run)).unwrap().is_empty());
    // Every insert and update took the next change_seq; each row is listed once, in change order.
    let changes = block_on(env.store.rows_changed_since(run, start, 100)).unwrap();
    let seqs: Vec<u64> = changes.iter().map(RunChange::change_seq).collect();
    assert!(seqs.windows(2).all(|w| w[0] < w[1]), "{seqs:?}");
    assert_eq!(seqs.last().copied(), Some(env.run(run).last_change_seq));
    let calls: Vec<_> = changes
        .iter()
        .filter_map(|c| match c {
            RunChange::Call(c) => Some(c.call_id),
            RunChange::Turn(_) => None,
        })
        .collect();
    assert_eq!(calls, [a.call_id, b.call_id]);
    assert!(
        matches!(changes[0], RunChange::Turn(_)),
        "the turn's last_call_seq update"
    );
    assert_eq!(
        block_on(env.store.rows_changed_since(run, start, 1))
            .unwrap()
            .len(),
        1
    );
    let last = env.run(run).last_change_seq;
    assert!(
        block_on(env.store.rows_changed_since(run, last, 10))
            .unwrap()
            .is_empty()
    );
}

#[test]
fn replayed_transition_writes_nothing() {
    let env = Env::new();
    let run = env.add_run(50);
    let turn = env.add_turn(run, 60, 1, 1);
    let call = env.call_in(70, run, turn, ToolClass::Read, CallState::Allowed);
    let first = env
        .try_step(call.call_id, CallState::Allowed, done(true))
        .unwrap();
    let head = env.head();
    let again = env
        .try_step(call.call_id, CallState::Allowed, done(true))
        .unwrap();
    assert_eq!(again, first, "the stored row, unchanged");
    // `receipt: false` asks for nothing the row lacks.
    assert_eq!(
        env.try_step(call.call_id, CallState::Allowed, done(false))
            .unwrap(),
        first
    );
    assert_eq!(env.head(), head, "no Emit on a replay");
    // Other data is a lost CAS, not a replay.
    let changed = CallTransition::Done {
        result: None,
        artifact: None,
        result_trust: TrustLevel::TrustedTool,
        is_error: true,
        taint_added: TaintSet::EMPTY,
        execution_ms: 3,
        receipt: true,
    };
    assert!(is_stale(
        &env.try_step(call.call_id, CallState::Allowed, changed),
        "call"
    ));
    // A row in another state than `from` and the target is a lost CAS.
    let other = env.call_in(71, run, turn, ToolClass::Read, CallState::Allowed);
    assert!(is_stale(
        &env.try_step(
            other.call_id,
            CallState::Requested,
            denied(DenySource::Policy, true)
        ),
        "call"
    ));
}

#[test]
fn transition_rows_follow_spec_13_checks() {
    let env = Env::new();
    let run = env.add_run(50);
    let turn = env.add_turn(run, 60, 1, 1);
    let deny = |source, reason: Option<&str>, text: String| CallTransition::Denied {
        source,
        reason: reason.map(str::to_owned),
        text,
        stamp: None,
        receipt: true,
    };
    let cases = [
        (
            "policy deny without reason",
            deny(DenySource::Policy, None, "DENIED".into()),
            "tool_calls_check5",
        ),
        (
            "deny reason",
            deny(DenySource::Approval, Some("Not snake"), "DENIED".into()),
            "tool_calls_deny_reason_check",
        ),
        (
            "reason text",
            deny(DenySource::Approval, None, "é".repeat(4_001)),
            "tool_calls_reason_text_check",
        ),
        (
            "allowed without a verdict",
            CallTransition::Allowed { stamp: None },
            "tool_calls_check",
        ),
    ];
    for (i, (what, step, name)) in cases.into_iter().enumerate() {
        let id = env
            .call_in(
                70 + n(i),
                run,
                turn,
                ToolClass::Effect,
                CallState::Requested,
            )
            .call_id;
        let head = env.head();
        let got = env.try_step(id, CallState::Requested, step);
        assert!(is_constraint(&got, name), "{what}: {got:?}");
        assert_eq!(env.head(), head, "{what}: nothing written");
        assert_eq!(env.row(id).state, CallState::Requested, "{what}");
    }
    // A volume taint has no table before m5-sandbox: refused, never dropped.
    let id = env
        .call_in(80, run, turn, ToolClass::Effect, CallState::Allowed)
        .call_id;
    let with_volume = CallTransition::Executing {
        consume_once: Vec::new(),
        volume_taint: Some(VolumeTaint {
            volume_name: "project".into(),
            bits: TaintSet::FILE_FROM_NETWORK,
        }),
        recheck: None,
        basis: env.basis(run, &[]),
    };
    let got = env.try_step(id, CallState::Allowed, with_volume);
    assert!(is_constraint(&got, "sandbox_volumes"), "{got:?}");
    // A failure with a stored result is labelled untrusted; a stamp keeps the first decision time.
    let id = env
        .call_in(81, run, turn, ToolClass::Effect, CallState::Requested)
        .call_id;
    let allowed_at = env.now();
    env.step(id, CallState::Requested, env.allowed());
    env.clock.advance_ms(5);
    let row = env.step(
        id,
        CallState::Allowed,
        CallTransition::Failed {
            kind: CallFailKind::ReevalBlocked,
            result: Some(json!({"content": []})),
            text: None,
            execution_ms: None,
            receipt: true,
            recheck: Some(env.stamp(VerdictKind::Deny)),
        },
    );
    assert_eq!(row.result_trust, Some(TrustLevel::Untrusted));
    assert_eq!(row.verdict, Some(VerdictKind::Deny));
    assert_eq!(row.decided_at_ms, Some(allowed_at));
    let mut broken = row;
    broken.redaction_no = 1;
    assert!(is_constraint(
        &check_call_row(&broken),
        "tool_calls_check17"
    ));
}

/// `tool_calls_policy_version_id_fkey` (spec 13 §6.4): a stamp names a stored policy version. The check reads
/// `policy_versions` without verifying MACs, as a foreign key does, so it records no `control.mac_invalid`.
#[test]
fn stamp_names_a_stored_policy_version() {
    let env = Env::new();
    let run = env.add_run(50);
    let turn = env.add_turn(run, 60, 1, 1);
    let id = env
        .call_in(70, run, turn, ToolClass::Effect, CallState::Requested)
        .call_id;
    let unknown = CallTransition::Allowed {
        stamp: Some(PolicyStamp {
            policy_version_id: PolicyVersionId::from_uuid(uuid::Uuid::from_u128(4)),
            ..env.stamp(VerdictKind::Allow)
        }),
    };
    let head = env.head();
    let got = env.try_step(id, CallState::Requested, unknown);
    assert!(
        is_constraint(&got, "tool_calls_policy_version_id_fkey"),
        "{got:?}"
    );
    assert_eq!(env.head(), head, "nothing written");
    assert_eq!(env.row(id).state, CallState::Requested);
    // The CHECKs come first: a policy deny without a reason, stamped with the unknown version, is the CHECK.
    let both = CallTransition::Denied {
        source: DenySource::Policy,
        reason: None,
        text: "DENIED".into(),
        stamp: Some(PolicyStamp {
            policy_version_id: PolicyVersionId::from_uuid(uuid::Uuid::from_u128(4)),
            ..env.stamp(VerdictKind::Deny)
        }),
        receipt: true,
    };
    let got = env.try_step(id, CallState::Requested, both);
    assert!(is_constraint(&got, "tool_calls_check5"), "{got:?}");
    // A stored version whose MAC no longer verifies is still a row of the table.
    let tamper = PolicyVersionTamper::ControlMac(Some([7; 32]));
    assert!(env.store.tamper_policy_version(env.policy, &tamper));
    let facts = env.store.policy_version_facts().len();
    let row = env.step(id, CallState::Requested, env.allowed());
    assert_eq!(row.policy_version_id, Some(env.policy));
    assert_eq!(
        env.store.policy_version_facts().len(),
        facts,
        "no control.mac_invalid"
    );
}

/// Spec 13 Tests `emit_appends_gapless_chain_with_prev_hash`, for `insert_call` and `transition_call`: each commit
/// appends its `Emit.audit` in order, gapless, each entry chained to the one before from the genesis on.
#[test]
fn emit_appends_gapless_chain_with_prev_hash() {
    let env = Env::new();
    let run = env.add_run(50);
    let turn = env.add_turn(run, 60, 1, 1);
    let c = env.new_call(70, run, turn, None, ToolClass::IdempotentWrite);
    let head = env.head();
    let emit = Emit::audit([requested(&c), status_event()]);
    block_on(env.store.insert_call(c, emit)).unwrap();
    block_on(env.store.transition_call(
        call_id(70),
        CallState::Requested,
        env.allowed(),
        env.now(),
        Emit::audit([status_event()]),
    ))
    .unwrap();
    assert_eq!(
        env.types_from(head + 1),
        [
            "tool_call.requested",
            "run.status_changed",
            "run.status_changed"
        ]
    );
    let chain = block_on(env.store.audit_log().chain(ws())).unwrap();
    let mut prev = chain.genesis_hash;
    for (i, e) in env.entries(1).iter().enumerate() {
        assert_eq!(e.header.seq, u64::try_from(i).unwrap() + 1);
        assert_eq!(e.header.prev_hash, prev);
        prev = e.header.entry_hash;
    }
    assert_eq!(
        block_on(env.store.audit_log().head(ws())).unwrap().hash,
        prev
    );
}

/// Spec 13 Tests `audit_per_mutation`: every write method of the ledger appends exactly the events its `Emit`
/// carries, and nothing else.
#[test]
fn audit_per_mutation() {
    let env = Env::new();
    let run = env.add_run(50);
    let turn = env.add_turn(run, 60, 1, 1);
    let c = env.new_call(70, run, turn, None, ToolClass::Effect);
    let head = env.head();
    block_on(
        env.store
            .insert_call(c.clone(), Emit::audit([requested(&c)])),
    )
    .unwrap();
    assert_eq!(env.types_from(head + 1), ["tool_call.requested"]);
    let head = env.head();
    block_on(env.store.transition_call(
        c.call_id,
        CallState::Requested,
        env.allowed(),
        env.now(),
        Emit::audit([status_event(), status_event()]),
    ))
    .unwrap();
    assert_eq!(env.head(), head + 2, "transition_call");
    env.step(c.call_id, CallState::Allowed, env.executing(run, &[], &[]));
    env.step(
        c.call_id,
        CallState::Executing,
        CallTransition::Indeterminate,
    );
    let head = env.head();
    let note = OwnerAnnotation {
        verdict: AnnotationVerdict::Happened,
        note: None,
    };
    block_on(env.store.annotate_call(
        ws(),
        c.call_id,
        note,
        owner(),
        env.now(),
        Emit::audit([status_event()]),
    ))
    .unwrap();
    assert_eq!(env.head(), head + 1, "annotate_call");
    let head = env.head();
    block_on(env.store.redact_call(
        c.call_id,
        "personal_data".into(),
        env.now(),
        Emit::audit([status_event()]),
    ))
    .unwrap();
    assert_eq!(env.head(), head + 1, "redact_call");
    let orphan = env.call_in(71, run, turn, ToolClass::Read, CallState::Executing);
    env.edit_run(run, |r| r.status = RunStatus::Failed);
    let head = env.head();
    let event = failed_event(
        orphan.call_id,
        daromadar_audit::payloads::CallFailKind::Interrupted,
    );
    block_on(env.store.repair_orphan_executing(
        run,
        &[orphan.call_id],
        env.now(),
        Emit::audit([event]),
    ))
    .unwrap();
    assert_eq!(
        env.types_from(head + 1),
        ["tool_call.failed"],
        "repair_orphan_executing"
    );
}

/// Spec 13 Tests `failed_cas_appends_no_audit_and_no_outbox`, for `transition_call`: a refused CAS applies none of
/// its `Emit`, and the same `Emit` on a move that commits applies all of it.
#[test]
fn failed_cas_appends_no_audit_and_no_outbox() {
    let env = Env::new();
    let run = env.add_run(50);
    let turn = env.add_turn(run, 60, 1, 1);
    env.insert(env.new_call(70, run, turn, None, ToolClass::IdempotentWrite));
    // A refused CAS writes no event and no outbox row.
    let mut emit = Emit::audit([denied_event(call_id(70))]);
    emit.outbox.push(daromadar_otel::outbox::OutboxRecord {
        event_id: uuid::Uuid::from_u128(80),
        workspace_id: Some(ws()),
        target: daromadar_otel::outbox::AnalyticsTable::ToolCalls,
        entity_id: uuid::Uuid::from_u128(70),
        row: json!({}),
    });
    let head = env.head();
    let got = block_on(env.store.transition_call(
        call_id(70),
        CallState::Allowed,
        failed(CallFailKind::Interrupted, true),
        env.now(),
        emit.clone(),
    ));
    assert!(is_stale(&got, "call"));
    assert_eq!(env.head(), head);
    assert!(env.store.state().outbox.is_empty());
    // The same Emit with a move that commits inserts the outbox row with the event.
    block_on(env.store.transition_call(
        call_id(70),
        CallState::Requested,
        denied(DenySource::TurnPaused, true),
        env.now(),
        emit,
    ))
    .unwrap();
    assert_eq!(env.head(), head + 1);
    assert_eq!(env.store.state().outbox.len(), 1);
}

#[test]
fn effect_marker_refused_on_detecting_tx() {
    let env = Env::new();
    let run = env.add_run(50);
    let turn = env.add_turn(run, 60, 1, 1);
    let effect = env.call_in(70, run, turn, ToolClass::Effect, CallState::Allowed);
    let write = env.call_in(
        71,
        run,
        turn,
        ToolClass::IdempotentWrite,
        CallState::Allowed,
    );
    let foreign = env
        .store
        .audit_log()
        .tamper()
        .append_foreign(ws(), status_event())
        .unwrap();
    let tracker = env.store.audit_log().head_tracker();
    let marker = |call, class| {
        block_on(env.store.transition_call(
            call,
            CallState::Allowed,
            env.executing(run, &[], &[]),
            env.now(),
            Emit::audit([executing_event(call, class)]),
        ))
    };
    let got = marker(effect.call_id, ToolClass::Effect);
    assert!(is_stale(&got, "audit_chain"), "{got:?}");
    assert_eq!(
        env.row(effect.call_id).state,
        CallState::Allowed,
        "no marker"
    );
    assert!(tracker.hold(ws()));
    // The detection was committed alone, right after the foreign entry.
    let after = env.entries(foreign.seq + 1);
    assert_eq!(after.len(), 1);
    assert_eq!(after[0].header.event_type, "audit.head_mismatch");
    assert_eq!(after[0].header.actor_id, Some(daemon()));
    assert!(tracker.drain_detections().is_empty());
    // Under the hold an Effect marker is refused again without a new detection; other classes commit.
    let head = env.head();
    assert!(is_stale(
        &marker(effect.call_id, ToolClass::Effect),
        "audit_chain"
    ));
    assert_eq!(env.head(), head);
    let marked = marker(write.call_id, ToolClass::IdempotentWrite).unwrap();
    assert_eq!(marked.state, CallState::Executing);
    assert_eq!(env.types_from(head + 1), ["tool_call.executing"]);
}

#[test]
fn head_mismatch_survives_rollback() {
    let env = Env::new();
    let run = env.add_run(50);
    let turn = env.add_turn(run, 60, 1, 1);
    let call = env.call_in(70, run, turn, ToolClass::Read, CallState::Allowed);
    let tracker = env.store.audit_log().head_tracker();
    let expected = tracker.expected_head(ws()).unwrap();
    env.store
        .audit_log()
        .tamper()
        .append_foreign(ws(), status_event())
        .unwrap();
    let foreign_seq = env.head();
    assert!(rolled_back(&env).is_err());
    assert!(tracker.hold(ws()), "the hold is on at once");
    assert_eq!(tracker.expected_head(ws()), Some(expected), "unchanged");
    assert_eq!(env.head(), foreign_seq, "nothing committed");
    // Without the daemon's standalone append, the next append detects the same head again and commits it first.
    assert_eq!(tracker.drain_detections().len(), 1);
    let emit = Emit::audit([executing_event(call.call_id, ToolClass::Read)]);
    block_on(env.store.transition_call(
        call.call_id,
        CallState::Allowed,
        done(true),
        env.now(),
        emit,
    ))
    .unwrap();
    assert_eq!(
        env.types_from(foreign_seq + 1),
        ["audit.head_mismatch", "tool_call.executing"]
    );
}

#[test]
fn rolled_back_append_no_false_mismatch() {
    let env = Env::new();
    let run = env.add_run(50);
    let turn = env.add_turn(run, 60, 1, 1);
    let call = env.call_in(70, run, turn, ToolClass::Read, CallState::Allowed);
    let head = env.head();
    assert!(rolled_back(&env).is_err());
    assert_eq!(env.head(), head);
    env.try_step(call.call_id, CallState::Allowed, done(true))
        .unwrap();
    assert_eq!(env.types_from(head + 1), ["tool_call.executing"]);
    let tracker = env.store.audit_log().head_tracker();
    assert!(!tracker.hold(ws()));
    assert!(tracker.drain_detections().is_empty());
}

#[test]
fn commit_report_race() {
    // Another writer of this process commits and reports late; the store's next transaction promotes that head and
    // detects nothing.
    let env = Env::new();
    let run = env.add_run(50);
    let turn = env.add_turn(run, 60, 1, 1);
    let call = env.call_in(70, run, turn, ToolClass::Read, CallState::Allowed);
    let late = {
        let mut tx = env.store.audit_log().begin_tx();
        tx.append(AuditTarget::Workspace(ws()), vec![status_event()])
            .unwrap();
        tx.commit_deferred()
    };
    let head = env.head();
    env.try_step(call.call_id, CallState::Allowed, done(true))
        .unwrap();
    for p in late {
        p.committed();
    }
    assert_eq!(env.types_from(head + 1), ["tool_call.executing"]);
    assert!(!env.store.audit_log().head_tracker().hold(ws()));
}

#[test]
fn annotate_call_owner_only_and_reowes_receipt() {
    let env = Env::new();
    let run = env.add_run(50);
    let turn = env.add_turn(run, 60, 1, 1);
    let effect = env.call_in(70, run, turn, ToolClass::Effect, CallState::Executing);
    let note = OwnerAnnotation {
        verdict: AnnotationVerdict::DidNotHappen,
        note: Some("checked the log".into()),
    };
    let annotate = |ws_id, by, emit| {
        block_on(
            env.store
                .annotate_call(ws_id, effect.call_id, note.clone(), by, env.now(), emit),
        )
    };
    assert!(is_stale(&annotate(ws(), owner(), Emit::none()), "call"));
    env.step(
        effect.call_id,
        CallState::Executing,
        CallTransition::Indeterminate,
    );
    env.store
        .state()
        .calls
        .get_mut(&effect.call_id)
        .unwrap()
        .receipt_turn_no = Some(2);
    assert_same!(
        annotate(ws(), daemon(), Emit::none()),
        Err::<(), _>(StoreError::Forbidden {
            reason: "only the owner annotates a call"
        })
    );
    let elsewhere = WorkspaceId::from_uuid(uuid::Uuid::from_u128(77));
    assert_same!(
        annotate(elsewhere, owner(), Emit::none()),
        Err::<(), _>(StoreError::NotFound {
            entity: "tool_call"
        })
    );
    let head = env.head();
    let row = annotate(ws(), owner(), Emit::audit([status_event()])).unwrap();
    assert_eq!(
        row.owner_annotation,
        Some(json!({"verdict": "did_not_happen", "note": "checked the log"}))
    );
    assert_eq!(
        (row.receipt_required, row.receipt_turn_no),
        (true, None),
        "owed again"
    );
    assert_eq!(env.head(), head + 1);
    assert_eq!(
        annotate(ws(), owner(), Emit::audit([status_event()])).unwrap(),
        row
    );
    assert_eq!(env.head(), head + 1, "the same annotation is a replay");
}

#[test]
fn redact_call_is_repeatable_and_expires_receipts() {
    let env = Env::new();
    let run = env.add_run(50);
    let turn = env.add_turn(run, 60, 1, 1);
    let read = env.call_in(71, run, turn, ToolClass::Read, CallState::Allowed);
    env.step(read.call_id, CallState::Allowed, done(true));
    let receipt = ArtifactRecord {
        artifact_id: ArtifactId::from_uuid(uuid::Uuid::from_u128(5)),
        workspace_id: ws(),
        run_id: Some(run),
        source_call_id: Some(read.call_id),
        sha256: [4; 32],
        size_bytes: 10,
        mime: "text/plain".into(),
        path: crate::store::artifact_path(&[4; 32]),
        sensitivity: ArtifactSensitivity::Untrusted,
        taint: TaintSet::EMPTY,
        label: Some("dev_effect_append.receipt".into()),
        created_at_ms: 1,
        expires_at_ms: None,
        deleted_at_ms: None,
    };
    let spill = ArtifactRecord {
        artifact_id: ArtifactId::from_uuid(uuid::Uuid::from_u128(6)),
        label: Some("spill".into()),
        ..receipt.clone()
    };
    for a in [&receipt, &spill] {
        env.store.state().artifacts.insert(a.artifact_id, a.clone());
    }
    for round in 1..=2 {
        env.clock.advance_ms(1);
        let emit = Emit::audit([status_event()]);
        block_on(
            env.store
                .redact_call(read.call_id, "leaked_secret".into(), env.now(), emit),
        )
        .unwrap();
        let row = env.row(read.call_id);
        assert_eq!(row.args, json!("[redacted: leaked_secret]"));
        assert_eq!(row.result, Some(json!("[redacted: leaked_secret]")));
        assert_eq!(
            (row.redaction_no, row.redacted_at_ms),
            (round, Some(env.now()))
        );
        assert_eq!(row.call_digest, read.call_digest);
    }
    let st = env.store.state();
    assert!(st.artifacts[&receipt.artifact_id].expires_at_ms.is_some());
    assert_eq!(st.artifacts[&spill.artifact_id].expires_at_ms, None);
    drop(st);
    assert_same!(
        block_on(
            env.store
                .redact_call(call_id(99), "x".into(), env.now(), Emit::none())
        ),
        Err::<(), _>(StoreError::NotFound {
            entity: "tool_call"
        })
    );
    assert!(format!("{:?}", MutPlan::nothing(1)).contains("writes: false"));
}
