//! Tests of the `TurnStore` methods (spec 13 Tests: the turns group, and the `end_turn` parts of the receipt
//! cases). The cases that need another group's methods (`abandon_turn`, `park_call_for_approval`, `insert_call`,
//! `put_turn_input`, `owed_receipts`, `rows_changed_since`) are completed in the contract macro.

use std::collections::BTreeSet;

use daromadar_audit::payloads::TurnEnd;
use daromadar_otel::outbox::{AnalyticsTable, OutboxRecord};
use daromadar_providers::{AuthMode, StopFacts, UsageSnapshot, VendorSessionRef};
use daromadar_types::usage::{RawUsage, Usage, UsageField, UsageSource};
use daromadar_types::{CallId, ProviderId, TaintSet, TriggerOrigin};
use serde_json::json;

use super::seeds::{
    RUN, START, Seeded, assert_same, attempt_in, call_id, call_in, constraint, edit_run, end_with,
    events, live_run, new_attempt, new_question, owner, put_call, put_run, put_turn, run_id,
    seeded, turn_finished, turn_id, turn_started, ws,
};
use crate::ledger::{CallFailKind, CallState};
use crate::store::{
    AttemptEnd, AttemptOutcome, AttemptState, CallRecord, Emit, MemControlStore, PauseReason,
    QuestionInsert, RunStatus, StoreError, TurnRecord,
};

/// The stored attempt.
fn turn_of(store: &MemControlStore, n: u128) -> TurnRecord {
    store.state().turns[&turn_id(n)].clone()
}

/// The stored call.
fn call_of(store: &MemControlStore, n: u128) -> CallRecord {
    store.state().calls[&call_id(n)].clone()
}

/// What a refused write must leave unchanged: every attempt, call and run row, and the chain of workspace 1.
async fn snapshot(store: &MemControlStore) -> (String, Vec<String>) {
    let rows = {
        let st = store.state();
        format!("{:?}", (&st.turns, &st.calls, &st.runs))
    };
    (rows, events(store, ws()).await)
}

/// Starts attempt `n` of turn `turn_no` of run [`RUN`] (state `starting`, token `[n; 32]`).
async fn begin(store: &MemControlStore, n: u128, turn_no: u32) -> TurnRecord {
    let t = new_attempt(run_id(RUN), turn_id(n), turn_no, u8::try_from(n).unwrap());
    store.begin_turn(t, Emit::none()).await.unwrap()
}

/// A completed end whose step result names `tag`.
fn completed(tag: &str) -> AttemptEnd {
    AttemptEnd {
        step_result: Some(json!({"Turn": {"tag": tag}})),
        ..end_with(AttemptOutcome::Completed)
    }
}

/// A vendor session with a usage snapshot.
fn session(id: &str, turn_no: u32) -> VendorSessionRef {
    VendorSessionRef {
        provider: ProviderId::claude(),
        vendor_session_id: id.into(),
        vendor_version: "2.1.332".into(),
        auth_mode: AuthMode::Subscription,
        system_prompt_digest: [1; 32],
        catalog_digest: [2; 32],
        rules_digest: [3; 32],
        skill_digest: None,
        last_turn_id: turn_id(70),
        last_turn_no: turn_no,
        last_used_at_ms: START,
        ended_cleanly: true,
        usage_snapshot: Some(UsageSnapshot {
            provider: ProviderId::claude(),
            vendor_session_id: id.into(),
            raw: RawUsage {
                input: Some(5),
                cost_usd_micros: Some(7),
                ..RawUsage::default()
            },
        }),
    }
}

#[tokio::test]
async fn attempt_numbering() {
    let Seeded { store, clock } = seeded();
    clock.set_ms(START + 1_000);
    let first = store
        .begin_turn(
            new_attempt(run_id(RUN), turn_id(60), 1, 1),
            Emit::audit([turn_started(turn_id(60), 1, 1)]),
        )
        .await
        .unwrap();
    assert_eq!(
        (first.turn_no, first.attempt, first.state),
        (1, 1, AttemptState::Starting)
    );
    assert_eq!(first.mcp_token_hash, Some([1; 32]));
    // The expiry is the store clock plus the ttl, never the caller's `now`.
    assert_eq!(first.mcp_token_expires_at_ms, Some(START + 1_000 + 60_000));
    assert_eq!(first.started_at_ms, START + 1);
    assert_eq!((first.change_seq, first.last_call_seq), (1, 0));
    assert_eq!(first.usage_source, UsageSource::Unavailable);
    assert_eq!(store.turn(turn_id(60)).await.unwrap(), first);
    let run = store.state().runs[&run_id(RUN)].clone();
    assert_eq!(run.current_provider_id, Some(ProviderId::claude()));
    assert_eq!(run.last_change_seq, 1);

    for (n, want) in [(61, 2), (62, 3)] {
        assert_eq!(begin(&store, n, 1).await.attempt, want);
    }
    let mut api = new_attempt(run_id(RUN), turn_id(63), 2, 0);
    api.provider = ProviderId::api("local").unwrap();
    api.mcp_token_hash = None;
    let api = store.begin_turn(api, Emit::none()).await.unwrap();
    assert_eq!((api.turn_no, api.attempt), (2, 1));
    assert_eq!(
        (api.mcp_token_hash, api.mcp_token_expires_at_ms),
        (None, None)
    );
    let run = store.state().runs[&run_id(RUN)].clone();
    assert_eq!(
        run.current_provider_id,
        Some(ProviderId::api("local").unwrap())
    );
    let listed: Vec<(u32, u32)> = store
        .list_attempts(run_id(RUN), 1)
        .await
        .unwrap()
        .iter()
        .map(|t| (t.turn_no, t.attempt))
        .collect();
    assert_eq!(listed, [(1, 1), (1, 2), (1, 3)]);
    let all: Vec<u128> = store
        .list_turns(run_id(RUN))
        .await
        .unwrap()
        .iter()
        .map(|t| t.turn_id.as_uuid().as_u128())
        .collect();
    assert_eq!(all, [60, 61, 62, 63]);
    assert!(store.list_turns(run_id(99)).await.unwrap().is_empty());
    assert_eq!(events(&store, ws()).await, ["turn.started"]);

    // A taken attempt id or token hash is refused whole.
    let before = snapshot(&store).await;
    for (what, t) in [
        ("same turn id", new_attempt(run_id(RUN), turn_id(60), 4, 99)),
        ("same token", new_attempt(run_id(RUN), turn_id(64), 4, 1)),
    ] {
        let refused = store
            .begin_turn(t, Emit::audit([turn_started(turn_id(64), 4, 1)]))
            .await;
        assert_same!(
            refused,
            Err::<(), _>(StoreError::AlreadyExists { entity: "turns" }),
            "{what}"
        );
    }
    assert_eq!(snapshot(&store).await, before);
    assert_same!(
        store
            .begin_turn(new_attempt(run_id(99), turn_id(65), 1, 98), Emit::none())
            .await,
        Err::<(), _>(StoreError::NotFound { entity: "run" })
    );
    assert_same!(
        store.turn(turn_id(99)).await,
        Err::<(), _>(StoreError::NotFound { entity: "turn" })
    );
}

