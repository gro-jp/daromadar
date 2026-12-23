//! Spec 07's stores through `MemControlStore` (spec 13 §12): the control-MAC cases of spec 13 Tests owned here, the
//! `grants` table rules, the budget counters shared with `runs`, and the error mapping.

use daromadar_policy::contract::{GrantTamper, PolicyVersionTamper};
use daromadar_policy::{
    ActivationSource, BudgetConfig, ChargedUsage, GrantConstraint, GrantFilter, GrantQuery,
    GrantScope, NewPolicyVersion, PolicyAction, PolicyAuditFact, PolicyHash, ReserveRequest,
    StoreError as PolicyStoreError, ToolOutcomeClass,
};
use daromadar_types::control_mac::{ControlTable, MacStatus};
use daromadar_types::usage::UsageSource;
use daromadar_types::{ActorId, ProviderId, ReservationId, ToolClass};

use crate::ledger::CallState;
use crate::store::mem::ledger::support::*;

fn backend(sqlstate: &str) -> PolicyStoreError {
    PolicyStoreError::Backend {
        sqlstate: sqlstate.to_owned(),
    }
}

fn all(env: &Env) -> Vec<daromadar_policy::Grant> {
    block_on(env.store.grants_list(&GrantFilter {
        workspace_id: ws(),
        scope: None,
        run_id: None,
        include_revoked: true,
        limit: 100,
    }))
    .unwrap()
}

fn query(env: &Env, run: crate::store::RunId) -> GrantQuery {
    GrantQuery {
        workspace_id: ws(),
        actor_id: owner(),
        run_id: run,
        action: PolicyAction::HttpMutate,
        now_ms: env.now(),
    }
}

/// A run with one approved call and its approval, ready for grants.
fn setup(
    env: &Env,
) -> (
    crate::store::RunId,
    daromadar_types::CallId,
    daromadar_types::ApprovalId,
) {
    let run = env.add_run(50);
    let turn = env.add_turn(run, 60, 1, 1);
    let call = env.call_in(70, run, turn, ToolClass::Effect, CallState::Approved);
    let approval = env.approved_approval(80, run, call.call_id);
    (run, call.call_id, approval)
}

fn version(builtin: bool, text: &str, hash: u8) -> NewPolicyVersion {
    NewPolicyVersion {
        hash: PolicyHash([hash; 32]),
        source_toml: "preset = \"balanced\"\n".into(),
        cedar_files: Vec::new(),
        cedar_text: text.into(),
        warnings: Vec::new(),
        loaded_by: owner(),
        at_ms: 1,
        preset: "balanced".into(),
        source: ActivationSource::Startup,
        builtin,
    }
}

#[test]
fn grant_insert_sealed_key_unavailable() {
    let env = Env::new();
    let (run, call, approval) = setup(&env);
    let g = grant(
        500,
        GrantScope::Once {
            run_id: run,
            call_id: call,
        },
        approval,
    );
    env.key.set_sealed(true);
    assert_eq!(
        block_on(env.store.grants_insert(std::slice::from_ref(&g))),
        Err(PolicyStoreError::KeyUnavailable)
    );
    assert!(all(&env).is_empty(), "nothing written");
    assert!(
        block_on(env.store.grants_candidates(&query(&env, run)))
            .unwrap()
            .is_empty()
    );
    env.key.set_sealed(false);
    block_on(env.store.grants_insert(std::slice::from_ref(&g))).unwrap();
    assert_eq!(all(&env).len(), 1);
}

