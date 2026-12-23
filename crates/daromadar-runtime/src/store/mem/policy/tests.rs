//! Spec 07's stores through `MemControlStore` (spec 13 §12): the control-MAC cases of spec 13 Tests owned here, the
//! `grants` table rules, the budget counters shared with `runs`, and the error mapping.

use daromadar_policy::contract::{GrantTamper, PolicyVersionTamper};
use daromadar_policy::{
    ApprovalState, BudgetConfig, ChargedUsage, Grant, GrantConstraint, GrantFilter, GrantQuery,
    GrantScope, PolicyAction, PolicyAuditFact, PolicyHash, ReserveRequest,
    StoreError as PolicyStoreError, ToolOutcomeClass,
};
use daromadar_types::control_mac::{ControlMacKey, ControlTable, MacStatus};
use daromadar_types::usage::UsageSource;
use daromadar_types::{ActorId, ApprovalId, ProviderId, ReservationId, ToolClass};

use crate::ledger::CallState;
use crate::store::mem::ledger::support::*;

fn backend(sqlstate: &str) -> PolicyStoreError {
    PolicyStoreError::Backend {
        sqlstate: sqlstate.to_owned(),
    }
}

fn all(env: &Env) -> Vec<Grant> {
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
fn setup(env: &Env) -> (crate::store::RunId, daromadar_types::CallId, ApprovalId) {
    let run = env.add_run(50);
    let turn = env.add_turn(run, 60, 1, 1);
    let call = env.call_in(70, run, turn, ToolClass::Effect, CallState::Approved);
    let approval = env.approved_approval(80, run, call.call_id);
    (run, call.call_id, approval)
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
            .policy_record_and_activate(policy_version(true, "builtin", 1)),
    )
    .unwrap();
    assert!(builtin.active);
    assert_eq!(builtin.mac, MacStatus::KeyUnavailable);
    // A file policy needs the key.
    assert_eq!(
        block_on(
            env.store
                .policy_record_and_activate(policy_version(false, "file", 2))
        ),
        Err(PolicyStoreError::KeyUnavailable)
    );
    assert_eq!(
        block_on(env.store.policy_list(10)).unwrap().len(),
        2,
        "nothing written: the environment's version and the built-in one"
    );
    env.key.set_sealed(false);
    let file = block_on(
        env.store
            .policy_record_and_activate(policy_version(false, "file", 2)),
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
            .policy_record_and_activate(policy_version(true, "builtin", 1)),
    )
    .unwrap();
    assert!(env.store.tamper_policy_version(
        file.policy_version_id,
        &PolicyVersionTamper::ControlMac(None)
    ));
    let again = block_on(
        env.store
            .policy_record_and_activate(policy_version(false, "file", 2)),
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
                .policy_record_and_activate(policy_version(false, "file", 2))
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

/// The `grants` rules the delegation adds (module docs), in PostgreSQL's order for one `INSERT`: the guard, the
/// `CHECK`s and the primary key of each row, then the foreign keys of every row.
#[test]
fn grant_rows_follow_the_grants_table() {
    let env = Env::new();
    let (run, call, approval) = setup(&env);
    let once = |n| {
        grant(
            n,
            GrantScope::Once {
                run_id: run,
                call_id: call,
            },
            approval,
        )
    };
    // The guard: granted by the workspace's enabled owner (the source approval: its own test).
    let by_daemon = Grant {
        created_by: daemon(),
        ..once(500)
    };
    assert_eq!(
        block_on(env.store.grants_insert(&[by_daemon])),
        Err(backend("23514"))
    );
    // The foreign keys: the actor, the run and the once call of the workspace.
    let foreign_actor = Grant {
        actor_id: ActorId::from_uuid(uuid::Uuid::from_u128(98)),
        ..once(500)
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
        ("actor", foreign_actor.clone()),
        ("once call", unknown_call.clone()),
        ("run", unknown_run),
    ] {
        assert_eq!(
            block_on(env.store.grants_insert(&[g])),
            Err(backend("23503")),
            "{what}"
        );
    }
    // The CHECKs: a once grant names its call digest; a run grant does not. They come before the foreign keys.
    let run_with_digest = Grant {
        constraint: GrantConstraint::CallDigest([9; 32]),
        ..grant(500, GrantScope::Run { run_id: run }, approval)
    };
    let once_any_resource_unknown_call = Grant {
        constraint: GrantConstraint::AnyResource,
        ..unknown_call.clone()
    };
    for (what, g) in [
        ("run grant with a digest", run_with_digest),
        ("CHECK and foreign key", once_any_resource_unknown_call),
    ] {
        assert_eq!(
            block_on(env.store.grants_insert(&[g])),
            Err(backend("23514")),
            "{what}"
        );
    }
    // One statement: every row's CHECKs before any row's foreign keys, and all rows or none.
    let bad_check = Grant {
        constraint: GrantConstraint::AnyResource,
        ..once(501)
    };
    assert_eq!(
        block_on(env.store.grants_insert(&[foreign_actor.clone(), bad_check])),
        Err(backend("23514"))
    );
    assert_eq!(
        block_on(env.store.grants_insert(&[once(502), foreign_actor.clone()])),
        Err(backend("23503"))
    );
    assert_eq!(
        block_on(env.store.grants_insert(&[once(502), once(502)])),
        Err(backend("23505")),
        "a duplicate within the batch"
    );
    assert!(all(&env).is_empty(), "nothing written");
    // The primary key: a stored id, also when the row breaks a foreign key as well (the unique index comes first).
    let stored = once(500);
    block_on(env.store.grants_insert(std::slice::from_ref(&stored))).unwrap();
    for (what, g) in [
        ("same row", stored),
        ("and an unknown actor", foreign_actor),
    ] {
        assert_eq!(
            block_on(env.store.grants_insert(&[g])),
            Err(backend("23505")),
            "{what}"
        );
    }
    assert_eq!(all(&env).len(), 1);
}

/// Spec 13 Tests `once_grant_call_id_roundtrip`: a once grant's call (`grants.once_call_id`, `grant_digest` tag 18)
/// is stored and read back equal, and the digest recomputed over it verifies under the control MAC, so the grant is
/// a candidate. `GrantScope` cannot express a once grant without a call id, or a run grant with one, so the `CHECK`
/// `(scope = 'once') = (once_call_id IS NOT NULL)` has no input here that breaks it.
#[test]
fn once_grant_call_id_roundtrip() {
    let env = Env::new();
    let (run, call, approval) = setup(&env);
    let input = grant(
        500,
        GrantScope::Once {
            run_id: run,
            call_id: call,
        },
        approval,
    );
    block_on(env.store.grants_insert(std::slice::from_ref(&input))).unwrap();
    let rows = all(&env);
    assert_eq!(
        rows[0].scope,
        GrantScope::Once {
            run_id: run,
            call_id: call
        }
    );
    assert_eq!(rows, vec![input.clone()], "the whole row reads back equal");
    assert_eq!(
        block_on(env.store.grants_candidates(&query(&env, run))).unwrap(),
        vec![input]
    );
    assert!(
        env.store.grant_facts().is_empty(),
        "the digest over the call id verifies"
    );
}

/// Spec 13 Tests `grant_source_approval_immutable_and_survives_run_gc`, its immutability part (the run-gc part comes
/// with `gc` at M4): a grant's source approval is an `approved` approval of the workspace (`grants_guard`), stays
/// what it was through every later write, and the grant still verifies when the approval row is gone, since
/// `source_approval_id` has no foreign key (spec 13 §6.4; the row is removed directly here).
#[test]
fn grant_source_approval_immutable_and_survives_run_gc() {
    let env = Env::new();
    let (run, call, approval) = setup(&env);
    let permanent = |source| grant(500, GrantScope::Permanent, source);
    let pending = env.approved_approval(81, run, call);
    env.store.state().approvals.get_mut(&pending).unwrap().state = ApprovalState::Pending;
    let unknown = ApprovalId::from_uuid(uuid::Uuid::from_u128(99));
    for (what, source) in [("unknown approval", unknown), ("pending approval", pending)] {
        assert_eq!(
            block_on(env.store.grants_insert(&[permanent(source)])),
            Err(backend("23514")),
            "{what}"
        );
    }
    assert!(all(&env).is_empty(), "nothing written");
    let g = permanent(approval);
    block_on(env.store.grants_insert(std::slice::from_ref(&g))).unwrap();
    assert_eq!(
        block_on(env.store.grants_candidates(&query(&env, run))).unwrap(),
        vec![g.clone()]
    );
    env.store.state().approvals.remove(&approval);
    let other = env.add_run(51);
    assert_eq!(
        block_on(env.store.grants_candidates(&query(&env, other))).unwrap(),
        vec![g.clone()],
        "a permanent grant verifies without its approval row, for every run"
    );
    assert!(block_on(env.store.grants_revoke(g.id, owner(), "done", env.now())).unwrap());
    let rows = all(&env);
    assert_eq!(
        (
            rows[0].created_from_approval,
            rows[0].revoked_at_ms.is_some()
        ),
        (approval, true)
    );
    assert!(env.store.grant_facts().is_empty(), "no control.mac_invalid");
}

/// Spec 13 Tests `control_mac_unchanged_outside_remac`, for grants and policy versions: no method of the delegation
/// changes a stored control MAC. The MAC is an HMAC under a fixed key over the row digest, which covers only immutable
/// columns, so a row that still verifies holds the bytes it was written with. Revocation and consumption take a grant
/// out of `candidates`, so those mutable columns are reset directly before the check.
#[test]
fn control_mac_unchanged_outside_remac() {
    let env = Env::new();
    let (run, call, _) = setup(&env);
    let once = env.once_grant(500, run, call);
    let run_g = env.run_grant(501, run, call);
    block_on(env.store.grants_candidates(&query(&env, run))).unwrap();
    all(&env);
    block_on(env.store.grants_consume_once(&[once.id], call, env.now())).unwrap();
    assert!(block_on(env.store.grants_revoke(run_g.id, owner(), "r", env.now())).unwrap());
    assert!(
        !block_on(
            env.store
                .grants_revoke(run_g.id, owner(), "again", env.now())
        )
        .unwrap()
    );
    assert!(env.store.tamper_grant(once.id, &GrantTamper::ResetConsumed));
    assert!(env.store.tamper_grant(run_g.id, &GrantTamper::Unrevoke));
    let ids: Vec<_> = block_on(env.store.grants_candidates(&query(&env, run)))
        .unwrap()
        .iter()
        .map(|g| g.id)
        .collect();
    assert_eq!(ids, [once.id, run_g.id]);
    assert!(env.store.grant_facts().is_empty(), "no control.mac_invalid");
    // A new version, the environment's version activated again (the new one deactivated), the reads, and the new
    // one activated again.
    block_on(
        env.store
            .policy_record_and_activate(policy_version(false, "file", 2)),
    )
    .unwrap();
    block_on(
        env.store
            .policy_record_and_activate(policy_version(false, "env", 4)),
    )
    .unwrap();
    block_on(env.store.policy_active()).unwrap();
    block_on(env.store.policy_list(10)).unwrap();
    block_on(
        env.store
            .policy_record_and_activate(policy_version(false, "file", 2)),
    )
    .unwrap();
    for hash in [2, 4] {
        let v = block_on(env.store.policy_get(&PolicyHash([hash; 32])))
            .unwrap()
            .unwrap();
        assert_eq!(v.info.mac, MacStatus::Valid, "version {hash}");
    }
    assert!(
        !env.store
            .policy_version_facts()
            .iter()
            .any(|f| matches!(f, PolicyAuditFact::ControlMacInvalid { .. }))
    );
    // The key the foreign-key read of `policy_versions` uses can write no MAC.
    assert!(
        super::Unverified
            .mac(ControlTable::Grants, &[0; 32])
            .is_none()
    );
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