#[tokio::test]
async fn begin_turn_closed_for_cancelled_or_terminal_run_and_checked() {
    let Seeded { store, .. } = seeded();
    let mut cancel_requested = live_run(run_id(51));
    cancel_requested.cancel_requested_at_ms = Some(START);
    put_run(&store, cancel_requested);
    for (n, status) in [
        (52, RunStatus::Completed),
        (53, RunStatus::Failed),
        (54, RunStatus::Cancelled),
    ] {
        let mut run = live_run(run_id(n));
        run.status = status;
        run.finished_at_ms = Some(START);
        put_run(&store, run);
    }
    let before = snapshot(&store).await;
    for n in 51..=54 {
        let t = new_attempt(run_id(n), turn_id(60 + n), 1, u8::try_from(n).unwrap());
        let refused = store
            .begin_turn(t, Emit::audit([turn_started(turn_id(60 + n), 1, 1)]))
            .await;
        assert_same!(refused, Err::<(), _>(StoreError::Closed), "run {n}");
    }
    let mut no_turn = new_attempt(run_id(RUN), turn_id(60), 1, 1);
    no_turn.turn_no = 0;
    assert_same!(
        store.begin_turn(no_turn, Emit::none()).await,
        constraint::<()>("turns_turn_no_check")
    );
    let mut long_model = new_attempt(run_id(RUN), turn_id(60), 1, 1);
    long_model.model = Some("m".repeat(129));
    assert_same!(
        store.begin_turn(long_model, Emit::none()).await,
        constraint::<()>("turns_model_check")
    );
    assert_eq!(snapshot(&store).await, before);
    let mut edge = new_attempt(run_id(RUN), turn_id(60), 1, 1);
    edge.model = Some("é".repeat(128));
    assert!(store.begin_turn(edge, Emit::none()).await.is_ok());
}

/// One step of [`turn_state_table_exhaustive`]: on a fresh store whose attempt 70 is in `from`, runs `method` and
/// returns the attempt's state after it (`None` when the method refused), the seeded row and the stored row.
async fn after(from: AttemptState, method: &str) -> (Option<AttemptState>, TurnRecord, TurnRecord) {
    let Seeded { store, .. } = seeded();
    let seed = put_turn(&store, attempt_in(run_id(RUN), turn_id(70), 1, 1, from));
    let result = match method {
        "mark_turn_running" => store
            .mark_turn_running(turn_id(70), Some(4242), START + 5)
            .await
            .map(|_| ()),
        "set_turn_paused" => store
            .set_turn_paused(
                turn_id(70),
                PauseReason::VaultSealed,
                START + 5,
                Emit::none(),
            )
            .await
            .map(|_| ()),
        _ => store
            .end_turn(turn_id(70), completed("table"), Emit::none())
            .await
            .map(|_| ()),
    };
    let stored = turn_of(&store, 70);
    (result.ok().map(|()| stored.state), seed, stored)
}

#[tokio::test]
async fn turn_state_table_exhaustive() {
    use AttemptState::*;
    let methods = ["mark_turn_running", "set_turn_paused", "end_turn"];
    let expected = [
        (Starting, [Some(Running), Some(Paused), Some(Finished)]),
        (Running, [Some(Running), Some(Paused), Some(Finished)]),
        (Paused, [Some(Paused), Some(Paused), Some(Finished)]),
        (Finished, [Some(Finished), None, Some(Finished)]),
        (Abandoned, [Some(Abandoned), None, None]),
    ];
    let mut observed = BTreeSet::new();
    for (from, wants) in expected {
        for (method, want) in methods.into_iter().zip(wants) {
            let (got, seed, stored) = after(from, method).await;
            assert_eq!(got, want, "{from} {method}");
            if got.is_none() || matches!(from, Finished | Abandoned) {
                assert_eq!(
                    stored, seed,
                    "{from} {method}: an ended or refused attempt is unchanged"
                );
            }
            if let Some(to) = got.filter(|to| *to != from) {
                assert!(AttemptState::can_transition(from, to), "{from} -> {to}");
                observed.insert((from, to));
            }
        }
    }
    // Every edge of spec 13 §7.2 into a state these methods write is taken; the edges into `abandoned` are
    // `abandon_turn`'s.
    let table: BTreeSet<(AttemptState, AttemptState)> = AttemptState::ALL
        .iter()
        .flat_map(|&a| AttemptState::ALL.iter().map(move |&b| (a, b)))
        .filter(|&(a, b)| AttemptState::can_transition(a, b) && b != Abandoned)
        .collect();
    assert_eq!(observed, table);
}