#[test]
fn grant_candidates_return_only_valid() {
    let env = Env::new();
    let (run, call, _) = setup(&env);
    let ok = env.run_grant(500, run, call);
    let bad_mac = env.run_grant(501, run, call);
    let bad_digest = env.run_grant(502, run, call);
    assert!(
        env.store
            .tamper_grant(bad_mac.id, &GrantTamper::ControlMac(Some([7; 32])))
    );
    assert!(
        env.store
            .tamper_grant(bad_digest.id, &GrantTamper::GrantDigest([7; 32]))
    );
    let got = block_on(env.store.grants_candidates(&query(&env, run))).unwrap();
    assert_eq!(got.iter().map(|g| g.id).collect::<Vec<_>>(), [ok.id]);
    let facts = env.store.grant_facts();
    assert_eq!(facts.len(), 2, "one control.mac_invalid per skipped row");
    assert!(facts.iter().all(|f| matches!(
        f,
        PolicyAuditFact::ControlMacInvalid {
            table: ControlTable::Grants,
            status: MacStatus::Invalid,
            ..
        }
    )));
    assert_eq!(env.store.grant_warnings().len(), 2);
    // An edited, unMAC'd column (revocation) is not covered: an unrevoked row reads as valid again (R-07).
    block_on(env.store.grants_revoke(ok.id, owner(), "r", env.now())).unwrap();
    assert!(
        block_on(env.store.grants_candidates(&query(&env, run)))
            .unwrap()
            .is_empty()
    );
    assert!(env.store.tamper_grant(ok.id, &GrantTamper::Unrevoke));
    assert_eq!(
        block_on(env.store.grants_candidates(&query(&env, run)))
            .unwrap()
            .len(),
        1
    );
}

#[test]
fn policy_builtin_row_only_null_mac() {
    let env = Env::new();
    // The built-in bundle is recorded with a NULL MAC, also while sealed.
    env.key.set_sealed(true);
    let builtin = block_on(
        env.store
            .policy_record_and_activate(version(true, "builtin", 1)),
    )
    .unwrap();
    assert!(builtin.active);
    assert_eq!(builtin.mac, MacStatus::KeyUnavailable);
    // A file policy needs the key.
    assert_eq!(
        block_on(
            env.store
                .policy_record_and_activate(version(false, "file", 2))
        ),
        Err(PolicyStoreError::KeyUnavailable)
    );
    assert_eq!(
        block_on(env.store.policy_list(10)).unwrap().len(),
        1,
        "nothing written"
    );
    env.key.set_sealed(false);
    let file = block_on(
        env.store
            .policy_record_and_activate(version(false, "file", 2)),
    )
    .unwrap();
    assert_eq!((file.active, file.mac), (true, MacStatus::Valid));
    assert_eq!(
        block_on(env.store.policy_get(&PolicyHash([1; 32])))
            .unwrap()
            .unwrap()
            .info
            .mac,
        MacStatus::Missing,
        "the built-in row carries no MAC"
    );
    // A file row whose MAC was removed is never activated again.
    block_on(
        env.store
            .policy_record_and_activate(version(true, "builtin", 1)),
    )
    .unwrap();
    assert!(env.store.tamper_policy_version(
        file.policy_version_id,
        &PolicyVersionTamper::ControlMac(None)
    ));
    let again = block_on(
        env.store
            .policy_record_and_activate(version(false, "file", 2)),
    )
    .unwrap();
    assert!(!again.active);
    let active = block_on(env.store.policy_active()).unwrap().unwrap();
    assert_eq!(active.hash, PolicyHash([1; 32]));
    assert!(env.store.policy_version_facts().iter().any(|f| matches!(
        f,
        PolicyAuditFact::ControlMacInvalid {
            table: ControlTable::PolicyVersions,
            status: MacStatus::Missing,
            ..
        }
    )));
}

#[test]
fn sealed_authority_writes_key_unavailable() {
    // Writes that create authority fail sealed and write nothing; writes that only narrow it succeed sealed (spec 13
    // §6.10). The approval decision and the run cancel run with their own stores.
    let env = Env::new();
    let (run, call, approval) = setup(&env);
    let once = env.once_grant(500, run, call);
    let other = env.run_grant(501, run, call);
    env.key.set_sealed(true);
    let new = grant(502, GrantScope::Run { run_id: run }, approval);
    assert_eq!(
        block_on(env.store.grants_insert(&[new])),
        Err(PolicyStoreError::KeyUnavailable)
    );
    assert_eq!(
        block_on(
            env.store
                .policy_record_and_activate(version(false, "file", 2))
        ),
        Err(PolicyStoreError::KeyUnavailable)
    );
    assert!(
        block_on(
            env.store
                .grants_revoke(other.id, owner(), "sealed", env.now())
        )
        .unwrap()
    );
    block_on(env.store.grants_consume_once(&[once.id], call, env.now())).unwrap();
    let rows = all(&env);
    assert_eq!(rows.len(), 2);
    assert!(
        rows.iter()
            .any(|g| g.id == other.id && g.revoked_at_ms.is_some())
    );
    assert!(
        rows.iter()
            .any(|g| g.id == once.id && g.uses_remaining == Some(0))
    );
}

