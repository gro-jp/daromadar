//! Tests of the `ArtifactRecordStore` methods (spec 13 §6.3, §12).

use daromadar_audit::NewAuditEvent;
use daromadar_audit::payloads::RunStatusChanged;
use daromadar_types::{ArtifactId, TaintSet};

use crate::ledger::CallState;
use crate::store::mem::turns::seeds::{
    RUN, START, Seeded, assert_same, attempt_in, call_id, call_in, constraint, events, live_run,
    owner, put_call, put_run, put_turn, run_id, seeded, turn_id, ws, ws2,
};
use crate::store::{
    ArtifactRecord, ArtifactSensitivity, AttemptState, Emit, MemControlStore, NewArtifact,
    RunRecord, StoreError,
};

fn artifact_id(n: u128) -> ArtifactId {
    ArtifactId::from_uuid(uuid::Uuid::from_u128(n))
}

/// Artifact `n` of call 80 of run [`RUN`], labelled `receipt`, file `[n; 32]`, created at `START + n`.
fn spill(n: u8) -> NewArtifact {
    NewArtifact {
        artifact_id: artifact_id(n.into()),
        workspace_id: ws(),
        run_id: Some(run_id(RUN)),
        source_call_id: Some(call_id(80)),
        sha256: [n; 32],
        size_bytes: 4_096,
        mime: "text/plain".into(),
        sensitivity: ArtifactSensitivity::Untrusted,
        taint: TaintSet::WEB,
        label: Some("receipt".into()),
        expires_at_ms: None,
        now: START + i64::from(n),
    }
}

/// A store with call 80 of run [`RUN`], and run 51 and its call 81 in workspace 2.
fn store() -> MemControlStore {
    let Seeded { store, .. } = seeded();
    let t = put_turn(
        &store,
        attempt_in(run_id(RUN), turn_id(70), 1, 1, AttemptState::Running),
    );
    put_call(&store, call_in(call_id(80), &t, CallState::Done));
    put_run(
        &store,
        RunRecord {
            workspace_id: ws2(),
            ..live_run(run_id(51))
        },
    );
    let mut t2 = attempt_in(run_id(51), turn_id(71), 1, 1, AttemptState::Running);
    t2.workspace_id = ws2();
    let mut c2 = call_in(call_id(81), &t2, CallState::Done);
    c2.workspace_id = ws2();
    put_turn(&store, t2);
    put_call(&store, c2);
    store
}

fn ids(rows: &[ArtifactRecord]) -> Vec<u128> {
    rows.iter()
        .map(|a| a.artifact_id.as_uuid().as_u128())
        .collect()
}

#[tokio::test]
async fn insert_artifact_derives_path_and_checks() {
    let store = store();
    let spilled = NewAuditEvent {
        event: RunStatusChanged {
            run_id: run_id(RUN),
            from: "running".into(),
            to: "running".into(),
            reason_code: "spilled".into(),
        }
        .into(),
        run_id: Some(run_id(RUN)),
        actor_id: Some(owner()),
    };
    let row = store
        .insert_artifact(spill(0xab), Emit::audit([spilled.clone()]))
        .await
        .unwrap();
    assert_eq!(row.path, format!("ab/{}", "ab".repeat(32)));
    assert_eq!(
        (row.created_at_ms, row.deleted_at_ms, row.size_bytes),
        (START + 0xab, None, 4_096)
    );
    assert_eq!(
        (row.sensitivity, row.taint, row.label.as_deref()),
        (
            ArtifactSensitivity::Untrusted,
            TaintSet::WEB,
            Some("receipt")
        )
    );
    assert_eq!(store.artifact(ws(), artifact_id(0xab)).await.unwrap(), row);
    assert_eq!(events(&store, ws()).await, ["run.status_changed"]);

    let before = format!("{:?}", store.state().artifacts);
    let with = |edit: fn(&mut NewArtifact)| {
        let mut a = spill(1);
        edit(&mut a);
        a
    };
    let cases: Vec<(&str, NewArtifact, Result<(), StoreError>)> = vec![
        (
            "long label",
            with(|a| a.label = Some("l".repeat(301))),
            constraint("artifacts_label_check"),
        ),
        (
            "upper-case mime",
            with(|a| a.mime = "Text/plain".into()),
            constraint("artifacts_mime_check"),
        ),
        (
            "mime without a subtype",
            with(|a| a.mime = "text/".into()),
            constraint("artifacts_mime_check"),
        ),
        (
            "mime without a slash",
            with(|a| a.mime = "text".into()),
            constraint("artifacts_mime_check"),
        ),
        (
            "mime with two slashes",
            with(|a| a.mime = "a/b/c".into()),
            constraint("artifacts_mime_check"),
        ),
        (
            "taken id",
            with(|a| a.artifact_id = artifact_id(0xab)),
            Err(StoreError::AlreadyExists {
                entity: "artifacts",
            }),
        ),
        (
            "unknown workspace",
            with(|a| {
                a.workspace_id = daromadar_types::WorkspaceId::from_uuid(uuid::Uuid::from_u128(6))
            }),
            constraint("artifacts_workspace_id_fkey"),
        ),
        (
            "another workspace's run",
            with(|a| a.run_id = Some(run_id(51))),
            constraint("artifacts_workspace_id_run_id_fkey"),
        ),
        (
            "another workspace's call",
            with(|a| a.source_call_id = Some(call_id(81))),
            constraint("artifacts_workspace_id_source_call_id_fkey"),
        ),
    ];
    for (what, a, want) in cases {
        let got = store
            .insert_artifact(a, Emit::audit([spilled.clone()]))
            .await;
        assert_same!(got.map(|_| ()), want, "{what}");
    }
    store.audit_log().fail_next_appends(1);
    assert!(
        store
            .insert_artifact(spill(1), Emit::audit([spilled]))
            .await
            .is_err()
    );
    assert_eq!(format!("{:?}", store.state().artifacts), before);
    assert_eq!(events(&store, ws()).await.len(), 1);
    // The edges pass: a 300-character label, a mime type with every allowed sign, no run and no call.
    let edge = NewArtifact {
        label: Some("é".repeat(300)),
        mime: "application/vnd.a+b-c.1".into(),
        run_id: None,
        source_call_id: None,
        ..spill(2)
    };
    assert!(store.insert_artifact(edge, Emit::none()).await.is_ok());
}

