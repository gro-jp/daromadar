//! Contract cases of `RunStore`: creation and dedupe, status changes with their wait refs, taint (spec 13 §6.3, §10).
//!
//! Each case is `pub async fn <case>(env: &ContractEnv)` in this file and one line
//! `$crate::__control_store_case!($ctor, runs::<case>);` in the macro below. A case reaches the store only through
//! the traits. Before its first run it bootstraps its workspace and records an active policy version ([`seed`]),
//! because PostgreSQL checks `runs_workspace_id_actor_id_fkey` and `runs_policy_version_id_fkey` on every insert.

use std::fmt;

use daromadar_policy::{ActivationSource, NewPolicyVersion, PolicyHash};
use daromadar_types::{ActorId, PolicyVersionId, RunId, TaintSet, TriggerOrigin, WorkspaceId};
use serde_json::json;
use uuid::Uuid;

use super::{CONTRACT_START_MS, ContractEnv};
use crate::store::{
    BootstrapWorkspace, Emit, NewRun, RunStatus, RunStatusChange, TaintSource, TaintState,
};

/// Unwraps a result inside a case, panicking with `what` and the error (the cases are test code compiled outside
/// `cfg(test)`, where `expect` is denied).
#[track_caller]
fn must<T, E: fmt::Display>(r: Result<T, E>, what: &str) -> T {
    match r {
        Ok(v) => v,
        Err(e) => panic!("{what}: {e}"),
    }
}

/// The case's workspace.
fn ws() -> WorkspaceId {
    WorkspaceId::from_uuid(Uuid::from_u128(1))
}

/// The case's workspace owner.
fn owner() -> ActorId {
    ActorId::from_uuid(Uuid::from_u128(101))
}

/// Run `n` of the case's workspace.
fn run_id(n: u128) -> RunId {
    RunId::from_uuid(Uuid::from_u128(0x1000 + n))
}

/// Bootstraps the case's workspace (owner and daemon actors) and records one active policy version, loaded by the
/// owner; returns the version's id for the runs to name.
async fn seed(env: &ContractEnv) -> PolicyVersionId {
    let req = BootstrapWorkspace {
        workspace_id: ws(),
        slug: "ws-1".into(),
        display_name: "Workspace 1".into(),
        time_zone: "Asia/Tokyo".into(),
        owner_actor_id: owner(),
        owner_display_name: "Owner".into(),
        daemon_actor_id: ActorId::from_uuid(Uuid::from_u128(201)),
        owner_credential: None,
        now: CONTRACT_START_MS,
    };
    must(
        env.store.bootstrap_workspace(req, Emit::none()).await,
        "bootstrap the workspace",
    );
    let version = NewPolicyVersion {
        hash: PolicyHash([7; 32]),
        source_toml: "version = 1\n".into(),
        cedar_files: vec![],
        cedar_text: "@id(\"bal-local-read\")\npermit (principal, action, resource);".into(),
        warnings: vec![],
        loaded_by: owner(),
        at_ms: CONTRACT_START_MS,
        preset: "balanced".into(),
        source: ActivationSource::Startup,
        builtin: false,
    };
    must(
        env.store.record_and_activate(version).await,
        "record a policy version",
    )
    .policy_version_id
}

/// A fresh interactive run `n` of the case's workspace (the one taint source of M2, spec 12 §3.3).
fn fresh_run(n: u128, policy: PolicyVersionId) -> NewRun {
    NewRun {
        run_id: run_id(n),
        workspace_id: ws(),
        actor_id: owner(),
        trigger_origin: TriggerOrigin::Interactive,
        parent_run_id: None,
        schedule_id: None,
        skill_id: None,
        client_request_id: None,
        title: format!("run {n}"),
        routing_role: "default".into(),
        workflow_name: "agent_run".into(),
        workflow_version: 1,
        policy_version_id: policy,
        rules_digest: None,
        taint_source: TaintSource::None,
        trusted_origins: vec![],
        budget_limits: json!({}),
        trace_id: None,
        now: CONTRACT_START_MS + 1,
    }
}

/// SEC-TNT-02 (spec 14 §10, INV-10): writing a smaller taint set leaves the stored set unchanged. Each smaller set
/// (empty, a subset, the other bits) returns the stored state, no bit is cleared, the first `tainted_at_ms` stays,
/// and a later status change keeps the taint too. The fast-tier test of the same row is `sec_tnt_02_*` in
/// `store::mem::runs::redteam`, which also shows that such a call appends no audit event.
pub async fn sec_tnt_02_smaller_taint_set_leaves_stored_set_unchanged(env: &ContractEnv) {
    let policy = seed(env).await;
    must(
        env.store
            .create_run(fresh_run(1, policy), vec![], Emit::none())
            .await,
        "create the run",
    );
    let wide = TaintSet::WEB
        .union(TaintSet::BROWSER)
        .union(TaintSet::FILE_FROM_NETWORK);
    let first = CONTRACT_START_MS + 2;
    let kept = TaintState {
        taint: wide,
        tainted_at_ms: Some(first),
    };
    let added = must(
        env.store
            .add_run_taint(run_id(1), wide, first, Emit::none())
            .await,
        "add taint",
    );
    assert_eq!(added, kept);
    for smaller in [
        TaintSet::EMPTY,
        TaintSet::WEB,
        TaintSet::BROWSER.union(TaintSet::FILE_FROM_NETWORK),
    ] {
        let after = must(
            env.store
                .add_run_taint(run_id(1), smaller, first + 7, Emit::none())
                .await,
            "a smaller set is no error",
        );
        assert_eq!(after, kept, "{smaller:?} leaves the stored set");
    }
    let row = must(env.store.run(ws(), run_id(1)).await, "read the run");
    assert_eq!((row.taint, row.tainted_at_ms), (wide, Some(first)));
    let running = RunStatusChange {
        from: vec![RunStatus::Queued],
        to: RunStatus::Running,
        wait: None,
        fail_kind: None,
        blocked_reason: None,
        status_detail: json!({}),
        now: first + 8,
    };
    let row = must(
        env.store
            .set_run_status(run_id(1), running, Emit::none())
            .await,
        "start the run",
    );
    assert_eq!((row.taint, row.tainted_at_ms), (wide, Some(first)));
}

/// Expands one `#[tokio::test]` per case of this group (used by `assert_control_store_contract!`).
#[doc(hidden)]
#[macro_export]
macro_rules! __control_store_contract_runs {
    ($ctor:expr) => {
        $crate::__control_store_case!(
            $ctor,
            runs::sec_tnt_02_smaller_taint_set_leaves_stored_set_unchanged
        );
    };
}
