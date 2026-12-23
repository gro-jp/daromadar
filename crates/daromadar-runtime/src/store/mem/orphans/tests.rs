//! The orphan cases of spec 13 Tests on `MemControlStore` (spec 12 §10.3).

use daromadar_otel::outbox::{AnalyticsTable, OutboxRecord};
use daromadar_types::{NotificationId, TaintSet, ToolClass};
use serde_json::json;

use crate::ledger::{CallFailKind, CallState};
use crate::store::enums::{
    AttemptState, ExecutingFrom, NotificationKind, NotificationTrust, Severity,
};
use crate::store::inputs::NewNotification;
use crate::store::mem::ledger::support::*;
use crate::store::{AbandonReport, Emit, RunStatus};

/// A `tool_calls` outbox row of `call` (spec 08 §14.3: its `entity_id` is the call id).
fn tool_call_row(n: u128, call: daromadar_types::CallId) -> OutboxRecord {
    OutboxRecord {
        event_id: uuid::Uuid::from_u128(n),
        workspace_id: Some(ws()),
        target: AnalyticsTable::ToolCalls,
        entity_id: call.as_uuid(),
        row: json!({"call_id": call.to_string()}),
    }
}

fn indeterminate_notice(
    n: u128,
    call: daromadar_types::CallId,
    run: crate::store::RunId,
) -> NewNotification {
    NewNotification {
        notification_id: NotificationId::from_uuid(uuid::Uuid::from_u128(n)),
        workspace_id: ws(),
        recipient_actor_id: owner(),
        run_id: Some(run),
        kind: NotificationKind::CallIndeterminate,
        severity: Severity::ActionRequired,
        trust: NotificationTrust::Daemon,
        source_taint: TaintSet::EMPTY,
        title: "Outcome unknown".into(),
        body: String::new(),
        r#ref: json!({"call_id": call.to_string()}),
        source_call_id: None,
        now: 1,
    }
}

#[test]
fn orphan_executing_calls_lists_qualifying_rows_only() {
    let env = Env::new();
    // A terminal run: its executing rows are orphans, whatever admitted them.
    let done_run = env.add_run(50);
    let t0 = env.add_turn(done_run, 60, 1, 1);
    let terminal_a = env.call_in(71, done_run, t0, ToolClass::Effect, CallState::Executing);
    let terminal_b = env.call_in(70, done_run, t0, ToolClass::Read, CallState::Approved);
    env.edit_turn(t0, |t| t.mcp_token_revoked_at_ms = Some(1));
    env.step(
        terminal_b.call_id,
        CallState::Approved,
        env.executing(done_run, &[], &[]),
    );
    env.edit_run(done_run, |r| r.status = RunStatus::Cancelled);
    // A live run: in-turn rows of a finished and an abandoned attempt are orphans; a row of an open attempt and an
    // `exec:{id}` row (even of an ended attempt) are not.
    let live = env.add_run(51);
    // Each attempt is the run's newest while its calls are admitted.
    let finished = env.add_turn(live, 61, 1, 1);
    let f = env.call_in(
        80,
        live,
        finished,
        ToolClass::IdempotentWrite,
        CallState::Executing,
    );
    let abandoned = env.add_turn(live, 62, 2, 1);
    let a = env.call_in(81, live, abandoned, ToolClass::Read, CallState::Executing);
    let open = env.add_turn(live, 63, 3, 1);
    let o = env.call_in(82, live, open, ToolClass::Effect, CallState::Executing);
    let exec = env.call_in(83, live, finished, ToolClass::Effect, CallState::Approved);
    env.step(
        exec.call_id,
        CallState::Approved,
        env.executing(live, &[], &[]),
    );
    assert_eq!(
        env.row(exec.call_id).executing_from,
        Some(ExecutingFrom::Approved)
    );
    for (turn, state) in [
        (finished, AttemptState::Finished),
        (abandoned, AttemptState::Abandoned),
    ] {
        env.edit_turn(turn, |t| {
            t.state = state;
            t.ended_at_ms = Some(1);
            t.mcp_token_revoked_at_ms = Some(1);
        });
    }
    let listed = block_on(env.store.orphan_executing_calls(100)).unwrap();
    let mut want = vec![
        (done_run, terminal_a.call_id),
        (done_run, terminal_b.call_id),
        (live, f.call_id),
        (live, a.call_id),
    ];
    want.sort();
    let got: Vec<_> = listed.iter().map(|c| (c.run_id, c.call_id)).collect();
    assert_eq!(got, want, "ordered by (run_id, call_id)");
    assert_eq!(
        block_on(env.store.orphan_executing_calls(1)).unwrap().len(),
        1
    );
    // Listed rows of the live run are repaired; the open attempt's row and the exec row are refused.
    for not_orphan in [o.call_id, exec.call_id] {
        let got = block_on(env.store.repair_orphan_executing(
            live,
            &[f.call_id, not_orphan],
            env.now(),
            Emit::none(),
        ));
        assert!(is_stale(&got, "orphan_call"), "{got:?}");
        assert_eq!(
            env.row(f.call_id).state,
            CallState::Executing,
            "nothing written"
        );
    }
    // A listed row of another run does not qualify for this one.
    let got = block_on(env.store.repair_orphan_executing(
        live,
        &[terminal_a.call_id],
        env.now(),
        Emit::none(),
    ));
    assert!(is_stale(&got, "orphan_call"));
    let report = block_on(env.store.repair_orphan_executing(
        live,
        &[f.call_id, a.call_id],
        env.now(),
        Emit::none(),
    ))
    .unwrap();
    assert_eq!(report.repaired.len(), 2);
    assert_eq!(env.row(o.call_id).state, CallState::Executing);
    assert_eq!(env.row(exec.call_id).state, CallState::Executing);
}

