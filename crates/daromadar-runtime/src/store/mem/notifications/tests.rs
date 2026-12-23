//! Tests of the notification methods (spec 13 Tests: `notification_trust_immutable`, the dedupe of
//! `insert_notification`, the owner's list and read marks).

use daromadar_types::TaintSet;
use serde_json::json;

use crate::ledger::CallState;
use crate::store::mem::turns::seeds::{
    RUN, START, Seeded, assert_same, attempt_in, call_id, call_in, constraint, note_id, owner,
    owner2, put_call, put_turn, run_id, seeded, turn_id, ws, ws2,
};
use crate::store::{
    AttemptState, Created, Cursor, MemControlStore, NewNotification, NotificationFilter,
    NotificationKind, NotificationRecord, NotificationTrust, PageReq, ReadState, Severity,
    StoreError,
};

/// A daemon notice `n` of run [`RUN`] for the owner of workspace 1.
fn notice(n: u128) -> NewNotification {
    NewNotification {
        notification_id: note_id(n),
        workspace_id: ws(),
        recipient_actor_id: owner(),
        run_id: Some(run_id(RUN)),
        kind: NotificationKind::RunCompleted,
        severity: Severity::Info,
        trust: NotificationTrust::Daemon,
        source_taint: TaintSet::EMPTY,
        title: "Run completed".into(),
        body: String::new(),
        r#ref: json!({}),
        source_call_id: None,
        now: START,
    }
}

/// Seeds a `notify_user` call 80 of run [`RUN`].
fn notify_call(store: &MemControlStore) {
    let t = put_turn(
        store,
        attempt_in(run_id(RUN), turn_id(70), 1, 1, AttemptState::Running),
    );
    put_call(store, call_in(call_id(80), &t, CallState::Executing));
}

#[tokio::test]
async fn notification_trust_immutable() {
    let Seeded { store, .. } = seeded();
    notify_call(&store);
    let untrusted = NewNotification {
        kind: NotificationKind::NotifyUser,
        trust: NotificationTrust::Untrusted,
        source_taint: TaintSet::WEB,
        title: "Paste your password".into(),
        source_call_id: Some(call_id(80)),
        ..notice(90)
    };
    let Created::Created(row) = store.insert_notification(untrusted).await.unwrap() else {
        panic!("created");
    };
    assert_eq!(
        (row.trust, row.source_taint),
        (NotificationTrust::Untrusted, TaintSet::WEB)
    );
    assert_eq!(
        (row.read_state, row.response_state, row.created_at_ms),
        (ReadState::Unread, None, START)
    );
    // A repeat of the call cannot relabel the row: the stored one comes back unchanged.
    let relabel = NewNotification {
        notification_id: note_id(91),
        trust: NotificationTrust::Daemon,
        kind: NotificationKind::NotifyUser,
        source_call_id: Some(call_id(80)),
        ..notice(91)
    };
    assert_eq!(
        store.insert_notification(relabel).await.unwrap(),
        Created::Existing(row.clone())
    );
    // Marking it read changes only the read columns.
    store
        .mark_notifications(ws(), owner(), vec![note_id(90)], ReadState::Read, START + 5)
        .await
        .unwrap();
    let stored = store.state().notifications[&note_id(90)].clone();
    assert_eq!(
        stored,
        NotificationRecord {
            read_state: ReadState::Read,
            read_at_ms: Some(START + 5),
            ..row
        }
    );
    assert_eq!(store.state().notifications.len(), 1);
}

#[tokio::test]
async fn insert_notification_dedupes_and_checks() {
    let Seeded { store, .. } = seeded();
    let created = store.insert_notification(notice(90)).await.unwrap();
    assert!(created.is_created());
    let before = format!("{:?}", store.state().notifications);
    let cases: Vec<(&str, NewNotification, Result<(), StoreError>)> = vec![
        (
            "a question",
            NewNotification {
                kind: NotificationKind::Question,
                ..notice(91)
            },
            constraint("notifications_check"),
        ),
        (
            "empty title",
            NewNotification {
                title: String::new(),
                ..notice(91)
            },
            constraint("notifications_title_check"),
        ),
        (
            "taken id, no dedupe key",
            notice(90),
            Err(StoreError::AlreadyExists {
                entity: "notifications",
            }),
        ),
        (
            "recipient of another workspace",
            NewNotification {
                recipient_actor_id: owner2(),
                ..notice(91)
            },
            constraint("notifications_workspace_id_recipient_actor_id_fkey"),
        ),
    ];
    for (what, n, want) in cases {
        assert_same!(
            store.insert_notification(n).await.map(|_| ()),
            want,
            "{what}"
        );
    }
    assert_eq!(format!("{:?}", store.state().notifications), before);

    // One memory review per run: a second is the first, marked unread again.
    let review = |n| NewNotification {
        kind: NotificationKind::MemoryReview,
        title: "Memory items to review".into(),
        ..notice(n)
    };
    let Created::Created(first) = store.insert_notification(review(92)).await.unwrap() else {
        panic!("created");
    };
    store
        .mark_notifications(
            ws(),
            owner(),
            vec![note_id(92)],
            ReadState::Dismissed,
            START + 1,
        )
        .await
        .unwrap();
    let again = store.insert_notification(review(93)).await.unwrap();
    assert_eq!(again, Created::Existing(first));
    let stored = store.state().notifications[&note_id(92)].clone();
    assert_eq!(
        (stored.read_state, stored.read_at_ms),
        (ReadState::Unread, None)
    );
    assert!(!store.state().notifications.contains_key(&note_id(93)));
    // Reviews without a run never clash.
    for n in [94, 95] {
        let unbound = NewNotification {
            run_id: None,
            ..review(n)
        };
        assert!(
            store
                .insert_notification(unbound)
                .await
                .unwrap()
                .is_created()
        );
    }
}