#[tokio::test]
async fn token_lookup_live_states() {
    let Seeded { store, clock } = seeded();
    let states = [
        (71, AttemptState::Starting, true),
        (72, AttemptState::Running, true),
        (73, AttemptState::Paused, true),
        (74, AttemptState::Finished, false),
        (75, AttemptState::Abandoned, false),
    ];
    let with_token = |n: u8, turn_no, state| {
        let mut row = attempt_in(run_id(RUN), turn_id(n.into()), turn_no, 1, state);
        row.mcp_token_hash = Some([n; 32]);
        row.mcp_token_expires_at_ms = Some(START + 10);
        row
    };
    for (n, state, _) in states {
        put_turn(&store, with_token(n, 1, state));
    }
    let mut revoked = with_token(76, 2, AttemptState::Running);
    revoked.mcp_token_revoked_at_ms = Some(START);
    put_turn(&store, revoked);
    let mut expired = with_token(77, 3, AttemptState::Running);
    expired.mcp_token_expires_at_ms = Some(START);
    put_turn(&store, expired);
    for (n, state, live) in states {
        let hit = store.turn_by_mcp_token(&[n; 32]).await.unwrap();
        assert_eq!(
            hit.map(|a| (a.turn_id, a.state)),
            live.then_some((turn_id(n.into()), state)),
            "{state}"
        );
    }
    for n in [76u8, 77, 99] {
        assert_eq!(
            store.turn_by_mcp_token(&[n; 32]).await.unwrap(),
            None,
            "{n}"
        );
    }
    // The store clock decides: the token stops working when db_now reaches its expiry.
    clock.set_ms(START + 9);
    assert!(store.turn_by_mcp_token(&[71; 32]).await.unwrap().is_some());
    clock.set_ms(START + 10);
    assert!(store.turn_by_mcp_token(&[71; 32]).await.unwrap().is_none());
}

#[tokio::test]
async fn token_lookup_returns_actor_and_provider() {
    let Seeded { store, .. } = seeded();
    let mut run = live_run(run_id(51));
    run.trigger_origin = TriggerOrigin::Api;
    run.taint = TaintSet::HTTP;
    run.tainted_at_ms = Some(START);
    put_run(&store, run);
    let mut t = new_attempt(run_id(51), turn_id(70), 3, 7);
    t.provider = ProviderId::codex();
    let row = store.begin_turn(t, Emit::none()).await.unwrap();
    let auth = store.turn_by_mcp_token(&[7; 32]).await.unwrap().unwrap();
    assert_eq!((auth.workspace_id, auth.actor_id), (ws(), owner()));
    assert_eq!(
        (auth.run_id, auth.turn_id, auth.turn_no, auth.attempt),
        (run_id(51), turn_id(70), 3, 1)
    );
    assert_eq!(auth.provider, ProviderId::codex());
    assert_eq!((auth.state, auth.skill_id), (AttemptState::Starting, None));
    assert_eq!(auth.expires_at_ms, row.mcp_token_expires_at_ms.unwrap());
    assert_eq!(auth.trigger_origin, TriggerOrigin::Api);
    assert_eq!(
        (auth.run_status, auth.run_taint),
        (RunStatus::Running, TaintSet::HTTP)
    );
    let b = auth.binding();
    assert_eq!(
        (b.workspace_id, b.actor_id, b.run_id, b.turn_id),
        (ws(), owner(), run_id(51), turn_id(70))
    );
    assert_eq!(
        (b.turn_no, b.attempt, b.provider),
        (3, 1, ProviderId::codex())
    );
}

#[tokio::test]
async fn pause_first_wins() {
    let Seeded { store, .. } = seeded();
    begin(&store, 70, 1).await;
    let approval = Emit::audit([turn_started(turn_id(70), 1, 1)]);
    let question = Emit::audit([turn_started(turn_id(70), 1, 2)]);
    let (a, b) = tokio::join!(
        store.set_turn_paused(turn_id(70), PauseReason::Approval, START + 5, approval),
        store.set_turn_paused(turn_id(70), PauseReason::UserQuestion, START + 6, question),
    );
    assert_eq!(
        (a.unwrap(), b.unwrap()),
        (PauseReason::Approval, PauseReason::Approval)
    );
    let row = turn_of(&store, 70);
    assert_eq!(
        (row.state, row.pause_reason, row.paused_at_ms),
        (
            AttemptState::Paused,
            Some(PauseReason::Approval),
            Some(START + 5)
        )
    );
    assert_eq!(row.change_seq, 2, "one write after begin_turn");
    assert_eq!(
        events(&store, ws()).await.len(),
        1,
        "the losing pause applies no Emit"
    );
    let late = store
        .set_turn_paused(
            turn_id(70),
            PauseReason::VaultSealed,
            START + 7,
            Emit::none(),
        )
        .await;
    assert_same!(late, Ok::<_, StoreError>(PauseReason::Approval));
    assert_eq!(turn_of(&store, 70), row);
    // An ended attempt keeps the reason it has; without one a pause is refused.
    put_turn(
        &store,
        attempt_in(run_id(RUN), turn_id(71), 2, 1, AttemptState::Abandoned),
    );
    assert_same!(
        store
            .set_turn_paused(turn_id(71), PauseReason::Approval, START, Emit::none())
            .await,
        Err::<(), _>(StoreError::stale(
            "turn",
            &["starting", "running", "paused"],
            "abandoned"
        ))
    );
    let mut paused_then_ended = attempt_in(run_id(RUN), turn_id(72), 3, 1, AttemptState::Finished);
    paused_then_ended.pause_reason = Some(PauseReason::UserQuestion);
    paused_then_ended.paused_at_ms = Some(3);
    put_turn(&store, paused_then_ended);
    assert_same!(
        store
            .set_turn_paused(turn_id(72), PauseReason::Approval, START, Emit::none())
            .await,
        Ok::<_, StoreError>(PauseReason::UserQuestion)
    );
    assert_same!(
        store
            .set_turn_paused(turn_id(99), PauseReason::Approval, START, Emit::none())
            .await,
        Err::<(), _>(StoreError::NotFound { entity: "turn" })
    );
}