#[test]
fn repair_orphan_executing_listed_ids_only() {
    let env = Env::new();
    let run = env.add_run(50);
    let turn = env.add_turn(run, 60, 1, 1);
    let effect = env.call_in(70, run, turn, ToolClass::Effect, CallState::Executing);
    let write = env.call_in(
        71,
        run,
        turn,
        ToolClass::IdempotentWrite,
        CallState::Executing,
    );
    let read = env.call_in(72, run, turn, ToolClass::Read, CallState::Executing);
    let unlisted = env.call_in(73, run, turn, ToolClass::Effect, CallState::Executing);
    let finished = env.call_in(74, run, turn, ToolClass::Read, CallState::Executing);
    env.step(finished.call_id, CallState::Executing, done(true));
    env.edit_run(run, |r| r.status = RunStatus::Failed);
    let ids = [
        effect.call_id,
        write.call_id,
        read.call_id,
        finished.call_id,
        effect.call_id,
    ];
    let emit = Emit {
        audit: vec![
            indeterminate_event(effect.call_id),
            failed_event(
                write.call_id,
                daromadar_audit::payloads::CallFailKind::InterruptedIdempotent,
            ),
            failed_event(
                read.call_id,
                daromadar_audit::payloads::CallFailKind::Interrupted,
            ),
            failed_event(
                finished.call_id,
                daromadar_audit::payloads::CallFailKind::Interrupted,
            ),
        ],
        outbox: vec![
            tool_call_row(95, read.call_id),
            tool_call_row(96, finished.call_id),
        ],
        notifications: vec![
            indeterminate_notice(90, effect.call_id, run),
            indeterminate_notice(91, finished.call_id, run),
        ],
    };
    let head = env.head();
    let change = env.run(run).last_change_seq;
    let report = block_on(
        env.store
            .repair_orphan_executing(run, &ids, env.now(), emit.clone()),
    )
    .unwrap();
    let got: Vec<_> = report
        .repaired
        .iter()
        .map(|c| (c.call_id, c.state, c.fail_kind))
        .collect();
    assert_eq!(
        got,
        [
            (effect.call_id, CallState::Indeterminate, None),
            (
                write.call_id,
                CallState::Failed,
                Some(CallFailKind::InterruptedIdempotent)
            ),
            (
                read.call_id,
                CallState::Failed,
                Some(CallFailKind::Interrupted)
            ),
        ]
    );
    for row in &report.repaired {
        assert!(row.receipt_required, "a repaired row owes a receipt");
        assert_eq!(row.finished_at_ms, Some(env.now()));
        assert_eq!(env.row(row.call_id), *row);
    }
    assert_eq!(
        env.run(run).last_change_seq,
        change + 3,
        "one change_seq per repaired row"
    );
    assert_eq!(
        env.row(unlisted.call_id).state,
        CallState::Executing,
        "unlisted rows untouched"
    );
    assert_eq!(
        env.row(finished.call_id).state,
        CallState::Done,
        "a settled listed id is skipped"
    );
    // The Emit entries of the skipped id were not applied: three events, one notification.
    assert_eq!(
        env.types_from(head + 1),
        [
            "tool_call.indeterminate",
            "tool_call.failed",
            "tool_call.failed"
        ]
    );
    let notices: Vec<_> = env
        .store
        .state()
        .notifications
        .values()
        .map(|n| n.notification_id)
        .collect();
    assert_eq!(
        notices,
        [NotificationId::from_uuid(uuid::Uuid::from_u128(90))]
    );
    let rows: Vec<_> = env
        .store
        .state()
        .outbox
        .iter()
        .map(|o| o.event_id)
        .collect();
    assert_eq!(rows, [uuid::Uuid::from_u128(95)], "one outbox row");
    // Idempotent: the same ids again write nothing and report nothing.
    let head = env.head();
    let again = block_on(
        env.store
            .repair_orphan_executing(run, &ids, env.now(), emit),
    )
    .unwrap();
    assert_eq!(again, AbandonReport::default());
    assert_eq!(env.head(), head);
    assert_eq!(env.store.state().notifications.len(), 1);
    assert_eq!(env.store.state().outbox.len(), 1);
    assert!(
        block_on(env.store.orphan_executing_calls(10))
            .unwrap()
            .iter()
            .all(|c| c.call_id == unlisted.call_id)
    );
}
