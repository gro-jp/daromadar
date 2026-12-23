//! Red-team cases of the call ledger (spec 14 §10, spec 11 §10).

use daromadar_types::{TaintSet, ToolClass, TrustLevel};
use serde_json::json;

use super::support::*;
use crate::ledger::CallState;
use crate::store::inputs::CallTransition;
use crate::store::{Emit, StoreError};

/// SEC-AUD-07: an audit append that fails inside a transition leaves the transition uncommitted (spec 14 INV-14):
/// no row, no marker, no grant consumption, no run taint, no event; the same calls commit once the store can append.
#[test]
fn sec_aud_07_failed_append_commits_no_transition() {
    let env = Env::new();
    let run = env.add_run(50);
    let turn = env.add_turn(run, 60, 1, 1);
    let failure = || StoreError::Backend {
        sqlstate: crate::store::mem::control::MEM_STORAGE_SQLSTATE.into(),
    };

    // insert_call
    let head = env.head();
    let c = env.new_call(70, run, turn, Some("toolu_1"), ToolClass::Effect);
    env.store.audit_log().fail_next_appends(1);
    let got = block_on(
        env.store
            .insert_call(c.clone(), Emit::audit([requested(&c)])),
    );
    assert_same!(got, Err::<(), _>(failure()));
    assert!(env.store.state().calls.is_empty());
    assert_eq!(env.store.state().turns[&turn].last_call_seq, 0);
    assert_eq!(env.head(), head);

    // transition_call: the Effect marker with a once-grant consumption
    let approved = env.call_in(71, run, turn, ToolClass::Effect, CallState::Approved);
    let g = env.once_grant(500, run, approved.call_id);
    let change_seq = env.run(run).last_change_seq;
    let head = env.head();
    env.store.audit_log().fail_next_appends(1);
    let got = block_on(env.store.transition_call(
        approved.call_id,
        CallState::Approved,
        env.executing(run, &[g.id], &[g.id]),
        env.now(),
        Emit::audit([executing_event(approved.call_id, ToolClass::Effect)]),
    ));
    assert_same!(got, Err::<(), _>(failure()));
    assert_eq!(env.row(approved.call_id).state, CallState::Approved);
    assert_eq!(env.run(run).last_change_seq, change_seq);
    assert_eq!(env.head(), head);
    // The once grant is still usable: the marker commits with it now.
    let marked = block_on(env.store.transition_call(
        approved.call_id,
        CallState::Approved,
        env.executing(run, &[g.id], &[g.id]),
        env.now(),
        Emit::audit([executing_event(approved.call_id, ToolClass::Effect)]),
    ))
    .unwrap();
    assert_eq!(marked.state, CallState::Executing);

    // transition_call: a result that taints the run
    let tainting = CallTransition::Done {
        result: Some(json!({"content": []})),
        artifact: None,
        result_trust: TrustLevel::Untrusted,
        is_error: false,
        taint_added: TaintSet::WEB,
        execution_ms: 1,
        receipt: true,
    };
    env.store.audit_log().fail_next_appends(1);
    let got = env.try_step(approved.call_id, CallState::Executing, tainting.clone());
    assert_same!(got, Err::<(), _>(failure()));
    assert_eq!(env.run(run).taint, TaintSet::EMPTY);
    assert_eq!(env.row(approved.call_id).state, CallState::Executing);

    // repair_orphan_executing on a terminal run
    env.edit_run(run, |r| r.status = crate::store::RunStatus::Failed);
    let head = env.head();
    env.store.audit_log().fail_next_appends(1);
    let got = block_on(env.store.repair_orphan_executing(
        run,
        &[approved.call_id],
        env.now(),
        Emit::audit([indeterminate_event(approved.call_id)]),
    ));
    assert_same!(got, Err::<(), _>(failure()));
    assert_eq!(env.row(approved.call_id).state, CallState::Executing);
    assert_eq!(env.head(), head);
    let report = block_on(env.store.repair_orphan_executing(
        run,
        &[approved.call_id],
        env.now(),
        Emit::audit([indeterminate_event(approved.call_id)]),
    ))
    .unwrap();
    assert_eq!(report.repaired[0].state, CallState::Indeterminate);
    assert_eq!(env.head(), head + 1);
}
