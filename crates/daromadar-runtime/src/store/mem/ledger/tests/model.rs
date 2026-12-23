//! Spec 13 Tests' model-based proptest: random sequences of ledger operations against `MemControlStore` keep the
//! §9.2 invariants of the call ledger. The fast tier runs a few short sequences; module `slow` runs many long ones.

use std::collections::{BTreeMap, BTreeSet};

use daromadar_types::{CallId, TurnId};
use proptest::prelude::*;

use super::super::check_call_row;
use super::super::support::*;
use crate::ledger::{CallState, can_transition};
use crate::store::enums::AttemptState;
use crate::store::{CallInsert, Emit, RunId, RunStatus};

/// One operation of a sequence.
#[derive(Clone, Debug)]
pub(super) enum Op {
    /// `insert_call` in attempt `turn % 3`, with vendor id `vendor` (`None` = no id), of class `class % 3`.
    Insert {
        turn: usize,
        vendor: Option<u8>,
        class: usize,
    },
    /// `transition_call` of the `call % n`-th inserted call to target `target % 6`, from its current state.
    Step { call: usize, target: usize },
    /// The attempt `turn % 3` ends (`finished`) or its token is revoked.
    EndAttempt { turn: usize, finish: bool },
    /// The run gets a cancel request.
    Cancel,
}

pub(super) fn op() -> impl Strategy<Value = Op> {
    prop_oneof![
        4 => (0..3usize, proptest::option::of(0..3u8), 0..3usize)
            .prop_map(|(turn, vendor, class)| Op::Insert { turn, vendor, class }),
        6 => (0..64usize, 0..6usize).prop_map(|(call, target)| Op::Step { call, target }),
        1 => (0..3usize, any::<bool>()).prop_map(|(turn, finish)| Op::EndAttempt { turn, finish }),
        1 => Just(Op::Cancel),
    ]
}

/// The state of every call before an operation, to compare with the states after it.
fn snapshot(env: &Env) -> BTreeMap<CallId, CallState> {
    env.store
        .state()
        .calls
        .values()
        .map(|c| (c.call_id, c.state))
        .collect()
}

/// The number of rows of `turn`.
fn rows_of(env: &Env, turn: TurnId) -> usize {
    env.store
        .state()
        .calls
        .values()
        .filter(|c| c.turn_id == turn)
        .count()
}

/// Runs `ops` and checks the invariants after each one.
pub(super) fn run_model(ops: &[Op]) {
    let env = Env::new();
    let run = env.add_run(50);
    // The newest attempt is (2, 1); the two attempts of turn 1 take calls but admit none in turn.
    let turns = [
        env.add_turn(run, 60, 1, 1),
        env.add_turn(run, 61, 1, 2),
        env.add_turn(run, 62, 2, 1),
    ];
    let mut calls: Vec<CallId> = Vec::new();
    // Each closed attempt with its row count when it closed: no row may appear afterwards.
    let mut closed: BTreeMap<TurnId, usize> = BTreeMap::new();
    let mut cancelled = false;
    let mut expected_head = env.head();
    for (i, op) in ops.iter().enumerate() {
        let before = snapshot(&env);
        match op {
            Op::Insert {
                turn,
                vendor,
                class,
            } => {
                let turn = turns[turn % 3];
                let id = 10_000 + u128::try_from(i).unwrap();
                let vendor = vendor.map(|v| format!("toolu_{v}"));
                let c = env.new_call(id, run, turn, vendor.as_deref(), CLASSES[class % 3]);
                let emit = Emit::audit([requested(&c)]);
                match block_on(env.store.insert_call(c, emit)) {
                    Ok(CallInsert::Inserted { call, .. }) => {
                        assert!(
                            !closed.contains_key(&turn) && !cancelled,
                            "inserted into a closed attempt or run"
                        );
                        calls.push(call.call_id);
                        expected_head += 1;
                    }
                    Ok(CallInsert::Duplicate { call }) => {
                        assert_eq!(call.vendor_call_id, vendor);
                        assert_eq!(call.turn_id, turn);
                    }
                    Err(e) => assert!(
                        e.is_stale("attempt_ended") || e.is_stale("run_cancelled"),
                        "insert: {e:?}"
                    ),
                }
            }
            Op::Step { call, target } => {
                if calls.is_empty() {
                    continue;
                }
                let id = calls[call % calls.len()];
                let from = env.row(id).state;
                let to = TARGETS[target % 6];
                match env.try_step(id, from, step_to(&env, run, to)) {
                    Ok(row) => {
                        assert_eq!(row.state, to);
                        if from != to {
                            expected_head += 1;
                        }
                    }
                    Err(e) => assert!(
                        matches!(e, crate::store::StoreError::IllegalTransition { .. })
                            || e.is_stale("attempt_ended")
                            || e.is_stale("run_cancelled")
                            || e.is_stale("call"),
                        "{from} -> {to}: {e:?}"
                    ),
                }
            }
            Op::EndAttempt { turn, finish } => {
                let turn = turns[turn % 3];
                env.edit_turn(turn, |t| {
                    t.mcp_token_revoked_at_ms.get_or_insert(1);
                    if *finish && t.state.is_open() {
                        t.state = AttemptState::Finished;
                        t.ended_at_ms = Some(1);
                    }
                });
                closed.entry(turn).or_insert_with(|| rows_of(&env, turn));
            }
            Op::Cancel => {
                env.edit_run(run, |r| {
                    r.cancel_requested_at_ms.get_or_insert(1);
                    r.status = RunStatus::Cancelled;
                });
                cancelled = true;
            }
        }
        check_invariants(&env, run, &before, &closed, cancelled);
        assert_eq!(
            env.head(),
            expected_head,
            "one event per committed write, gapless"
        );
    }
}

