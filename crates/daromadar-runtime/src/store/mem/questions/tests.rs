//! Tests of the question methods (spec 13 Tests: the questions group; spec 12 §8.1). `cancel_closes_open_question`
//! needs `request_cancel` and runs in the contract macro.

use daromadar_types::{TaintSet, TrustLevel};
use serde_json::json;

use crate::ledger::CallState;
use crate::store::mem::turns::seeds::{
    RUN, START, Seeded, assert_same, attempt_in, call_id, call_in, constraint, daemon, edit_run,
    events, live_run, message_id, new_question, note_id, owner, owner2, put_call, put_run,
    put_turn, question_answered, question_asked, question_expired, run_id, seeded, tool_call_done,
    turn_id, ws, ws2,
};
use crate::store::{
    AnswerOutcome, AnswerQuestion, AttemptState, CallRecord, DecidedVia, Emit, ExecutingFrom,
    MemControlStore, MessageKind, MessageRole, NewQuestion, NotificationKind, NotificationRecord,
    NotificationTrust, PauseReason, QuestionInsert, QuestionSettlement, ReadState, ResponseState,
    RunStatus, Severity, StoreError, TurnRecord,
};

/// What a refused write must leave unchanged: every row of the tables these methods write, and the chain.
async fn snapshot(store: &MemControlStore) -> (String, Vec<String>) {
    let rows = {
        let st = store.state();
        format!(
            "{:?}",
            (
                &st.turns,
                &st.calls,
                &st.runs,
                &st.messages,
                &st.notifications
            )
        )
    };
    (
        rows,
        crate::store::mem::turns::seeds::events(store, ws()).await,
    )
}

/// Attempt `n` of turn `turn_no` of run [`RUN`] in `state`, with an `executing` in-turn `ask_user` call `n + 10`.
fn asking(store: &MemControlStore, n: u128, turn_no: u32, state: AttemptState) -> TurnRecord {
    let t = put_turn(
        store,
        attempt_in(run_id(RUN), turn_id(n), turn_no, 1, state),
    );
    put_call(store, call_in(call_id(n + 10), &t, CallState::Executing));
    t
}

/// The question of attempt `n`'s call (id `n + 20`).
fn question(n: u128) -> NewQuestion {
    new_question(n + 20, run_id(RUN), turn_id(n), call_id(n + 10))
}

/// The `Emit` of `record_question` for attempt `n`.
fn asked(n: u128) -> Emit {
    Emit::audit([
        question_asked(note_id(n + 20), call_id(n + 10), turn_id(n)),
        tool_call_done(call_id(n + 10)),
    ])
}

/// Records the question of attempt `n` and returns it.
async fn ask(store: &MemControlStore, n: u128) -> NotificationRecord {
    match store.record_question(question(n), asked(n)).await.unwrap() {
        QuestionInsert::Created(q) => q,
        other => panic!("{other:?}"),
    }
}

/// The owner's answer to question `id`.
fn answer(id: u128, msg: u128) -> AnswerQuestion {
    AnswerQuestion {
        workspace: ws(),
        question: note_id(id),
        actor: owner(),
        via: DecidedVia::Cli,
        message_id: message_id(msg),
        content: json!({"text": "blue"}),
        content_digest: [8; 32],
        now: START + 20,
    }
}

fn call_of(store: &MemControlStore, n: u128) -> CallRecord {
    store.state().calls[&call_id(n)].clone()
}