#[tokio::test]
async fn artifact_reads() {
    let store = store();
    for n in [3, 1, 2] {
        store.insert_artifact(spill(n), Emit::none()).await.unwrap();
    }
    let other_run = NewArtifact {
        run_id: None,
        source_call_id: None,
        ..spill(4)
    };
    store
        .insert_artifact(other_run, Emit::none())
        .await
        .unwrap();
    let foreign = NewArtifact {
        workspace_id: ws2(),
        run_id: Some(run_id(51)),
        source_call_id: Some(call_id(81)),
        ..spill(5)
    };
    store.insert_artifact(foreign, Emit::none()).await.unwrap();

    // Reads are per workspace.
    assert_same!(
        store.artifact(ws2(), artifact_id(1)).await,
        Err::<(), _>(StoreError::NotFound { entity: "artifact" })
    );
    assert_same!(
        store.artifact(ws(), artifact_id(99)).await,
        Err::<(), _>(StoreError::NotFound { entity: "artifact" })
    );
    assert_eq!(
        ids(&store.artifacts_for_run(run_id(RUN)).await.unwrap()),
        [1, 2, 3],
        "oldest first"
    );
    assert!(
        store
            .artifacts_for_run(run_id(99))
            .await
            .unwrap()
            .is_empty()
    );

    // The newest live row of the call and label wins.
    let find = async |label: &str, at: i64| {
        store
            .artifact_for_call(ws(), call_id(80), label, START + at)
            .await
            .unwrap()
            .map(|a| a.artifact_id.as_uuid().as_u128())
    };
    assert_eq!(find("receipt", 0).await, Some(3));
    assert_eq!(find("other", 0).await, None);
    assert_eq!(
        store
            .artifact_for_call(ws2(), call_id(80), "receipt", START)
            .await
            .unwrap(),
        None
    );
    store
        .mark_artifact_deleted(artifact_id(3), START + 10)
        .await
        .unwrap();
    assert_eq!(find("receipt", 0).await, Some(2));
    // An expiry at or before now hides a row.
    store
        .state()
        .artifacts
        .get_mut(&artifact_id(2))
        .unwrap()
        .expires_at_ms = Some(START + 20);
    assert_eq!(find("receipt", 19).await, Some(2));
    assert_eq!(find("receipt", 20).await, Some(1));
    // Ties on created_at_ms go to the larger id.
    let tie = NewArtifact {
        artifact_id: artifact_id(9),
        now: START + 1,
        ..spill(9)
    };
    store.insert_artifact(tie, Emit::none()).await.unwrap();
    assert_eq!(find("receipt", 20).await, Some(9));

    // Expired rows that are not deleted, by expiry, at most `limit`.
    store
        .state()
        .artifacts
        .get_mut(&artifact_id(1))
        .unwrap()
        .expires_at_ms = Some(START + 15);
    store
        .state()
        .artifacts
        .get_mut(&artifact_id(3))
        .unwrap()
        .expires_at_ms = Some(START + 5);
    assert_eq!(
        ids(&store.expired_artifacts(START + 30, 10).await.unwrap()),
        [1, 2]
    );
    assert_eq!(
        ids(&store.expired_artifacts(START + 30, 1).await.unwrap()),
        [1]
    );
    assert_eq!(
        ids(&store.expired_artifacts(START + 15, 10).await.unwrap()),
        [1]
    );
    assert!(
        store
            .expired_artifacts(START + 14, 10)
            .await
            .unwrap()
            .is_empty()
    );

    // Deleting is once; a deleted row no longer references its file.
    store
        .mark_artifact_deleted(artifact_id(3), START + 40)
        .await
        .unwrap();
    assert_eq!(
        store
            .artifact(ws(), artifact_id(3))
            .await
            .unwrap()
            .deleted_at_ms,
        Some(START + 10)
    );
    assert_same!(
        store.mark_artifact_deleted(artifact_id(99), START).await,
        Err::<(), _>(StoreError::NotFound { entity: "artifact" })
    );
    assert!(!store.sha256_referenced(&[3; 32]).await.unwrap());
    assert!(
        store.sha256_referenced(&[2; 32]).await.unwrap(),
        "expired but not deleted"
    );
    assert!(!store.sha256_referenced(&[7; 32]).await.unwrap());
}