/// Spec 13 §9.2's ledger invariants, and table 5.2 for every state change since `before`.
fn check_invariants(
    env: &Env,
    run: RunId,
    before: &BTreeMap<CallId, CallState>,
    closed: &BTreeMap<TurnId, usize>,
    cancelled: bool,
) {
    let st = env.store.state();
    let r = &st.runs[&run];
    let mut seqs = BTreeSet::new();
    for t in st.turns.values().filter(|t| t.run_id == run) {
        assert!(seqs.insert(t.change_seq), "change_seq unique");
        let mut call_seqs: Vec<u32> = st
            .calls
            .values()
            .filter(|c| c.turn_id == t.turn_id)
            .map(|c| c.call_seq)
            .collect();
        call_seqs.sort_unstable();
        let gapless: Vec<u32> = (1..=t.last_call_seq).collect();
        assert_eq!(call_seqs, gapless, "call_seq gapless per attempt");
        if let Some(count) = closed.get(&t.turn_id) {
            assert_eq!(call_seqs.len(), *count, "no row after the attempt closed");
        }
        let mut vendors = BTreeSet::new();
        for c in st.calls.values().filter(|c| c.turn_id == t.turn_id) {
            if let Some(v) = &c.vendor_call_id {
                assert!(vendors.insert(v.clone()), "vendor id unique per attempt");
            }
        }
    }
    for c in st.calls.values() {
        assert!(seqs.insert(c.change_seq), "change_seq unique");
        assert!(check_call_row(c).is_ok(), "{c:?}");
        if let Some(&prev) = before.get(&c.call_id)
            && prev != c.state
        {
            assert!(
                can_transition(prev, c.state, c.tool_class),
                "{prev} -> {}",
                c.state
            );
            if cancelled {
                assert!(
                    !matches!(c.state, CallState::Allowed | CallState::Executing),
                    "admitted after the cancel"
                );
            }
        }
    }
    assert!(seqs.iter().all(|s| *s <= r.last_change_seq));
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(12))]

    #[test]
    fn ledger_model_keeps_invariants(ops in proptest::collection::vec(op(), 1..20)) {
        run_model(&ops);
    }
}

mod slow {
    use proptest::prelude::*;

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(2048))]

        #[test]
        fn ledger_model_keeps_invariants_long(ops in proptest::collection::vec(super::op(), 1..80)) {
            super::run_model(&ops);
        }
    }
}