#[tokio::test]
async fn record_question_ends_call() {
    let Seeded { store, .. } = seeded();
    let t = asking(&store, 70, 1, AttemptState::Running);
    // A failed append writes none of it.
    let before = snapshot(&store).await;
    store.audit_log().fail_next_appends(1);
    assert!(
        store
            .record_question(question(70), asked(70))
            .await
            .is_err()
    );
    assert_eq!(snapshot(&store).await, before);

    let q = ask(&store, 70).await;
    assert_eq!(
        (q.notification_id, q.workspace_id, q.recipient_actor_id),
        (note_id(90), ws(), owner())
    );
    assert_eq!(
        (q.kind, q.severity, q.run_id),
        (
            NotificationKind::Question,
            Severity::ActionRequired,
            Some(run_id(RUN))
        )
    );
    assert_eq!(
        (q.title.as_str(), q.body.as_str()),
        ("Which colour?", "Blue or green?")
    );
    assert_eq!(q.options, ["blue", "green"]);
    assert_eq!(
        (q.source_call_id, q.read_state),
        (Some(call_id(80)), ReadState::Unread)
    );
    assert_eq!(
        (q.response_state, q.response_message_seq),
        (Some(ResponseState::Open), None)
    );
    assert_eq!(
        (q.deadline_ms, q.created_at_ms),
        (Some(START + 1_000), START + 10)
    );
    assert_eq!(q.r#ref, json!({}));
    let (stored, message, run, turn, call) = {
        let st = store.state();
        (
            st.notifications[&note_id(90)].clone(),
            st.messages[&(run_id(RUN), 1)].clone(),
            st.runs[&run_id(RUN)].clone(),
            st.turns[&turn_id(70)].clone(),
            st.calls[&call_id(80)].clone(),
        )
    };
    assert_eq!(stored, q);
    assert_eq!(
        (message.kind, message.role),
        (MessageKind::Question, MessageRole::Assistant)
    );
    assert_eq!(
        (message.call_id, message.turn_id, message.turn_no),
        (Some(call_id(80)), Some(turn_id(70)), Some(1))
    );
    assert_eq!(
        (message.message_id, message.content.clone()),
        (message_id(1090), json!({"text": "Blue or green?"}))
    );
    assert_eq!(message.provider_id, Some(t.provider_id.clone()));
    assert_eq!(run.last_message_seq, 1);
    assert_eq!(
        (turn.state, turn.pause_reason),
        (AttemptState::Paused, Some(PauseReason::UserQuestion))
    );
    assert_eq!((call.state, call.is_error), (CallState::Done, Some(false)));
    assert_eq!(call.result, Some(question(70).result));
    assert_eq!(
        (call.result_trust, call.finished_at_ms),
        (Some(TrustLevel::TrustedTool), Some(START + 10))
    );
    assert_eq!(
        (call.execution_ms, call.taint_added),
        (Some(50), TaintSet::EMPTY)
    );
    assert!(
        !call.receipt_required,
        "an in-turn ask_user owes no receipt"
    );
    assert_eq!(
        (turn.change_seq, call.change_seq, run.last_change_seq),
        (1, 2, 2)
    );
    assert_eq!(
        events(&store, ws()).await,
        ["question.asked", "tool_call.done"]
    );

    // A replay returns the question and writes nothing.
    let after = snapshot(&store).await;
    let replay = store
        .record_question(question(70), asked(70))
        .await
        .unwrap();
    assert_eq!(replay, QuestionInsert::Existing(q));
    assert_eq!(snapshot(&store).await, after);

    // A call that is not executing, an unknown call, another run's call, an unknown run.
    let t2 = put_turn(
        &store,
        attempt_in(run_id(RUN), turn_id(71), 2, 1, AttemptState::Running),
    );
    put_call(&store, call_in(call_id(81), &t2, CallState::Requested));
    put_run(&store, live_run(run_id(51)));
    let foreign = put_turn(
        &store,
        attempt_in(run_id(51), turn_id(72), 1, 1, AttemptState::Running),
    );
    put_call(&store, call_in(call_id(82), &foreign, CallState::Executing));
    let cases: Vec<(&str, NewQuestion, Result<(), StoreError>)> = vec![
        (
            "requested",
            question(71),
            Err(StoreError::stale("call", &["executing"], "requested")),
        ),
        (
            "unknown call",
            new_question(91, run_id(RUN), turn_id(71), call_id(99)),
            Err(StoreError::NotFound { entity: "call" }),
        ),
        (
            "another run's call",
            new_question(91, run_id(RUN), turn_id(72), call_id(82)),
            Err(StoreError::NotFound { entity: "call" }),
        ),
        (
            "unknown run",
            new_question(91, run_id(99), turn_id(71), call_id(81)),
            Err(StoreError::NotFound { entity: "run" }),
        ),
    ];
    let before = snapshot(&store).await;
    for (what, q, want) in cases {
        assert_same!(
            store.record_question(q, Emit::none()).await.map(|_| ()),
            want,
            "{what}"
        );
    }
    assert_eq!(snapshot(&store).await, before);
}

#[tokio::test]
async fn record_question_closed_on_terminal_run() {
    for status in [
        RunStatus::Completed,
        RunStatus::Failed,
        RunStatus::Cancelled,
    ] {
        let Seeded { store, .. } = seeded();
        asking(&store, 70, 1, AttemptState::Running);
        edit_run(&store, run_id(RUN), |r| {
            r.status = status;
            r.finished_at_ms = Some(START);
        });
        let before = snapshot(&store).await;
        let closed = store.record_question(question(70), asked(70)).await;
        assert_same!(
            closed.map(|_| ()),
            Err::<(), _>(StoreError::Closed),
            "{status}"
        );
        assert_eq!(snapshot(&store).await, before, "{status}");
    }

    // Spec 13 §13's order: the turn's question and the call's state are checked before the run's status.
    let Seeded { store, .. } = seeded();
    let t = asking(&store, 70, 1, AttemptState::Running);
    let first = ask(&store, 70).await;
    put_call(&store, call_in(call_id(83), &t, CallState::Executing));
    let t2 = asking(&store, 72, 2, AttemptState::Running);
    put_call(&store, call_in(call_id(82), &t2, CallState::Requested));
    edit_run(&store, run_id(RUN), |r| {
        r.status = RunStatus::Failed;
        r.finished_at_ms = Some(START);
    });
    let before = snapshot(&store).await;
    let second = new_question(93, run_id(RUN), turn_id(70), call_id(83));
    assert_eq!(
        store.record_question(second, Emit::none()).await.unwrap(),
        QuestionInsert::TurnHasQuestion(first.notification_id)
    );
    assert_same!(
        store
            .record_question(question(72), Emit::none())
            .await
            .map(|_| ()),
        Err::<(), _>(StoreError::stale("call", &["executing"], "requested"))
    );
    assert_eq!(snapshot(&store).await, before);
}

#[tokio::test]
async fn one_question_per_turn() {
    let Seeded { store, .. } = seeded();
    let t = asking(&store, 70, 1, AttemptState::Running);
    put_call(&store, call_in(call_id(81), &t, CallState::Executing));
    // A second attempt of the same turn shares its one question.
    let t2 = put_turn(
        &store,
        attempt_in(run_id(RUN), turn_id(71), 1, 2, AttemptState::Running),
    );
    put_call(&store, call_in(call_id(83), &t2, CallState::Executing));
    let first = new_question(90, run_id(RUN), turn_id(70), call_id(80));
    let second = new_question(91, run_id(RUN), turn_id(70), call_id(81));
    let (a, b) = tokio::join!(
        store.record_question(first, Emit::none()),
        store.record_question(second.clone(), Emit::none()),
    );
    assert!(matches!(a.unwrap(), QuestionInsert::Created(_)));
    assert_eq!(b.unwrap(), QuestionInsert::TurnHasQuestion(note_id(90)));
    let before = snapshot(&store).await;
    for (q, what) in [
        (second, "same attempt"),
        (
            new_question(92, run_id(RUN), turn_id(71), call_id(83)),
            "another attempt of the turn",
        ),
    ] {
        let got = store.record_question(q, asked(70)).await.unwrap();
        assert_eq!(got, QuestionInsert::TurnHasQuestion(note_id(90)), "{what}");
    }
    assert_eq!(
        snapshot(&store).await,
        before,
        "nothing written for the losers"
    );
    assert_eq!(call_of(&store, 81).state, CallState::Executing);
    // Another turn is free.
    asking(&store, 72, 2, AttemptState::Running);
    assert!(matches!(
        store
            .record_question(question(72), Emit::none())
            .await
            .unwrap(),
        QuestionInsert::Created(_)
    ));
    assert_eq!(store.state().notifications.len(), 2);
}

#[tokio::test]
async fn post_turn_question_leaves_turn_unchanged() {
    let Seeded { store, .. } = seeded();
    let t = put_turn(
        &store,
        attempt_in(run_id(RUN), turn_id(70), 1, 1, AttemptState::Finished),
    );
    let mut call = call_in(call_id(80), &t, CallState::Executing);
    call.executing_from = Some(ExecutingFrom::Approved);
    put_call(&store, call);
    let q = ask(&store, 70).await;
    assert_eq!(store.state().turns[&turn_id(70)], t, "no turns write");
    let done = call_of(&store, 80);
    assert_eq!(done.state, CallState::Done);
    assert!(
        done.receipt_required,
        "the receipt is owed (spec 12 §11.5 (b))"
    );
    assert_eq!(store.state().messages.len(), 1);
    assert_eq!(
        store.question_of_turn(run_id(RUN), 1).await.unwrap(),
        Some(q)
    );
    assert_eq!(store.question_of_turn(run_id(RUN), 2).await.unwrap(), None);
    // An in-turn call whose attempt was already paused keeps its first reason.
    let paused = asking(&store, 71, 2, AttemptState::Paused);
    ask(&store, 71).await;
    let row = store.state().turns[&turn_id(71)].clone();
    assert_eq!(
        (row.pause_reason, row.change_seq),
        (Some(PauseReason::Approval), paused.change_seq)
    );
}

#[tokio::test]
async fn record_question_pauses_and_labels_trust() {
    let Seeded { store, clock } = seeded();
    clock.set_ms(START + 500);
    let taint = TaintSet::WEB | TaintSet::HTTP;
    edit_run(&store, run_id(RUN), |r| {
        r.taint = taint;
        r.tainted_at_ms = Some(START);
    });
    asking(&store, 70, 1, AttemptState::Starting);
    let q = ask(&store, 70).await;
    assert_eq!(
        (q.trust, q.source_taint),
        (NotificationTrust::Untrusted, taint)
    );
    assert_eq!(
        q.deadline_ms,
        Some(START + 500 + 1_000),
        "the deadline is the store clock plus the ttl"
    );
    let message = store.state().messages[&(run_id(RUN), 1)].clone();
    assert_eq!(
        (message.trust, message.taint),
        (TrustLevel::Untrusted, taint)
    );
    assert_eq!(
        store.state().turns[&turn_id(70)].state,
        AttemptState::Paused
    );
    // A clean run: the daemon label; no ttl: no deadline.
    put_run(&store, live_run(run_id(51)));
    let t = put_turn(
        &store,
        attempt_in(run_id(51), turn_id(71), 1, 1, AttemptState::Running),
    );
    put_call(&store, call_in(call_id(81), &t, CallState::Executing));
    let clean = NewQuestion {
        ttl_ms: None,
        ..new_question(91, run_id(51), turn_id(71), call_id(81))
    };
    let QuestionInsert::Created(q) = store.record_question(clean, Emit::none()).await.unwrap()
    else {
        panic!("created");
    };
    assert_eq!(
        (q.trust, q.source_taint, q.deadline_ms),
        (NotificationTrust::Daemon, TaintSet::EMPTY, None)
    );
    assert_eq!(
        store.state().messages[&(run_id(51), 1)].trust,
        TrustLevel::Daemon
    );
}

#[tokio::test]
async fn record_question_checks_its_rows() {
    let Seeded { store, .. } = seeded();
    asking(&store, 70, 1, AttemptState::Running);
    let existing = ask(&store, 70).await;
    asking(&store, 71, 2, AttemptState::Running);
    {
        // A message id already used by another run's row.
        let mut st = store.state();
        let mut taken = crate::store::fixtures::message(run_id(51), 1);
        taken.message_id = message_id(7);
        st.messages.insert((run_id(51), 1), taken);
    }
    let with = |edit: fn(&mut NewQuestion)| {
        let mut q = question(71);
        edit(&mut q);
        q
    };
    let cases: Vec<(&str, NewQuestion, Result<(), StoreError>)> = vec![
        (
            "empty title",
            with(|q| q.title = String::new()),
            constraint("notifications_title_check"),
        ),
        (
            "long title",
            with(|q| q.title = "t".repeat(301)),
            constraint("notifications_title_check"),
        ),
        (
            "long text",
            with(|q| q.text = "t".repeat(20_001)),
            constraint("notifications_body_check"),
        ),
        (
            "taken question id",
            NewQuestion {
                id: existing.notification_id,
                ..question(71)
            },
            Err(StoreError::AlreadyExists {
                entity: "notifications",
            }),
        ),
        (
            "content not an object",
            with(|q| q.content = json!("x")),
            constraint("messages_content_check"),
        ),
        (
            "taken message id",
            with(|q| q.message_id = message_id(7)),
            Err(StoreError::AlreadyExists { entity: "messages" }),
        ),
    ];
    let before = snapshot(&store).await;
    for (what, q, want) in cases {
        assert_same!(
            store.record_question(q, asked(71)).await.map(|_| ()),
            want,
            "{what}"
        );
    }
    assert_eq!(snapshot(&store).await, before);
    let edge = NewQuestion {
        title: "é".repeat(300),
        text: "b".repeat(20_000),
        ..question(71)
    };
    assert!(matches!(
        store.record_question(edge, Emit::none()).await.unwrap(),
        QuestionInsert::Created(_)
    ));
}

#[tokio::test]
async fn answer_question_once() {
    let Seeded { store, .. } = seeded();
    asking(&store, 70, 1, AttemptState::Running);
    ask(&store, 70).await;
    let answered_event =
        Emit::audit([question_answered(note_id(90), call_id(80), message_id(500))]);
    // Only the workspace's enabled owner answers; another workspace does not see the question.
    for (actor, what) in [
        (daemon(), "daemon actor"),
        (owner2(), "owner of another workspace"),
    ] {
        let got = store
            .answer_question(
                AnswerQuestion {
                    actor,
                    ..answer(90, 500)
                },
                answered_event.clone(),
            )
            .await;
        assert_same!(
            got,
            Err::<(), _>(StoreError::Forbidden {
                reason: "not the owner"
            }),
            "{what}"
        );
    }
    let foreign = store
        .answer_question(
            AnswerQuestion {
                workspace: ws2(),
                actor: owner2(),
                ..answer(90, 500)
            },
            Emit::none(),
        )
        .await;
    assert_same!(
        foreign,
        Err::<(), _>(StoreError::NotFound {
            entity: "notification"
        })
    );
    assert_same!(
        store.answer_question(answer(99, 500), Emit::none()).await,
        Err::<(), _>(StoreError::NotFound {
            entity: "notification"
        })
    );
    let before = snapshot(&store).await;
    let bad_content = AnswerQuestion {
        content: json!([]),
        ..answer(90, 500)
    };
    assert_same!(
        store.answer_question(bad_content, Emit::none()).await,
        constraint::<()>("messages_content_check")
    );
    let taken = AnswerQuestion {
        message_id: message_id(1090),
        ..answer(90, 500)
    };
    assert_same!(
        store.answer_question(taken, Emit::none()).await,
        Err::<(), _>(StoreError::AlreadyExists { entity: "messages" })
    );
    assert_eq!(snapshot(&store).await, before);

    let got = store
        .answer_question(answer(90, 500), answered_event)
        .await
        .unwrap();
    let AnswerOutcome::Answered { message } = got.clone() else {
        panic!("{got:?}")
    };
    assert_eq!(
        (message.run_id, message.seq, message.message_id),
        (run_id(RUN), 2, message_id(500))
    );
    let (row, q, last_seq) = {
        let st = store.state();
        (
            st.messages[&(run_id(RUN), 2)].clone(),
            st.notifications[&note_id(90)].clone(),
            st.runs[&run_id(RUN)].last_message_seq,
        )
    };
    assert_eq!(
        (row.kind, row.role, row.trust, row.taint),
        (
            MessageKind::Answer,
            MessageRole::Owner,
            TrustLevel::Owner,
            TaintSet::EMPTY
        )
    );
    assert_eq!(
        (row.call_id, row.content.clone(), row.created_at_ms),
        (Some(call_id(80)), json!({"text": "blue"}), START + 20)
    );
    assert_eq!(
        (q.response_state, q.response_message_seq),
        (Some(ResponseState::Answered), Some(2))
    );
    assert_eq!(
        (q.responded_by_actor_id, q.responded_at_ms),
        (Some(owner()), Some(START + 20))
    );
    assert_eq!(last_seq, 2);
    assert_eq!(
        events(&store, ws()).await,
        ["question.asked", "tool_call.done", "question.answered"]
    );
    // A second answer gets the first one and writes nothing.
    let after = snapshot(&store).await;
    let again = store
        .answer_question(answer(90, 501), Emit::none())
        .await
        .unwrap();
    assert_eq!(again, AnswerOutcome::AlreadyAnswered { message });
    assert_eq!(snapshot(&store).await, after);
}

#[tokio::test]
async fn answer_after_deadline_closed() {
    let Seeded { store, clock } = seeded();
    asking(&store, 70, 1, AttemptState::Running);
    let q = ask(&store, 70).await;
    let deadline = q.deadline_ms.unwrap();
    let open = store.state().notifications[&note_id(90)].clone();
    clock.set_ms(deadline);
    let before = snapshot(&store).await;
    let closed = store
        .answer_question(answer(90, 500), Emit::none())
        .await
        .unwrap();
    assert_eq!(
        closed,
        AnswerOutcome::Closed {
            state: "expired".into()
        }
    );
    assert_eq!(snapshot(&store).await, before);
    assert_eq!(
        store.state().notifications[&note_id(90)],
        open,
        "the expiry itself is settle_question's"
    );
    store
        .settle_question(
            note_id(90),
            QuestionSettlement::Expired,
            deadline,
            Emit::none(),
        )
        .await
        .unwrap();
    clock.set_ms(deadline - 1);
    let settled = store
        .answer_question(answer(90, 500), Emit::none())
        .await
        .unwrap();
    assert_eq!(
        settled,
        AnswerOutcome::Closed {
            state: "expired".into()
        }
    );
}

#[tokio::test]
async fn answer_on_terminal_run_closed() {
    let Seeded { store, .. } = seeded();
    asking(&store, 70, 1, AttemptState::Running);
    ask(&store, 70).await;
    edit_run(&store, run_id(RUN), |r| {
        r.status = RunStatus::Failed;
        r.finished_at_ms = Some(START);
    });
    let before = snapshot(&store).await;
    let answered = Emit::audit([question_answered(note_id(90), call_id(80), message_id(500))]);
    let closed = store
        .answer_question(answer(90, 500), answered)
        .await
        .unwrap();
    assert_eq!(
        closed,
        AnswerOutcome::Closed {
            state: "failed".into()
        }
    );
    assert_eq!(snapshot(&store).await, before);
    // A cancelled question is closed with its own state.
    store
        .settle_question(
            note_id(90),
            QuestionSettlement::Cancelled,
            START + 1,
            Emit::none(),
        )
        .await
        .unwrap();
    let closed = store
        .answer_question(answer(90, 500), Emit::none())
        .await
        .unwrap();
    assert_eq!(
        closed,
        AnswerOutcome::Closed {
            state: "cancelled".into()
        }
    );
}

#[tokio::test]
async fn answer_question_refuses_broken_rows() {
    let Seeded { store, .. } = seeded();
    asking(&store, 70, 1, AttemptState::Running);
    ask(&store, 70).await;
    let edit = |f: fn(&mut NotificationRecord)| {
        f(store.state().notifications.get_mut(&note_id(90)).unwrap())
    };
    // A question whose source call is gone (a referential SET NULL) cannot take an answer row.
    edit(|q| q.source_call_id = None);
    assert_same!(
        store.answer_question(answer(90, 500), Emit::none()).await,
        constraint::<()>("messages_check3")
    );
    // A question row without a response state, or answered without its message, is refused.
    edit(|q| q.response_state = None);
    assert_same!(
        store.answer_question(answer(90, 500), Emit::none()).await,
        Err::<(), _>(StoreError::NotFound {
            entity: "notification"
        })
    );
    edit(|q| {
        q.response_state = Some(ResponseState::Answered);
        q.response_message_seq = Some(9);
    });
    assert_same!(
        store.answer_question(answer(90, 500), Emit::none()).await,
        Err::<(), _>(StoreError::NotFound { entity: "message" })
    );
}

#[tokio::test]
async fn question_unresolved_promises_listed_until_marked() {
    let Seeded { store, .. } = seeded();
    for (n, turn_no) in [(70, 1), (71, 2), (72, 3), (73, 4)] {
        asking(&store, n, turn_no, AttemptState::Running);
        ask(&store, n).await;
    }
    // 90 answered, 91 expired, 92 open, 93 cancelled, each at its own time.
    let at = |n: i64| START + 100 + n;
    store
        .answer_question(
            AnswerQuestion {
                now: at(3),
                ..answer(90, 500)
            },
            Emit::none(),
        )
        .await
        .unwrap();
    store
        .settle_question(
            note_id(91),
            QuestionSettlement::Expired,
            at(1),
            Emit::none(),
        )
        .await
        .unwrap();
    store
        .settle_question(
            note_id(93),
            QuestionSettlement::Cancelled,
            at(2),
            Emit::none(),
        )
        .await
        .unwrap();
    let ids = |rows: Vec<NotificationRecord>| -> Vec<u128> {
        rows.iter()
            .map(|n| n.notification_id.as_uuid().as_u128())
            .collect()
    };
    assert_eq!(
        ids(store.questions_unresolved_promises(10).await.unwrap()),
        [91, 93, 90]
    );
    assert_eq!(
        ids(store.questions_unresolved_promises(2).await.unwrap()),
        [91, 93]
    );
    store
        .mark_question_promise_resolved(note_id(91), at(5))
        .await
        .unwrap();
    assert_eq!(
        store.state().notifications[&note_id(91)].promise_resolved_at_ms,
        Some(at(5))
    );
    store
        .mark_question_promise_resolved(note_id(91), at(6))
        .await
        .unwrap();
    assert_eq!(
        store.state().notifications[&note_id(91)].promise_resolved_at_ms,
        Some(at(5)),
        "set once"
    );
    assert_eq!(
        ids(store.questions_unresolved_promises(10).await.unwrap()),
        [93, 90]
    );
    assert_same!(
        store
            .mark_question_promise_resolved(note_id(92), at(7))
            .await,
        constraint::<()>("notifications_check8")
    );
    assert_same!(
        store
            .mark_question_promise_resolved(note_id(99), at(7))
            .await,
        Err::<(), _>(StoreError::NotFound {
            entity: "notification"
        })
    );
    // open_questions lists the open ones of a workspace, oldest first.
    asking(&store, 74, 5, AttemptState::Running);
    let mut later = question(74);
    later.now = START + 5;
    store.record_question(later, Emit::none()).await.unwrap();
    assert_eq!(ids(store.open_questions(ws()).await.unwrap()), [94, 92]);
    assert!(store.open_questions(ws2()).await.unwrap().is_empty());
}

#[tokio::test]
async fn settle_question_emits_once() {
    let Seeded { store, .. } = seeded();
    asking(&store, 70, 1, AttemptState::Running);
    let q = ask(&store, 70).await;
    let deadline = q.deadline_ms.unwrap();
    let expired = Emit::audit([question_expired(note_id(90), call_id(80), deadline)]);
    let row = store
        .settle_question(
            note_id(90),
            QuestionSettlement::Expired,
            deadline,
            expired.clone(),
        )
        .await
        .unwrap();
    assert_eq!(
        (row.response_state, row.responded_at_ms),
        (Some(ResponseState::Expired), Some(deadline))
    );
    assert_eq!(store.state().notifications[&note_id(90)], row);
    let replay = store
        .settle_question(
            note_id(90),
            QuestionSettlement::Expired,
            deadline + 5,
            expired,
        )
        .await
        .unwrap();
    assert_eq!(replay, row);
    assert_eq!(
        events(&store, ws()).await,
        ["question.asked", "tool_call.done", "question.expired"]
    );
    assert_same!(
        store
            .settle_question(
                note_id(90),
                QuestionSettlement::Cancelled,
                deadline,
                Emit::none()
            )
            .await,
        Err::<(), _>(StoreError::stale("question", &["open"], "expired"))
    );
    // An answered question is final; an open one can be cancelled.
    asking(&store, 71, 2, AttemptState::Running);
    ask(&store, 71).await;
    store
        .answer_question(answer(91, 500), Emit::none())
        .await
        .unwrap();
    assert_same!(
        store
            .settle_question(
                note_id(91),
                QuestionSettlement::Expired,
                START,
                Emit::none()
            )
            .await,
        Err::<(), _>(StoreError::stale("question", &["open"], "answered"))
    );
    asking(&store, 72, 3, AttemptState::Running);
    ask(&store, 72).await;
    let cancelled = store
        .settle_question(
            note_id(92),
            QuestionSettlement::Cancelled,
            START + 7,
            Emit::none(),
        )
        .await
        .unwrap();
    assert_eq!(
        (cancelled.response_state, cancelled.responded_at_ms),
        (Some(ResponseState::Cancelled), Some(START + 7))
    );
    assert_same!(
        store
            .settle_question(
                note_id(99),
                QuestionSettlement::Expired,
                START,
                Emit::none()
            )
            .await,
        Err::<(), _>(StoreError::NotFound {
            entity: "notification"
        })
    );
    // A row without a response state is no open question.
    store
        .state()
        .notifications
        .get_mut(&note_id(92))
        .unwrap()
        .response_state = None;
    assert_same!(
        store
            .settle_question(
                note_id(92),
                QuestionSettlement::Expired,
                START,
                Emit::none()
            )
            .await,
        Err::<(), _>(StoreError::stale("question", &["open"], "none"))
    );
}