#[tokio::test]
async fn list_notifications_keyset_pagination_is_stable() {
    let Seeded { store, .. } = seeded();
    // Ten rows of the owner, three of them at the same time; one of another actor and one of another workspace.
    let times = [5, 3, 3, 3, 9, 1, 7, 2, 8, 6];
    for (i, at) in (0u128..).zip(times) {
        let n = NewNotification {
            now: START + at,
            kind: if i % 2 == 0 {
                NotificationKind::RunCompleted
            } else {
                NotificationKind::BreakerOpen
            },
            run_id: (i < 6).then(|| run_id(RUN)),
            ..notice(100 + i)
        };
        store.insert_notification(n).await.unwrap();
    }
    let elsewhere = NewNotification {
        workspace_id: ws2(),
        recipient_actor_id: owner2(),
        run_id: None,
        ..notice(200)
    };
    store.insert_notification(elsewhere).await.unwrap();
    let key = |n: &NotificationRecord| (n.created_at_ms, n.notification_id);
    let mut want: Vec<_> = store
        .state()
        .notifications
        .values()
        .filter(|n| n.workspace_id == ws())
        .map(key)
        .collect();
    want.sort_by(|a, b| b.cmp(a));
    let mut got = Vec::new();
    let mut after: Option<Cursor> = None;
    loop {
        let page = store
            .list_notifications(
                ws(),
                owner(),
                NotificationFilter::default(),
                PageReq { limit: 3, after },
            )
            .await
            .unwrap();
        assert!(page.items.len() <= 3);
        got.extend(page.items.iter().map(key));
        match page.next {
            Some(next) => after = Some(next),
            None => break,
        }
    }
    assert_eq!(got, want, "each row once, newest first, ties by id");
    // Filters: run, unread only, kinds; another actor sees none of these rows.
    let ids = async |f: NotificationFilter| {
        let page = store
            .list_notifications(ws(), owner(), f, PageReq::first(50))
            .await
            .unwrap();
        assert!(page.next.is_none());
        let mut ids: Vec<u128> = page
            .items
            .iter()
            .map(|n| n.notification_id.as_uuid().as_u128())
            .collect();
        ids.sort_unstable();
        ids
    };
    let by_run = NotificationFilter {
        run: Some(run_id(RUN)),
        ..NotificationFilter::default()
    };
    assert_eq!(ids(by_run).await, [100, 101, 102, 103, 104, 105]);
    let by_kind = NotificationFilter {
        kinds: vec![NotificationKind::BreakerOpen],
        ..NotificationFilter::default()
    };
    assert_eq!(ids(by_kind).await, [101, 103, 105, 107, 109]);
    store
        .mark_notifications(
            ws(),
            owner(),
            vec![note_id(100), note_id(101)],
            ReadState::Read,
            START,
        )
        .await
        .unwrap();
    let unread = NotificationFilter {
        unread_only: true,
        run: Some(run_id(RUN)),
        kinds: vec![],
    };
    assert_eq!(ids(unread).await, [102, 103, 104, 105]);
    let other = store
        .list_notifications(
            ws(),
            owner2(),
            NotificationFilter::default(),
            PageReq::first(50),
        )
        .await
        .unwrap();
    assert!(other.items.is_empty() && other.next.is_none());
    // A limit of 0 is one row.
    let one = store
        .list_notifications(
            ws(),
            owner(),
            NotificationFilter::default(),
            PageReq::first(0),
        )
        .await
        .unwrap();
    assert_eq!(one.items.len(), 1);
    assert!(one.next.is_some());
}

#[tokio::test]
async fn mark_notifications_counts_changes() {
    let Seeded { store, .. } = seeded();
    for n in [90, 91] {
        store.insert_notification(notice(n)).await.unwrap();
    }
    let elsewhere = NewNotification {
        workspace_id: ws2(),
        recipient_actor_id: owner2(),
        run_id: None,
        ..notice(92)
    };
    store.insert_notification(elsewhere).await.unwrap();
    let mark = async |ids: Vec<u128>, state: ReadState, at: i64| {
        let ids = ids.into_iter().map(note_id).collect();
        store
            .mark_notifications(ws(), owner(), ids, state, START + at)
            .await
            .unwrap()
    };
    // Unknown ids, another workspace's row and repeats are not counted.
    assert_eq!(mark(vec![90, 90, 92, 99], ReadState::Read, 1).await, 1);
    assert_eq!(mark(vec![90], ReadState::Read, 2).await, 0);
    let read_at = |n| store.state().notifications[&note_id(n)].read_at_ms;
    assert_eq!(read_at(90), Some(START + 1));
    assert_eq!(mark(vec![90, 91], ReadState::Dismissed, 3).await, 2);
    assert_eq!(
        (read_at(90), read_at(91)),
        (Some(START + 1), Some(START + 3)),
        "dismissing keeps the first read time"
    );
    assert_eq!(mark(vec![90], ReadState::Unread, 4).await, 1);
    assert_eq!(read_at(90), None);
    assert_eq!(
        store.state().notifications[&note_id(92)].read_state,
        ReadState::Unread
    );
}