#[tokio::test]
async fn pause_from_starting() {
    let Seeded { store, .. } = seeded();
    // set_turn_paused on a starting attempt.
    begin(&store, 70, 1).await;
    let reason = store
        .set_turn_paused(
            turn_id(70),
            PauseReason::VaultSealed,
            START + 5,
            Emit::none(),
        )
        .await;
    assert_same!(reason, Ok::<_, StoreError>(PauseReason::VaultSealed));
    let row = turn_of(&store, 70);
    assert_eq!(
        (row.state, row.paused_at_ms),
        (AttemptState::Paused, Some(START + 5))
    );
    // record_question of a call of a starting attempt pauses it too (park_call_for_approval: approvals group).
    let t = begin(&store, 71, 2).await;
    put_call(&store, call_in(call_id(80), &t, CallState::Executing));
    let q = new_question(90, run_id(RUN), turn_id(71), call_id(80));
    let created = store.record_question(q, Emit::none()).await.unwrap();
    assert!(matches!(created, QuestionInsert::Created(_)));
    let row = turn_of(&store, 71);
    assert_eq!(
        (row.state, row.pause_reason, row.paused_at_ms),
        (
            AttemptState::Paused,
            Some(PauseReason::UserQuestion),
            Some(START + 10)
        )
    );
}

#[tokio::test]
async fn mark_running_after_pause_keeps_paused() {
    let Seeded { store, .. } = seeded();
    begin(&store, 70, 1).await;
    store
        .set_turn_paused(turn_id(70), PauseReason::Approval, START + 5, Emit::none())
        .await
        .unwrap();
    let paused = turn_of(&store, 70);
    let row = store
        .mark_turn_running(turn_id(70), Some(4242), START + 6)
        .await
        .unwrap();
    assert_eq!(
        (row.state, row.pause_reason),
        (AttemptState::Paused, Some(PauseReason::Approval))
    );
    assert_eq!(
        (row.provider_pid, row.running_at_ms),
        (Some(4242), Some(START + 6))
    );
    assert_eq!(row.change_seq, paused.change_seq + 1);
    assert_eq!(turn_of(&store, 70), row);
    // starting → running.
    begin(&store, 71, 2).await;
    let running = store
        .mark_turn_running(turn_id(71), None, START + 7)
        .await
        .unwrap();
    assert_eq!(
        (running.state, running.provider_pid, running.running_at_ms),
        (AttemptState::Running, None, Some(START + 7))
    );
    // On running, finished and abandoned attempts: the record, and nothing written.
    put_turn(
        &store,
        attempt_in(run_id(RUN), turn_id(72), 3, 1, AttemptState::Finished),
    );
    put_turn(
        &store,
        attempt_in(run_id(RUN), turn_id(73), 4, 1, AttemptState::Abandoned),
    );
    let seq = store.state().runs[&run_id(RUN)].last_change_seq;
    for n in [71, 72, 73] {
        let before = turn_of(&store, n);
        let got = store
            .mark_turn_running(turn_id(n), Some(9), START + 8)
            .await
            .unwrap();
        assert_eq!((got, turn_of(&store, n)), (before.clone(), before), "{n}");
    }
    assert_eq!(store.state().runs[&run_id(RUN)].last_change_seq, seq);
    begin(&store, 74, 5).await;
    assert_same!(
        store.mark_turn_running(turn_id(74), Some(0), START).await,
        constraint::<()>("turns_provider_pid_check")
    );
    assert_eq!(turn_of(&store, 74).state, AttemptState::Starting);
    assert_same!(
        store.mark_turn_running(turn_id(99), None, START).await,
        Err::<(), _>(StoreError::NotFound { entity: "turn" })
    );
}