#[test]
fn grant_rows_follow_the_grants_table() {
    let env = Env::new();
    let (run, call, approval) = setup(&env);
    let once = |n, approval| {
        grant(
            n,
            GrantScope::Once {
                run_id: run,
                call_id: call,
            },
            approval,
        )
    };
    // The guard: an approved approval of the workspace, granted by its enabled owner.
    let pending = env.approved_approval(81, run, call);
    env.store.state().approvals.get_mut(&pending).unwrap().state =
        daromadar_policy::ApprovalState::Pending;
    let unknown = daromadar_types::ApprovalId::from_uuid(uuid::Uuid::from_u128(99));
    let by_daemon = daromadar_policy::Grant {
        created_by: daemon(),
        ..once(500, approval)
    };
    for (what, g) in [
        ("unknown approval", once(500, unknown)),
        ("pending approval", once(500, pending)),
        ("granted by the daemon", by_daemon),
    ] {
        assert_eq!(
            block_on(env.store.grants_insert(&[g])),
            Err(backend("23514")),
            "{what}"
        );
    }
    // The foreign keys: the actor, the run and the once call of the workspace.
    let foreign_actor = daromadar_policy::Grant {
        actor_id: ActorId::from_uuid(uuid::Uuid::from_u128(98)),
        ..once(500, approval)
    };
    let unknown_call = grant(
        500,
        GrantScope::Once {
            run_id: run,
            call_id: call_id(97),
        },
        approval,
    );
    let unknown_run = grant(
        500,
        GrantScope::Run {
            run_id: crate::store::fixtures::run_id(96),
        },
        approval,
    );
    for (what, g) in [
        ("actor", foreign_actor),
        ("once call", unknown_call),
        ("run", unknown_run),
    ] {
        assert_eq!(
            block_on(env.store.grants_insert(&[g])),
            Err(backend("23503")),
            "{what}"
        );
    }
    // The CHECKs: a once grant names its call digest; a run grant does not.
    let run_with_digest = daromadar_policy::Grant {
        constraint: GrantConstraint::CallDigest([9; 32]),
        ..grant(500, GrantScope::Run { run_id: run }, approval)
    };
    assert_eq!(
        block_on(env.store.grants_insert(&[run_with_digest])),
        Err(backend("23514"))
    );
    assert!(all(&env).is_empty(), "nothing written");
    // `once_grant_call_id_roundtrip`: the once call id is stored, read back equal, and the digest verifies.
    let stored = once(500, approval);
    block_on(env.store.grants_insert(std::slice::from_ref(&stored))).unwrap();
    let rows = all(&env);
    assert_eq!(
        rows[0].scope,
        GrantScope::Once {
            run_id: run,
            call_id: call
        }
    );
    assert_eq!(
        rows[0].created_from_approval, approval,
        "the source approval is kept"
    );
    assert_eq!(
        block_on(env.store.grants_candidates(&query(&env, run))).unwrap(),
        vec![stored.clone()]
    );
    // A second insert of the id is the primary key.
    assert_eq!(
        block_on(env.store.grants_insert(&[stored])),
        Err(backend("23505"))
    );
    // Consumption and revocation leave the immutable columns, so the row still verifies (control_mac unchanged).
    block_on(
        env.store
            .grants_consume_once(&[grant_id(500)], call, env.now()),
    )
    .unwrap();
    let after = all(&env);
    assert_eq!(
        (after[0].created_from_approval, after[0].uses_remaining),
        (approval, Some(0))
    );
    assert!(env.store.grant_facts().is_empty(), "no control.mac_invalid");
}