#[tokio::test]
async fn end_turn_not_started_from_starting() {
    let Seeded { store, .. } = seeded();
    let prior = serde_json::to_value(session("s-0", 1)).unwrap();
    edit_run(&store, run_id(RUN), |r| {
        r.vendor_session = Some(prior.clone())
    });
    begin(&store, 70, 1).await;
    let mut running = attempt_in(run_id(RUN), turn_id(71), 2, 1, AttemptState::Running);
    running.change_seq = 9;
    put_turn(&store, running);

    // The refusals write nothing.
    let before = snapshot(&store).await;
    let llm_turns = OutboxRecord {
        event_id: uuid::Uuid::from_u128(500),
        workspace_id: Some(ws()),
        target: AnalyticsTable::LlmTurns,
        entity_id: turn_id(70).as_uuid(),
        row: json!({}),
    };
    type Refusal = (&'static str, u128, AttemptEnd, Emit, Result<(), StoreError>);
    let refusals: Vec<Refusal> = vec![
        (
            "from running",
            71,
            AttemptEnd::not_started(START + 3),
            Emit::none(),
            Err(StoreError::stale("turn", &["starting"], "running")),
        ),
        (
            "with a run vendor session",
            70,
            AttemptEnd {
                run_vendor_session: Some(session("s-1", 1)),
                ..AttemptEnd::not_started(START + 3)
            },
            Emit::none(),
            constraint("end_turn_not_started_vendor_session"),
        ),
        (
            "with an llm_turns row",
            70,
            AttemptEnd::not_started(START + 3),
            Emit {
                outbox: vec![llm_turns.clone()],
                ..Emit::none()
            },
            constraint("end_turn_not_started_outbox"),
        ),
    ];
    for (what, n, end, emit, want) in refusals {
        assert_same!(
            store.end_turn(turn_id(n), end, emit).await.map(|_| ()),
            want,
            "{what}"
        );
    }
    assert_eq!(snapshot(&store).await, before);

    let other_outbox = Emit {
        outbox: vec![OutboxRecord {
            target: AnalyticsTable::ToolCalls,
            ..llm_turns
        }],
        ..Emit::audit([turn_finished(turn_id(70), TurnEnd::NotStarted)])
    };
    let row = store
        .end_turn(
            turn_id(70),
            AttemptEnd::not_started(START + 3),
            other_outbox,
        )
        .await
        .unwrap();
    assert_eq!(
        (row.state, row.outcome),
        (AttemptState::Finished, Some(AttemptOutcome::NotStarted))
    );
    assert_eq!(row.usage_source, UsageSource::Unavailable);
    assert_eq!(
        (row.input_tokens, row.output_tokens, row.usage_raw.clone()),
        (None, None, None)
    );
    assert_eq!(
        (row.step_result.clone(), row.end_kind.clone()),
        (None, None)
    );
    assert_eq!(
        (row.ended_at_ms, row.mcp_token_revoked_at_ms),
        (Some(START + 3), Some(START + 3))
    );
    let run = store.state().runs[&run_id(RUN)].clone();
    assert_eq!((run.turns_used, run.usage_incomplete), (0, false));
    assert_eq!(run.vendor_session, Some(prior));
    assert_eq!(
        store.state().outbox.len(),
        1,
        "a row of another table is inserted as given"
    );
    assert_eq!(events(&store, ws()).await, ["turn.finished"]);
}

#[tokio::test]
async fn turns_used_counts_turn_after_abandoned_attempt() {
    let Seeded { store, .. } = seeded();
    put_turn(
        &store,
        attempt_in(run_id(RUN), turn_id(70), 1, 1, AttemptState::Abandoned),
    );
    begin(&store, 71, 1).await;
    let turns_used = |store: &MemControlStore| store.state().runs[&run_id(RUN)].turns_used;
    store
        .end_turn(turn_id(71), completed("a2"), Emit::none())
        .await
        .unwrap();
    assert_eq!(
        turns_used(&store),
        1,
        "the abandoned attempt never counts; attempt 2 does"
    );
    // A replayed end changes nothing and returns the stored record.
    let stored = turn_of(&store, 71);
    let finished = Emit::audit([turn_finished(turn_id(71), TurnEnd::Completed)]);
    let replay = store
        .end_turn(turn_id(71), completed("other"), finished)
        .await
        .unwrap();
    assert_eq!((replay, turns_used(&store)), (stored, 1));
    assert!(events(&store, ws()).await.is_empty());
    // A further attempt of the same turn adds nothing.
    begin(&store, 72, 1).await;
    store
        .end_turn(turn_id(72), completed("a3"), Emit::none())
        .await
        .unwrap();
    assert_eq!(turns_used(&store), 1);
    // not_started and interrupted without a sent prompt never count.
    begin(&store, 73, 2).await;
    store
        .end_turn(
            turn_id(73),
            AttemptEnd::not_started(START + 4),
            Emit::none(),
        )
        .await
        .unwrap();
    begin(&store, 74, 3).await;
    let unsent = AttemptEnd {
        prompt_sent: false,
        ..end_with(AttemptOutcome::Interrupted)
    };
    store
        .end_turn(turn_id(74), unsent, Emit::none())
        .await
        .unwrap();
    assert_eq!(turns_used(&store), 1);
    // A not_started attempt is not a counted one: the next attempt of turn 2 counts.
    begin(&store, 75, 2).await;
    store
        .end_turn(
            turn_id(75),
            end_with(AttemptOutcome::Interrupted),
            Emit::none(),
        )
        .await
        .unwrap();
    assert_eq!(turns_used(&store), 2);
}

#[tokio::test]
async fn end_turn_persists_step_result() {
    let Seeded { store, .. } = seeded();
    begin(&store, 70, 1).await;
    // A missing or malformed step result is refused whole.
    let before = snapshot(&store).await;
    for (what, step, want) in [
        ("missing", None, "turns_check2"),
        (
            "not an object",
            Some(json!(["Turn"])),
            "turns_step_result_check",
        ),
    ] {
        let end = AttemptEnd {
            step_result: step,
            ..end_with(AttemptOutcome::Completed)
        };
        let finished = Emit::audit([turn_finished(turn_id(70), TurnEnd::Completed)]);
        let refused = store.end_turn(turn_id(70), end, finished).await;
        assert_same!(refused, constraint::<()>(want), "{what}");
    }
    assert_eq!(snapshot(&store).await, before);
    let step = json!({"Turn": {"outcome": {"Completed": {"final_text": "done ✓"}}, "attempt": 1, "recovered": false}});
    let end = AttemptEnd {
        step_result: Some(step.clone()),
        ..end_with(AttemptOutcome::Completed)
    };
    let finished = Emit::audit([turn_finished(turn_id(70), TurnEnd::Completed)]);
    let row = store.end_turn(turn_id(70), end, finished).await.unwrap();
    assert_eq!(row.step_result, Some(step.clone()));
    let read_back = store.turn(turn_id(70)).await.unwrap().step_result;
    assert_eq!(
        serde_json::to_string(&read_back).unwrap(),
        serde_json::to_string(&Some(&step)).unwrap()
    );
    // A second end with another value leaves the first in place and writes nothing.
    let again = store
        .end_turn(turn_id(70), completed("second"), Emit::none())
        .await
        .unwrap();
    assert_eq!(again.step_result, Some(step));
    assert_eq!(events(&store, ws()).await, ["turn.finished"]);
}

#[tokio::test]
async fn end_turn_persists_run_vendor_session() {
    let Seeded { store, .. } = seeded();
    begin(&store, 70, 1).await;
    let end = AttemptEnd {
        vendor_session: Some(session("s-own", 1)),
        run_vendor_session: Some(session("s-run", 1)),
        ..completed("v")
    };
    let row = store
        .end_turn(turn_id(70), end, Emit::none())
        .await
        .unwrap();
    assert_eq!(row.vendor_session_id.as_deref(), Some("s-own"));
    let stored = store.state().runs[&run_id(RUN)]
        .vendor_session
        .clone()
        .unwrap();
    assert_eq!(
        serde_json::from_value::<VendorSessionRef>(stored.clone()).unwrap(),
        session("s-run", 1)
    );
    assert_eq!(stored["usage_snapshot"]["raw"]["input"], 5);
    // A not_started end leaves it; a started end without one clears it.
    begin(&store, 71, 2).await;
    store
        .end_turn(
            turn_id(71),
            AttemptEnd::not_started(START + 5),
            Emit::none(),
        )
        .await
        .unwrap();
    assert_eq!(
        store.state().runs[&run_id(RUN)].vendor_session,
        Some(stored)
    );
    begin(&store, 72, 3).await;
    store
        .end_turn(turn_id(72), completed("x"), Emit::none())
        .await
        .unwrap();
    assert_eq!(store.state().runs[&run_id(RUN)].vendor_session, None);
}

#[tokio::test]
async fn stop_facts_sticky() {
    let Seeded { store, .. } = seeded();
    let violation = StopFacts {
        violation: true,
        refusal: false,
    };
    let refusal = StopFacts {
        violation: false,
        refusal: true,
    };
    for (n, first, second) in [(70, violation, refusal), (71, refusal, violation)] {
        put_turn(
            &store,
            attempt_in(run_id(RUN), turn_id(n), 1, 1, AttemptState::Running),
        );
        store
            .revoke_turn_token(turn_id(n), first, START + 1)
            .await
            .unwrap();
        let row = turn_of(&store, n);
        assert_eq!(row.mcp_token_revoked_at_ms, Some(START + 1));
        assert_eq!(
            (row.stop_violation, row.stop_refusal),
            (first.violation, first.refusal)
        );
        store
            .revoke_turn_token(turn_id(n), second, START + 2)
            .await
            .unwrap();
        let row = turn_of(&store, n);
        assert_eq!(
            row.mcp_token_revoked_at_ms,
            Some(START + 1),
            "revocation is final"
        );
        assert!(
            row.stop_violation && row.stop_refusal,
            "both, in either order"
        );
        // A later call with neither flag clears nothing and writes nothing.
        store
            .revoke_turn_token(turn_id(n), StopFacts::default(), START + 3)
            .await
            .unwrap();
        assert_eq!(turn_of(&store, n), row);
    }
    // An ended attempt is unchanged.
    let ended = put_turn(
        &store,
        attempt_in(run_id(RUN), turn_id(72), 2, 1, AttemptState::Finished),
    );
    store
        .revoke_turn_token(turn_id(72), violation, START + 4)
        .await
        .unwrap();
    assert_eq!(turn_of(&store, 72), ended);
    assert_same!(
        store.revoke_turn_token(turn_id(99), violation, START).await,
        Err::<(), _>(StoreError::NotFound { entity: "turn" })
    );
}

#[tokio::test]
async fn revoke_turn_token_without_token() {
    let Seeded { store, .. } = seeded();
    let mut api = new_attempt(run_id(RUN), turn_id(70), 1, 0);
    api.provider = ProviderId::api("local").unwrap();
    api.mcp_token_hash = None;
    let row = store.begin_turn(api, Emit::none()).await.unwrap();
    store
        .revoke_turn_token(turn_id(70), StopFacts::default(), START + 2)
        .await
        .unwrap();
    let revoked = turn_of(&store, 70);
    assert_eq!(
        (revoked.mcp_token_hash, revoked.mcp_token_revoked_at_ms),
        (None, Some(START + 2))
    );
    assert_eq!(revoked.change_seq, row.change_seq + 1);
    store
        .revoke_turn_token(turn_id(70), StopFacts::default(), START + 3)
        .await
        .unwrap();
    assert_eq!(turn_of(&store, 70), revoked, "idempotent");
}

#[tokio::test]
async fn change_seq_per_run() {
    let Seeded { store, .. } = seeded();
    edit_run(&store, run_id(RUN), |r| r.last_change_seq = 10);
    put_run(&store, live_run(run_id(51)));
    let seq = |n| turn_of(&store, n).change_seq;
    begin(&store, 70, 1).await;
    assert_eq!(seq(70), 11);
    let other = store
        .begin_turn(new_attempt(run_id(51), turn_id(80), 1, 80), Emit::none())
        .await
        .unwrap();
    assert_eq!(other.change_seq, 1, "each run has its own sequence");
    store
        .mark_turn_running(turn_id(70), Some(5), START)
        .await
        .unwrap();
    assert_eq!(seq(70), 12);
    store
        .revoke_turn_token(turn_id(70), StopFacts::default(), START)
        .await
        .unwrap();
    assert_eq!(seq(70), 13);
    let t = turn_of(&store, 70);
    let mut done = call_in(call_id(81), &t, CallState::Done);
    done.change_seq = 1;
    put_call(&store, done);
    let end = AttemptEnd {
        delivered: vec![call_id(81)],
        ..completed("seq")
    };
    store
        .end_turn(turn_id(70), end, Emit::none())
        .await
        .unwrap();
    assert_eq!(
        (seq(70), call_of(&store, 81).change_seq),
        (14, 15),
        "the turn first, then its calls"
    );
    assert_eq!(store.state().runs[&run_id(RUN)].last_change_seq, 15);
    assert_eq!(store.state().runs[&run_id(51)].last_change_seq, 1);
}

/// Attempt 2 of turn 3 (running) with a call for each receipt situation: 81 a delivered `done`; 82 a delivered
/// error; 83 a delivered `failed`; 84 a delivered `done` of attempt 1; 85 a `done` that is not listed; 86 a
/// delivered `done` already reported; 87 an `executing` row; 88 a `done` that owes nothing.
fn receipt_store() -> MemControlStore {
    let Seeded { store, .. } = seeded();
    let earlier = put_turn(
        &store,
        attempt_in(run_id(RUN), turn_id(69), 3, 1, AttemptState::Abandoned),
    );
    let t = put_turn(
        &store,
        attempt_in(run_id(RUN), turn_id(70), 3, 2, AttemptState::Running),
    );
    let done = |n| call_in(call_id(n), &t, CallState::Done);
    put_call(&store, done(81));
    put_call(
        &store,
        CallRecord {
            is_error: Some(true),
            ..done(82)
        },
    );
    put_call(
        &store,
        CallRecord {
            state: CallState::Failed,
            fail_kind: Some(CallFailKind::Handler),
            ..done(83)
        },
    );
    put_call(&store, call_in(call_id(84), &earlier, CallState::Done));
    put_call(&store, done(85));
    put_call(
        &store,
        CallRecord {
            receipt_turn_no: Some(4),
            ..done(86)
        },
    );
    put_call(&store, call_in(call_id(87), &t, CallState::Executing));
    put_call(
        &store,
        CallRecord {
            receipt_required: false,
            ..done(88)
        },
    );
    store
}

/// `(call, receipt_required, receipt_turn_no)` of calls 81 to 88.
fn receipts(store: &MemControlStore) -> Vec<(u128, bool, Option<u32>)> {
    (81..=88)
        .map(|n| {
            let c = call_of(store, n);
            (n, c.receipt_required, c.receipt_turn_no)
        })
        .collect()
}

/// Every call of [`receipt_store`] but 85 and 88, and an unknown one.
fn delivered_all() -> Vec<CallId> {
    [81, 82, 83, 84, 86, 87, 99]
        .into_iter()
        .map(call_id)
        .collect()
}

#[tokio::test]
async fn end_turn_clears_only_delivered() {
    let store = receipt_store();
    let end = AttemptEnd {
        delivered: delivered_all(),
        ..completed("d")
    };
    store
        .end_turn(turn_id(70), end, Emit::none())
        .await
        .unwrap();
    assert_eq!(
        receipts(&store),
        [
            (81, false, None),
            (82, true, None),
            (83, true, None),
            (84, true, None),
            (85, true, None),
            (86, true, Some(4)),
            (87, false, None),
            (88, false, None),
        ]
    );
    // Rule (d) clears nothing and makes every call of the turn owe, of every attempt.
    let store = receipt_store();
    let end = AttemptEnd {
        delivered: delivered_all(),
        ..end_with(AttemptOutcome::ProviderError)
    };
    store
        .end_turn(turn_id(70), end, Emit::none())
        .await
        .unwrap();
    let owed: Vec<bool> = receipts(&store).iter().map(|r| r.1).collect();
    assert_eq!(owed, [true; 8]);
}

#[tokio::test]
async fn end_turn_receipts_by_end_kind() {
    let paused = |kind: &str| AttemptEnd {
        delivered: vec![call_id(81)],
        end_kind: Some(kind.into()),
        ..end_with(AttemptOutcome::PausedForApproval)
    };
    for kind in ["interrupted", "quota_exhausted", "provider_error"] {
        let store = receipt_store();
        store
            .end_turn(turn_id(70), paused(kind), Emit::none())
            .await
            .unwrap();
        assert!(receipts(&store).iter().all(|r| r.1), "{kind}: rule (d)");
    }
    let store = receipt_store();
    store
        .end_turn(turn_id(70), paused("completed"), Emit::none())
        .await
        .unwrap();
    // No rule (d): only the delivered call is cleared; the rest keeps what it had.
    assert_eq!(
        receipts(&store),
        [
            (81, false, None),
            (82, true, None),
            (83, true, None),
            (84, true, None),
            (85, true, None),
            (86, true, Some(4)),
            (87, false, None),
            (88, false, None),
        ]
    );
}

#[tokio::test]
async fn failed_turn_reowes_reported_receipts() {
    let failed = [
        AttemptOutcome::QuotaExhausted,
        AttemptOutcome::ProviderError,
        AttemptOutcome::Interrupted,
        AttemptOutcome::NotStarted,
    ];
    for outcome in AttemptOutcome::ALL.iter().copied() {
        let Seeded { store, .. } = seeded();
        let earlier = put_turn(
            &store,
            attempt_in(run_id(RUN), turn_id(69), 1, 1, AttemptState::Finished),
        );
        let reported = |n, turn_no| CallRecord {
            receipt_turn_no: Some(turn_no),
            ..call_in(call_id(n), &earlier, CallState::Done)
        };
        put_call(&store, reported(81, 2));
        put_call(&store, reported(82, 3));
        begin(&store, 70, 2).await;
        let end = if outcome == AttemptOutcome::NotStarted {
            AttemptEnd::not_started(START + 9)
        } else {
            end_with(outcome)
        };
        store
            .end_turn(turn_id(70), end, Emit::none())
            .await
            .unwrap();
        let cleared = failed.contains(&outcome);
        let c81 = call_of(&store, 81);
        assert_eq!(c81.receipt_turn_no, (!cleared).then_some(2), "{outcome}");
        assert!(c81.receipt_required);
        assert_eq!(
            call_of(&store, 82).receipt_turn_no,
            Some(3),
            "{outcome}: another turn's report stays"
        );
    }
}

#[tokio::test]
async fn end_turn_checks_its_input() {
    let Seeded { store, .. } = seeded();
    begin(&store, 70, 1).await;
    put_turn(
        &store,
        attempt_in(run_id(RUN), turn_id(71), 2, 1, AttemptState::Abandoned),
    );
    let before = snapshot(&store).await;
    let count_without_source = Usage {
        cache_read_input_tokens: UsageField::reported(3),
        ..Usage::default()
    };
    let with = |edit: fn(&mut AttemptEnd)| {
        let mut end = completed("c");
        edit(&mut end);
        end
    };
    let cases: Vec<(&str, u128, AttemptEnd, Result<(), StoreError>)> = vec![
        (
            "a count with source unavailable",
            70,
            AttemptEnd {
                usage: count_without_source,
                ..completed("c")
            },
            constraint("turns_check7"),
        ),
        (
            "end kind with a capital",
            70,
            with(|e| e.end_kind = Some("Completed".into())),
            constraint("turns_end_kind_check"),
        ),
        (
            "end kind too long",
            70,
            with(|e| e.end_kind = Some("e".repeat(65))),
            constraint("turns_end_kind_check"),
        ),
        (
            "end kind empty",
            70,
            with(|e| e.end_kind = Some(String::new())),
            constraint("turns_end_kind_check"),
        ),
        (
            "model",
            70,
            with(|e| e.model = Some("m".repeat(129))),
            constraint("turns_model_check"),
        ),
        (
            "outcome detail",
            70,
            with(|e| e.outcome_detail = json!("x")),
            constraint("turns_outcome_detail_check"),
        ),
        (
            "empty vendor session id",
            70,
            with(|e| e.vendor_session = Some(session("", 1))),
            constraint("turns_vendor_session_id_check"),
        ),
        (
            "long vendor session id",
            70,
            with(|e| e.vendor_session = Some(session(&"s".repeat(201), 1))),
            constraint("turns_vendor_session_id_check"),
        ),
        (
            "an abandoned attempt",
            71,
            completed("c"),
            Err(StoreError::IllegalTransition {
                entity: "turn",
                from: "abandoned".into(),
                to: "finished".into(),
            }),
        ),
        (
            "an unknown attempt",
            99,
            completed("c"),
            Err(StoreError::NotFound { entity: "turn" }),
        ),
    ];
    for (what, n, end, want) in cases {
        let finished = Emit::audit([turn_finished(turn_id(70), TurnEnd::Completed)]);
        let got = store.end_turn(turn_id(n), end, finished).await;
        assert_same!(got.map(|_| ()), want, "{what}");
    }
    assert_eq!(snapshot(&store).await, before);
    // The edges pass: 64 characters of end kind, 128 of model, 200 of session id.
    let edge = AttemptEnd {
        end_kind: Some(format!("e{}", "_9".repeat(40)).chars().take(64).collect()),
        model: Some("é".repeat(128)),
        vendor_session: Some(session(&"s".repeat(200), 1)),
        ..completed("edge")
    };
    assert!(
        store
            .end_turn(turn_id(70), edge, Emit::none())
            .await
            .is_ok()
    );
}

#[tokio::test]
async fn end_turn_stores_usage_and_timings() {
    let Seeded { store, .. } = seeded();
    begin(&store, 70, 1).await;
    store
        .revoke_turn_token(turn_id(70), StopFacts::default(), START + 50)
        .await
        .unwrap();
    let usage = Usage {
        input_tokens: UsageField::reported(100),
        cache_read_input_tokens: UsageField::reported(60),
        cache_write_input_tokens: UsageField::derived(10),
        output_tokens: UsageField::reported(20),
        reasoning_output_tokens: UsageField::reported(4),
        raw: json!({"usage": {"input_tokens": 30}}),
        ..Usage::default()
    };
    let end = AttemptEnd {
        usage,
        model: Some("claude-opus".into()),
        compacted: true,
        exit_code: Some(143),
        outcome_detail: json!({"cached_cap_exceeded": true}),
        ..completed("u")
    };
    let finished = Emit::audit([turn_finished(turn_id(70), TurnEnd::Completed)]);
    let row = store.end_turn(turn_id(70), end, finished).await.unwrap();
    assert_eq!(
        (
            row.input_tokens,
            row.cache_read_input_tokens,
            row.cache_write_input_tokens,
            row.output_tokens,
            row.reasoning_output_tokens
        ),
        (Some(100), Some(60), Some(10), Some(20), Some(4))
    );
    assert_eq!(row.usage_source, UsageSource::Derived);
    let sources = &row.usage_field_sources;
    assert_eq!(
        (
            &sources["input_tokens"],
            &sources["cache_write_input_tokens"],
            &sources["context_window"]
        ),
        (&json!("reported"), &json!("derived"), &json!("unavailable"))
    );
    assert_eq!(sources.as_object().unwrap().len(), 8);
    assert_eq!(row.usage_raw, Some(json!({"usage": {"input_tokens": 30}})));
    assert_eq!(
        (row.model.as_deref(), row.compacted, row.exit_code),
        (Some("claude-opus"), true, Some(143))
    );
    assert_eq!(
        (row.ttft_ms, row.latency_ms, row.cost_estimate_usd_micros),
        (Some(30), Some(900), Some(42))
    );
    assert_eq!(row.outcome_detail, json!({"cached_cap_exceeded": true}));
    assert_eq!(row.end_kind.as_deref(), Some("completed"));
    assert_eq!(
        (row.ended_at_ms, row.mcp_token_revoked_at_ms),
        (Some(START + 100), Some(START + 50)),
        "the first revocation stays"
    );
    let run = store.state().runs[&run_id(RUN)].clone();
    assert_eq!((run.turns_used, run.usage_incomplete), (1, false));
    // Unavailable usage marks the run incomplete; a model the end does not name stays the attempt's.
    begin(&store, 71, 2).await;
    let end = AttemptEnd {
        usage: Usage::default(),
        ..completed("n")
    };
    let row = store
        .end_turn(turn_id(71), end, Emit::none())
        .await
        .unwrap();
    assert_eq!(
        (row.usage_source, row.usage_raw.clone()),
        (UsageSource::Unavailable, None)
    );
    assert_eq!(row.model.as_deref(), Some("claude-sonnet"));
    assert!(store.state().runs[&run_id(RUN)].usage_incomplete);
    assert_eq!(events(&store, ws()).await, ["turn.finished"]);
}

#[tokio::test]
async fn a_failed_append_writes_nothing() {
    let Seeded { store, .. } = seeded();
    begin(&store, 70, 1).await;
    let before = snapshot(&store).await;
    let storage = || {
        Err::<(), _>(StoreError::Backend {
            sqlstate: "XX000".into(),
        })
    };
    store.audit_log().fail_next_appends(1);
    let started = Emit::audit([turn_started(turn_id(71), 1, 2)]);
    let refused = store
        .begin_turn(new_attempt(run_id(RUN), turn_id(71), 1, 71), started)
        .await;
    assert_same!(refused.map(|_| ()), storage());
    store.audit_log().fail_next_appends(1);
    let paused = Emit::audit([turn_started(turn_id(70), 1, 1)]);
    let refused = store
        .set_turn_paused(turn_id(70), PauseReason::Approval, START, paused)
        .await;
    assert_same!(refused.map(|_| ()), storage());
    store.audit_log().fail_next_appends(1);
    let finished = Emit::audit([turn_finished(turn_id(70), TurnEnd::Completed)]);
    let refused = store.end_turn(turn_id(70), completed("f"), finished).await;
    assert_same!(refused.map(|_| ()), storage());
    assert_eq!(snapshot(&store).await, before);
}