#[test]
fn policy_error_mapping() {
    // Spec 13 §12: KeyUnavailable, NotFound and the SQLSTATE of the failing statement.
    let env = Env::new();
    let (run, call, approval) = setup(&env);
    env.key.set_sealed(true);
    assert_eq!(
        block_on(
            env.store
                .grants_insert(&[grant(500, GrantScope::Run { run_id: run }, approval)])
        ),
        Err(PolicyStoreError::KeyUnavailable)
    );
    env.key.set_sealed(false);
    assert_eq!(
        block_on(
            env.store
                .grants_revoke(grant_id(99), owner(), "r", env.now())
        ),
        Err(PolicyStoreError::NotFound { entity: "grant" })
    );
    assert_eq!(
        block_on(env.store.budget_view(crate::store::fixtures::run_id(99))),
        Err(PolicyStoreError::NotFound { entity: "run" })
    );
    assert_eq!(
        block_on(
            env.store
                .grants_revoke(grant_id(99), owner(), &"x".repeat(1_001), env.now())
        ),
        Err(PolicyStoreError::NotFound { entity: "grant" })
    );
    let g = env.run_grant(501, run, call);
    assert_eq!(
        block_on(
            env.store
                .grants_revoke(g.id, owner(), &"x".repeat(1_001), env.now())
        ),
        Err(backend("23514"))
    );
    assert_eq!(
        block_on(
            env.store
                .grants_consume_once(&[grant_id(99)], call, env.now())
        ),
        Err(daromadar_policy::ConsumeError::Store(
            PolicyStoreError::NotFound { entity: "grant" }
        ))
    );
}

#[test]
fn budget_counters_are_the_run_columns() {
    let env = Env::new();
    let run = env.add_run(50);
    let turn = env.add_turn(run, 60, 1, 1);
    let cfg = BudgetConfig::default();
    // `end_turn` advanced `runs.turns_used`; the budget view reads it.
    env.edit_run(run, |r| r.turns_used = 2);
    let view = block_on(env.store.budget_view(run)).unwrap();
    assert_eq!((view.turn_count, view.tokens_used), (2, 0));
    let reserve = |id: u128, turn_id, attempt| ReserveRequest {
        reservation_id: ReservationId::from_uuid(uuid::Uuid::from_u128(id)),
        run_id: run,
        turn_id,
        attempt,
        aux_key: None,
        provider: ProviderId::claude(),
        tokens: 1_000,
        hard_limit: cfg.max_run_tokens,
        now_ms: env.now(),
    };
    let out = block_on(
        env.store
            .budget_try_reserve(reserve(1, Some(turn), Some(1))),
    )
    .unwrap();
    assert!(out.is_reserved());
    assert_eq!(out.view().tokens_reserved_open, 1_000);
    // A reservation names an attempt of its run.
    let other = env.add_run(51);
    let foreign = env.add_turn(other, 61, 1, 1);
    let unknown = crate::store::fixtures::turn_id(99);
    for t in [foreign, unknown] {
        assert_eq!(
            block_on(env.store.budget_try_reserve(reserve(2, Some(t), Some(1)))),
            Err(backend("23503"))
        );
    }
    let usage = ChargedUsage {
        charged_tokens: 700,
        cache_read_input_tokens: None,
        source: UsageSource::Reported,
    };
    let rec = block_on(env.store.budget_reconcile(
        ReservationId::from_uuid(uuid::Uuid::from_u128(1)),
        usage,
        &cfg,
        env.now(),
    ))
    .unwrap();
    assert_eq!(rec.view.tokens_used, 700);
    assert_eq!(env.run(run).tokens_used, 700, "written back to runs");
    block_on(
        env.store
            .budget_record_tool_outcome(run, ToolOutcomeClass::ToolError, &cfg),
    )
    .unwrap();
    assert_eq!(env.run(run).consecutive_tool_errors, 1);
    block_on(env.store.budget_reset_error_breaker(run, owner())).unwrap();
    assert_eq!(env.run(run).consecutive_tool_errors, 0);
    let views = block_on(env.store.budget_settle_orphans(
        daromadar_policy::OrphanScope::AllOpen,
        &cfg,
        env.now(),
    ))
    .unwrap();
    assert!(views.is_empty(), "no open reservation left");
    // Releasing a closed reservation changes nothing.
    block_on(env.store.budget_release(
        ReservationId::from_uuid(uuid::Uuid::from_u128(1)),
        env.now(),
    ))
    .unwrap();
    let kinds: Vec<&str> = env
        .store
        .budget_facts()
        .iter()
        .map(PolicyAuditFact::event_type)
        .collect();
    assert_eq!(
        kinds,
        [
            "budget.reserved",
            "budget.reconciled",
            "budget.breaker_reset"
        ]
    );
    assert_eq!(env.run(run).turns_used, 2);
}
