//! `assert_grant_store_contract!` cases (spec 07 Tests G5, §9.5, §11.5, §11.6).

use std::collections::BTreeSet;
use std::sync::Arc;

use daromadar_types::control_mac::{ControlTable, MacStatus};
use daromadar_types::{ApprovalId, CallId, GrantId, RunId, TaintSet, TriggerOrigin};
use futures::future::join_all;

use super::{CONTRACT_START_MS, GrantContractEnv, GrantTamper, Must, Owner, since};
use crate::action::PolicyAction;
use crate::budget::BudgetView;
use crate::error::{ConsumeError, StoreError};
use crate::facts::PolicyAuditFact;
use crate::grants::{
    Grant, GrantConstraint, GrantFilter, GrantQuery, GrantScope, GrantScopeKind, GrantStore,
};
use crate::matches::matches;
use crate::request::{
    EvalInput, HandleView, MemoryOp, NormOrigin, PolicyRequest, ResourceBinding, RunPolicyState,
    ScheduleOp,
};
use crate::vocab::{Obligation, ObligationKind, PolicyHash};

/// Creation time of the cases' grants.
const T0: i64 = CONTRACT_START_MS;
/// The cases' "now".
const NOW: i64 = CONTRACT_START_MS + 60_000;
const LINEAR: &str = "https://api.linear.app";

/// The fixture of one case: the store, an owner and one run.
struct Fx<'a> {
    env: &'a dyn GrantContractEnv,
    store: Arc<dyn GrantStore>,
    owner: Owner,
    run: RunId,
}

impl<'a> Fx<'a> {
    async fn new(env: &'a dyn GrantContractEnv) -> Fx<'a> {
        let owner = env.owner().await;
        let run = env.run(&owner).await;
        Fx {
            env,
            store: env.store(),
            owner,
            run,
        }
    }

    /// A grant of this owner with every optional field empty.
    fn grant(
        &self,
        scope: GrantScope,
        obligation: ObligationKind,
        action: PolicyAction,
        c: GrantConstraint,
    ) -> Grant {
        let once = matches!(scope, GrantScope::Once { .. });
        Grant {
            id: GrantId::from_uuid(self.env.new_id()),
            workspace_id: self.owner.workspace_id,
            actor_id: self.owner.actor_id,
            scope,
            obligation,
            action,
            constraint: c,
            soft_threshold: None,
            taint_snapshot: None,
            uses_remaining: once.then_some(1),
            created_from_approval: ApprovalId::from_uuid(self.env.new_id()),
            created_by: self.owner.actor_id,
            created_at_ms: T0,
            expires_at_ms: None,
            revoked_at_ms: None,
            policy_hash_at_creation: PolicyHash([1; 32]),
        }
    }

    /// A permanent RuleAsk `http_mutate` grant for POST to `origin`.
    fn permanent_origin(&self, origin: &str) -> Grant {
        self.grant(
            GrantScope::Permanent,
            rule_ask("bal-http-mutate"),
            PolicyAction::HttpMutate,
            GrantConstraint::Origin {
                origin: origin.into(),
                methods: Some(BTreeSet::from(["POST".to_owned()])),
                handle: None,
            },
        )
    }

    /// A RuleAsk `http_mutate` grant of `run` for `origin`, any method.
    fn run_origin(&self, run: RunId, origin: &str) -> Grant {
        self.grant(
            GrantScope::Run { run_id: run },
            rule_ask("bal-http-mutate"),
            PolicyAction::HttpMutate,
            GrantConstraint::Origin {
                origin: origin.into(),
                methods: None,
                handle: None,
            },
        )
    }

    /// An AllowOnce grant of `call` in `run`, rule `rule`.
    fn once(&self, run: RunId, call: CallId, rule: &str) -> Grant {
        self.grant(
            GrantScope::Once {
                run_id: run,
                call_id: call,
            },
            rule_ask(rule),
            PolicyAction::HttpMutate,
            GrantConstraint::CallDigest([7; 32]),
        )
    }

    /// A TaintStepUp `interact` grant of `run` with `snapshot`.
    fn step_up(&self, run: RunId, snapshot: TaintSet) -> Grant {
        Grant {
            taint_snapshot: Some(snapshot),
            ..self.grant(
                GrantScope::Run { run_id: run },
                ObligationKind::TaintStepUp,
                PolicyAction::Interact,
                GrantConstraint::AnyResource,
            )
        }
    }

    /// A SoftBudget grant of `run` at `threshold`, made from an `http_get` call.
    fn soft(&self, run: RunId, threshold: u64) -> Grant {
        Grant {
            soft_threshold: Some(threshold),
            ..self.grant(
                GrantScope::Run { run_id: run },
                ObligationKind::SoftBudget,
                PolicyAction::HttpGet,
                GrantConstraint::AnyResource,
            )
        }
    }

    fn query(&self, run: RunId, action: PolicyAction) -> GrantQuery {
        GrantQuery {
            workspace_id: self.owner.workspace_id,
            actor_id: self.owner.actor_id,
            run_id: run,
            action,
            now_ms: NOW,
        }
    }

    async fn insert(&self, grants: &[Grant]) {
        self.store.insert(grants).await.must("insert");
    }

    async fn ids(&self, q: &GrantQuery) -> Vec<GrantId> {
        self.store
            .candidates(q)
            .await
            .must("candidates")
            .iter()
            .map(|g| g.id)
            .collect()
    }

    fn request(
        &self,
        run: RunId,
        call: Option<CallId>,
        action: PolicyAction,
        binding: ResourceBinding,
    ) -> PolicyRequest {
        PolicyRequest {
            workspace_id: self.owner.workspace_id,
            actor_id: self.owner.actor_id,
            run_id: run,
            turn_id: None,
            call_id: call,
            tool: None,
            action,
            binding,
            call_digest: Some([7; 32]),
            provider: None,
        }
    }

    fn filter(&self) -> GrantFilter {
        GrantFilter {
            workspace_id: self.owner.workspace_id,
            scope: None,
            run_id: None,
            include_revoked: false,
            limit: 100,
        }
    }
}

fn rule_ask(rule: &str) -> ObligationKind {
    ObligationKind::RuleAsk {
        rule_id: rule.into(),
    }
}

fn ob(kind: ObligationKind, soft_threshold: Option<u64>) -> Obligation {
    Obligation {
        kind,
        reason: "contract".into(),
        soft_threshold,
    }
}

fn origin(text: &str) -> NormOrigin {
    NormOrigin::parse(text).must("origin")
}

fn web(o: &str, method: Option<&str>, handle: Option<&str>) -> ResourceBinding {
    ResourceBinding::Web {
        origin: origin(o),
        method: method.map(str::to_owned),
        url_path: Some("/".into()),
        ip: None,
        operator_allowlisted: false,
        vault_handle: handle.map(handle_view),
        op: None,
        opens_destination: true,
    }
}

fn handle_view(handle: &str) -> HandleView {
    HandleView {
        handle: handle.into(),
        namespace: "gh".into(),
        key: "login".into(),
        kind: "password".into(),
        pins: vec![],
        pin_match: true,
    }
}

fn file(path: &str) -> ResourceBinding {
    ResourceBinding::File { path: path.into() }
}

fn run_state(taint: TaintSet, tainted_at_ms: Option<i64>) -> RunPolicyState {
    RunPolicyState {
        trigger_origin: TriggerOrigin::Interactive,
        taint,
        tainted_at_ms,
        trusted_origins: BTreeSet::new(),
        workspace_origins: BTreeSet::new(),
    }
}

fn clean() -> RunPolicyState {
    run_state(TaintSet::EMPTY, None)
}

/// One near-miss row: description, obligation, request, run facts, `execution_recheck`, expected answer.
type Check = (
    &'static str,
    Obligation,
    PolicyRequest,
    RunPolicyState,
    bool,
    bool,
);

/// Inserts `g`, reads it back through `candidates(q)`, asserts the round trip is lossless, and asserts
/// `matches()` gives the same, expected answer on the inserted and the read-back grant for every check.
async fn roundtrip(f: &Fx<'_>, g: &Grant, q: &GrantQuery, checks: Vec<Check>) {
    f.insert(std::slice::from_ref(g)).await;
    let back = f
        .store
        .candidates(q)
        .await
        .must("candidates")
        .into_iter()
        .find(|x| x.id == g.id)
        .must("round trip");
    assert_eq!(&back, g, "read back unchanged");
    let budget = BudgetView::default();
    for (what, obligation, req, run, recheck, expected) in checks {
        let inp = EvalInput {
            request: &req,
            run: &run,
            budget: &budget,
            grants: &[],
            now_ms: NOW,
            execution_recheck: recheck,
        };
        assert_eq!(
            matches(g, &obligation, &inp),
            expected,
            "{what}: inserted grant"
        );
        assert_eq!(
            matches(&back, &obligation, &inp),
            expected,
            "{what}: read-back grant"
        );
    }
}

/// Spec 07 G5: insert, then candidates returns the grant unchanged; nothing is recorded.
pub async fn insert_then_candidates_returns_grant(env: &dyn GrantContractEnv) {
    let f = Fx::new(env).await;
    let g = f.permanent_origin(LINEAR);
    f.insert(std::slice::from_ref(&g)).await;
    let got = f
        .store
        .candidates(&f.query(f.run, PolicyAction::HttpMutate))
        .await
        .must("candidates");
    assert_eq!(got, vec![g]);
    assert!(env.facts().await.is_empty(), "no facts for valid rows");
}

/// Spec 07 G5 candidates filtering: other workspace, other actor, other action select nothing.
pub async fn candidates_filter_workspace_actor_action(env: &dyn GrantContractEnv) {
    let f = Fx::new(env).await;
    let g = f.permanent_origin(LINEAR);
    f.insert(std::slice::from_ref(&g)).await;
    let other = env.owner().await;
    let other_run = env.run(&other).await;
    let mut q = f.query(f.run, PolicyAction::HttpMutate);
    assert_eq!(f.ids(&q).await, vec![g.id]);
    q.workspace_id = other.workspace_id;
    q.actor_id = other.actor_id;
    q.run_id = other_run;
    assert!(f.ids(&q).await.is_empty(), "other workspace and actor");
    let mut q = f.query(f.run, PolicyAction::HttpMutate);
    q.actor_id = other.actor_id;
    assert!(f.ids(&q).await.is_empty(), "other actor");
    let q = f.query(f.run, PolicyAction::HttpGet);
    assert!(f.ids(&q).await.is_empty(), "other action");
}

/// Spec 07 §11.5: run and once grants are candidates for their own run only; permanent ones for every run.
pub async fn candidates_scope_by_run(env: &dyn GrantContractEnv) {
    let f = Fx::new(env).await;
    let call = env.call(&f.owner, f.run).await;
    let other_run = env.run(&f.owner).await;
    let mut run_g = f.run_origin(f.run, LINEAR);
    run_g.created_at_ms = T0 + 1;
    let mut once_g = f.once(f.run, call, "bal-http-mutate");
    once_g.created_at_ms = T0 + 2;
    let perm = f.permanent_origin(LINEAR);
    f.insert(&[run_g.clone(), once_g.clone(), perm.clone()])
        .await;
    assert_eq!(
        f.ids(&f.query(f.run, PolicyAction::HttpMutate)).await,
        vec![perm.id, run_g.id, once_g.id]
    );
    assert_eq!(
        f.ids(&f.query(other_run, PolicyAction::HttpMutate)).await,
        vec![perm.id]
    );
}

/// Spec 07 §11.5: SoftBudget grants of the run are candidates for any action, and only for that run.
pub async fn candidates_soft_budget_any_action_of_run(env: &dyn GrantContractEnv) {
    let f = Fx::new(env).await;
    let other_run = env.run(&f.owner).await;
    let soft = f.soft(f.run, 200_000);
    f.insert(std::slice::from_ref(&soft)).await;
    for action in [
        PolicyAction::HttpGet,
        PolicyAction::WorkspaceRead,
        PolicyAction::MemoryRead,
    ] {
        assert_eq!(
            f.ids(&f.query(f.run, action)).await,
            vec![soft.id],
            "{action}"
        );
        assert!(
            f.ids(&f.query(other_run, action)).await.is_empty(),
            "{action} other run"
        );
    }
}

/// Spec 07 §11.5: revoked, expired (`now >= expires_at`) and consumed grants are not candidates.
pub async fn candidates_skip_revoked_expired_consumed(env: &dyn GrantContractEnv) {
    let f = Fx::new(env).await;
    let call = env.call(&f.owner, f.run).await;
    let mut expiring = f.permanent_origin(LINEAR);
    expiring.expires_at_ms = Some(NOW + 1);
    let revoked = f.permanent_origin("https://b.test");
    let once = f.once(f.run, call, "bal-http-mutate");
    f.insert(&[expiring.clone(), revoked.clone(), once.clone()])
        .await;
    let mut q = f.query(f.run, PolicyAction::HttpMutate);
    let all = f.ids(&q).await;
    assert_eq!(all.len(), 3);
    assert!(
        f.store
            .revoke(revoked.id, f.owner.actor_id, "test", NOW)
            .await
            .must("revoke")
    );
    f.store
        .consume_once(&[once.id], call, NOW)
        .await
        .must("consume");
    assert_eq!(f.ids(&q).await, vec![expiring.id]);
    q.now_ms = NOW + 1;
    assert!(f.ids(&q).await.is_empty(), "expired at now = expires_at");
}

/// Spec 13 §8: candidates are ordered by `created_at_ms`, then grant id.
pub async fn candidates_ordered_by_creation_then_id(env: &dyn GrantContractEnv) {
    let f = Fx::new(env).await;
    let mut a = f.permanent_origin("https://a.test");
    let mut b = f.permanent_origin("https://b.test");
    let mut c = f.permanent_origin("https://c.test");
    let mut d = f.permanent_origin("https://d.test");
    a.created_at_ms = T0 + 2;
    b.created_at_ms = T0;
    c.created_at_ms = T0 + 1;
    d.created_at_ms = T0 + 1;
    f.insert(&[a.clone(), b.clone(), c.clone(), d.clone()])
        .await;
    let mut tied = [c.id, d.id];
    tied.sort();
    assert_eq!(
        f.ids(&f.query(f.run, PolicyAction::HttpMutate)).await,
        vec![b.id, tied[0], tied[1], a.id]
    );
}

/// Spec 07 G5: consume_once succeeds exactly once under concurrent callers.
pub async fn consume_once_exactly_once_under_concurrent_callers(env: &dyn GrantContractEnv) {
    let f = Fx::new(env).await;
    let call = env.call(&f.owner, f.run).await;
    let once = f.once(f.run, call, "bal-http-mutate");
    f.insert(std::slice::from_ref(&once)).await;
    let ids = [once.id];
    let results = join_all((0..8).map(|_| f.store.consume_once(&ids, call, NOW))).await;
    let ok = results.iter().filter(|r| r.is_ok()).count();
    assert_eq!(ok, 1, "exactly one consumer wins");
    for r in results.into_iter().filter(Result::is_err) {
        assert_eq!(r, Err(ConsumeError::AlreadyConsumed(once.id)));
    }
    assert!(
        f.ids(&f.query(f.run, PolicyAction::HttpMutate))
            .await
            .is_empty()
    );
}

/// Spec 07 G5: consume_once with another call, or on a non-once grant, fails without change.
pub async fn consume_once_other_call_or_non_once_fails_without_change(env: &dyn GrantContractEnv) {
    let f = Fx::new(env).await;
    let call = env.call(&f.owner, f.run).await;
    let sibling = env.call(&f.owner, f.run).await;
    let once = f.once(f.run, call, "bal-http-mutate");
    let run_g = f.run_origin(f.run, LINEAR);
    f.insert(&[once.clone(), run_g.clone()]).await;
    assert!(
        f.store
            .consume_once(&[once.id], sibling, NOW)
            .await
            .is_err(),
        "sibling call"
    );
    assert!(
        f.store.consume_once(&[run_g.id], call, NOW).await.is_err(),
        "run grant"
    );
    let q = f.query(f.run, PolicyAction::HttpMutate);
    let left = f.store.candidates(&q).await.must("candidates");
    assert!(
        left.iter()
            .any(|g| g.id == once.id && g.uses_remaining == Some(1))
    );
    assert!(
        left.iter()
            .any(|g| g.id == run_g.id && g.uses_remaining.is_none())
    );
    f.store
        .consume_once(&[once.id], call, NOW)
        .await
        .must("own call");
}

/// Spec 07 §11.5: consume_once is all or nothing over its ids.
pub async fn consume_once_all_or_nothing(env: &dyn GrantContractEnv) {
    let f = Fx::new(env).await;
    let call = env.call(&f.owner, f.run).await;
    let g1 = f.once(f.run, call, "bal-http-mutate");
    let g2 = f.once(f.run, call, "custom-ask");
    f.insert(&[g1.clone(), g2.clone()]).await;
    f.store
        .consume_once(&[g1.id], call, NOW)
        .await
        .must("first");
    assert_eq!(
        f.store.consume_once(&[g2.id, g1.id], call, NOW).await,
        Err(ConsumeError::AlreadyConsumed(g1.id))
    );
    assert_eq!(
        f.ids(&f.query(f.run, PolicyAction::HttpMutate)).await,
        vec![g2.id],
        "g2 unchanged"
    );
    f.store
        .consume_once(&[g2.id], call, NOW)
        .await
        .must("g2 alone");
    assert!(
        f.store
            .consume_once(&[GrantId::from_uuid(env.new_id())], call, NOW)
            .await
            .is_err(),
        "unknown id"
    );
    f.store
        .consume_once(&[], call, NOW)
        .await
        .must("empty list");
}

/// Spec 07 §11.5: revoke answers true once, then false; an unknown grant is NotFound; revoked grants are
/// not candidates.
pub async fn revoke_true_then_false(env: &dyn GrantContractEnv) {
    let f = Fx::new(env).await;
    let g = f.permanent_origin(LINEAR);
    f.insert(std::slice::from_ref(&g)).await;
    assert!(
        f.store
            .revoke(g.id, f.owner.actor_id, "no longer wanted", NOW)
            .await
            .must("revoke")
    );
    assert!(
        !f.store
            .revoke(g.id, f.owner.actor_id, "again", NOW + 1)
            .await
            .must("revoke again")
    );
    assert!(
        f.ids(&f.query(f.run, PolicyAction::HttpMutate))
            .await
            .is_empty()
    );
    assert!(matches!(
        f.store
            .revoke(GrantId::from_uuid(env.new_id()), f.owner.actor_id, "x", NOW)
            .await,
        Err(StoreError::NotFound { .. })
    ));
}

/// Spec 07 §9.5: revoke works while the vault is sealed (it only removes authority).
pub async fn revoke_works_while_sealed(env: &dyn GrantContractEnv) {
    let f = Fx::new(env).await;
    let g = f.permanent_origin(LINEAR);
    f.insert(std::slice::from_ref(&g)).await;
    env.set_sealed(true);
    assert!(
        f.store
            .revoke(g.id, f.owner.actor_id, "sealed", NOW)
            .await
            .must("revoke sealed")
    );
    env.set_sealed(false);
    assert!(
        f.ids(&f.query(f.run, PolicyAction::HttpMutate))
            .await
            .is_empty()
    );
}

/// Spec 07 §9.5, G5: with the key sealed, insert fails with KeyUnavailable and writes nothing.
pub async fn sealed_insert_key_unavailable_writes_nothing(env: &dyn GrantContractEnv) {
    let f = Fx::new(env).await;
    let a = f.permanent_origin("https://a.test");
    let b = f.run_origin(f.run, "https://b.test");
    env.set_sealed(true);
    assert_eq!(
        f.store.insert(&[a, b]).await,
        Err(StoreError::KeyUnavailable)
    );
    env.set_sealed(false);
    assert!(
        f.ids(&f.query(f.run, PolicyAction::HttpMutate))
            .await
            .is_empty()
    );
    assert!(f.store.list(&f.filter()).await.must("list").is_empty());
}

/// Spec 07 §9.5, G5: with the key sealed, candidates is empty (the evaluation becomes Ask) and records
/// nothing; after unseal the grant is back.
pub async fn sealed_candidates_empty(env: &dyn GrantContractEnv) {
    let f = Fx::new(env).await;
    let g = f.permanent_origin(LINEAR);
    f.insert(std::slice::from_ref(&g)).await;
    let q = f.query(f.run, PolicyAction::HttpMutate);
    env.set_sealed(true);
    assert!(f.ids(&q).await.is_empty(), "sealed: no grants");
    assert!(env.facts().await.is_empty(), "sealed reads record nothing");
    env.set_sealed(false);
    assert_eq!(f.ids(&q).await, vec![g.id]);
}

/// Spec 13's `CHECK`s on `daromadar.grants`: an inconsistent grant, a duplicate id (stored or within the
/// batch) or a bad rule id is refused, and the batch writes nothing.
pub async fn insert_rejects_inconsistent_rows(env: &dyn GrantContractEnv) {
    let f = Fx::new(env).await;
    let call = env.call(&f.owner, f.run).await;
    let good = f.permanent_origin(LINEAR);
    let mut bad: Vec<(&str, Grant)> = Vec::new();
    let mut g = f.once(f.run, call, "bal-http-mutate");
    g.constraint = GrantConstraint::AnyResource;
    bad.push(("once without call_digest", g));
    let mut g = f.once(f.run, call, "bal-http-mutate");
    g.uses_remaining = None;
    bad.push(("once without uses_remaining", g));
    let mut g = f.step_up(f.run, TaintSet::WEB);
    g.taint_snapshot = None;
    bad.push(("step-up without snapshot", g));
    let mut g = f.step_up(f.run, TaintSet::WEB);
    g.taint_snapshot = Some(TaintSet::EMPTY);
    bad.push(("empty snapshot", g));
    let mut g = f.step_up(f.run, TaintSet::WEB);
    g.scope = GrantScope::Permanent;
    bad.push(("permanent step-up", g));
    let mut g = f.soft(f.run, 1);
    g.soft_threshold = None;
    bad.push(("soft budget without threshold", g));
    let mut g = f.permanent_origin(LINEAR);
    g.obligation = rule_ask("has space");
    bad.push(("bad rule id", g));
    for (what, g) in bad {
        let r = f.store.insert(&[good.clone(), g]).await;
        assert!(
            matches!(r, Err(StoreError::Backend { .. })),
            "{what}: {r:?}"
        );
    }
    assert!(
        f.store.list(&f.filter()).await.must("list").is_empty(),
        "nothing written"
    );
    f.insert(std::slice::from_ref(&good)).await;
    assert!(matches!(
        f.store.insert(std::slice::from_ref(&good)).await,
        Err(StoreError::Backend { .. })
    ));
    let twin = f.permanent_origin("https://b.test");
    assert!(matches!(
        f.store.insert(&[twin.clone(), twin.clone()]).await,
        Err(StoreError::Backend { .. })
    ));
    assert_eq!(
        f.store
            .list(&f.filter())
            .await
            .must("list")
            .iter()
            .map(|g| g.id)
            .collect::<Vec<_>>(),
        vec![good.id]
    );
}

/// Spec 07 G5 round trip, `call_digest`: the digest, the call and the re-check decide.
pub async fn roundtrip_call_digest(env: &dyn GrantContractEnv) {
    let f = Fx::new(env).await;
    let call = env.call(&f.owner, f.run).await;
    let sibling = env.call(&f.owner, f.run).await;
    let g = f.once(f.run, call, "bal-http-mutate");
    let a = PolicyAction::HttpMutate;
    let o = || ob(rule_ask("bal-http-mutate"), None);
    let mine = f.request(f.run, Some(call), a, web(LINEAR, Some("POST"), None));
    let other_digest = PolicyRequest {
        call_digest: Some([8; 32]),
        ..mine.clone()
    };
    let checks: Vec<Check> = vec![
        (
            "own call in the re-check",
            o(),
            mine.clone(),
            clean(),
            true,
            true,
        ),
        (
            "own call outside the re-check",
            o(),
            mine.clone(),
            clean(),
            false,
            false,
        ),
        (
            "sibling call, same digest",
            o(),
            f.request(f.run, Some(sibling), a, web(LINEAR, Some("POST"), None)),
            clean(),
            true,
            false,
        ),
        ("other digest", o(), other_digest, clean(), true, false),
    ];
    roundtrip(&f, &g, &f.query(f.run, a), checks).await;
}

/// Spec 07 G5 round trip, `origin`: other method, other handle, no handle, other origin.
pub async fn roundtrip_origin(env: &dyn GrantContractEnv) {
    let f = Fx::new(env).await;
    let gh = "https://api.github.com";
    let g = f.grant(
        GrantScope::Permanent,
        rule_ask("bal-http-mutate"),
        PolicyAction::HttpMutate,
        GrantConstraint::Origin {
            origin: gh.into(),
            methods: Some(BTreeSet::from(["POST".to_owned(), "PUT".to_owned()])),
            handle: Some("vault://gh/token".into()),
        },
    );
    let a = PolicyAction::HttpMutate;
    let o = || ob(rule_ask("bal-http-mutate"), None);
    let r = |origin: &str, m: Option<&str>, h: Option<&str>| {
        f.request(f.run, None, a, web(origin, m, h))
    };
    let checks: Vec<Check> = vec![
        (
            "same origin, method and handle",
            o(),
            r(gh, Some("PUT"), Some("vault://gh/token")),
            clean(),
            false,
            true,
        ),
        (
            "other method",
            o(),
            r(gh, Some("DELETE"), Some("vault://gh/token")),
            clean(),
            false,
            false,
        ),
        (
            "other handle",
            o(),
            r(gh, Some("PUT"), Some("vault://gh/other")),
            clean(),
            false,
            false,
        ),
        (
            "no handle",
            o(),
            r(gh, Some("PUT"), None),
            clean(),
            false,
            false,
        ),
        (
            "other origin",
            o(),
            r("https://github.com", Some("PUT"), Some("vault://gh/token")),
            clean(),
            false,
            false,
        ),
    ];
    roundtrip(&f, &g, &f.query(f.run, a), checks).await;
}

/// Spec 07 G5 round trip, `handle_at_origin`: other handle, other frame origin.
pub async fn roundtrip_handle_at_origin(env: &dyn GrantContractEnv) {
    let f = Fx::new(env).await;
    let a = PolicyAction::BrowserSecretFill;
    let g = f.grant(
        GrantScope::Permanent,
        rule_ask("bal-secret-fill"),
        a,
        GrantConstraint::HandleAtOrigin {
            handle: "vault://gh/login".into(),
            origin: "https://github.com".into(),
        },
    );
    let o = || ob(rule_ask("bal-secret-fill"), None);
    let fill = |h: &str, frame: &str| {
        f.request(
            f.run,
            None,
            a,
            ResourceBinding::SecretFill {
                handle: handle_view(h),
                frame_origin: origin(frame),
            },
        )
    };
    let checks: Vec<Check> = vec![
        (
            "same handle and frame",
            o(),
            fill("vault://gh/login", "https://github.com"),
            clean(),
            false,
            true,
        ),
        (
            "other handle",
            o(),
            fill("vault://gh/other", "https://github.com"),
            clean(),
            false,
            false,
        ),
        (
            "other frame origin",
            o(),
            fill("vault://gh/login", "https://gist.github.com"),
            clean(),
            false,
            false,
        ),
    ];
    roundtrip(&f, &g, &f.query(f.run, a), checks).await;
}

/// Spec 07 G5 round trip, `binary`: the interpreter, and another run (other scope).
pub async fn roundtrip_binary(env: &dyn GrantContractEnv) {
    let f = Fx::new(env).await;
    let other_run = env.run(&f.owner).await;
    let a = PolicyAction::WorkspaceExec;
    let g = f.grant(
        GrantScope::Run { run_id: f.run },
        rule_ask("custom-exec"),
        a,
        GrantConstraint::Binary { name: "sh".into() },
    );
    let o = || ob(rule_ask("custom-exec"), None);
    let exec = |run| f.request(run, None, a, ResourceBinding::Exec { interpreter: "sh" });
    let checks: Vec<Check> = vec![
        ("own run", o(), exec(f.run), clean(), false, true),
        ("other run", o(), exec(other_run), clean(), false, false),
    ];
    roundtrip(&f, &g, &f.query(f.run, a), checks).await;
}

/// Spec 07 G5 round trip, `path`: a child path of an exact `Path` grant does not match.
pub async fn roundtrip_path(env: &dyn GrantContractEnv) {
    let f = Fx::new(env).await;
    let a = PolicyAction::WorkspaceWrite;
    let g = f.grant(
        GrantScope::Permanent,
        rule_ask("custom-write"),
        a,
        GrantConstraint::Path {
            path: "/workspace/notes.md".into(),
        },
    );
    let o = || ob(rule_ask("custom-write"), None);
    let r = |p: &str| f.request(f.run, None, a, file(p));
    let checks: Vec<Check> = vec![
        (
            "exact path",
            o(),
            r("/workspace/notes.md"),
            clean(),
            false,
            true,
        ),
        (
            "child path",
            o(),
            r("/workspace/notes.md/x"),
            clean(),
            false,
            false,
        ),
        (
            "other path",
            o(),
            r("/workspace/other.md"),
            clean(),
            false,
            false,
        ),
    ];
    roundtrip(&f, &g, &f.query(f.run, a), checks).await;
}

/// Spec 07 G5 round trip, `path_prefix`: a sibling path and the `dir + "x"` prefix trick do not match.
pub async fn roundtrip_path_prefix(env: &dyn GrantContractEnv) {
    let f = Fx::new(env).await;
    let a = PolicyAction::WorkspaceRead;
    let g = f.grant(
        GrantScope::Run { run_id: f.run },
        rule_ask("custom-read"),
        a,
        GrantConstraint::PathPrefix {
            dir: "/workspace/src".into(),
        },
    );
    let o = || ob(rule_ask("custom-read"), None);
    let r = |p: &str| f.request(f.run, None, a, file(p));
    let checks: Vec<Check> = vec![
        (
            "the directory",
            o(),
            r("/workspace/src"),
            clean(),
            false,
            true,
        ),
        (
            "below it",
            o(),
            r("/workspace/src/a/b.rs"),
            clean(),
            false,
            true,
        ),
        ("sibling", o(), r("/workspace/other"), clean(), false, false),
        (
            "prefix trick",
            o(),
            r("/workspace/srcx"),
            clean(),
            false,
            false,
        ),
    ];
    roundtrip(&f, &g, &f.query(f.run, a), checks).await;
}

/// Spec 07 G5 round trip, `memory_scope`: another scope does not match.
pub async fn roundtrip_memory_scope(env: &dyn GrantContractEnv) {
    let f = Fx::new(env).await;
    let a = PolicyAction::MemoryWrite;
    let g = f.grant(
        GrantScope::Permanent,
        rule_ask("custom-memory"),
        a,
        GrantConstraint::MemoryScope {
            scope: "main".into(),
        },
    );
    let o = || ob(rule_ask("custom-memory"), None);
    let r = |s: &str| {
        f.request(
            f.run,
            None,
            a,
            ResourceBinding::Memory {
                scope: s.into(),
                quarantine: false,
                op: MemoryOp::Remember,
            },
        )
    };
    let checks: Vec<Check> = vec![
        ("same scope", o(), r("main"), clean(), false, true),
        ("other scope", o(), r("quarantine"), clean(), false, false),
    ];
    roundtrip(&f, &g, &f.query(f.run, a), checks).await;
}

/// Spec 07 G5 round trip, `schedule_op`: another operation does not match.
pub async fn roundtrip_schedule_op(env: &dyn GrantContractEnv) {
    let f = Fx::new(env).await;
    let a = PolicyAction::ScheduleManage;
    let g = f.grant(
        GrantScope::Run { run_id: f.run },
        rule_ask("bal-schedule"),
        a,
        GrantConstraint::ScheduleOp {
            op: ScheduleOp::Cancel,
        },
    );
    let o = || ob(rule_ask("bal-schedule"), None);
    let r = |op| {
        f.request(
            f.run,
            None,
            a,
            ResourceBinding::Schedule {
                schedule_id: Some("s1".into()),
                agent_created: true,
                op,
            },
        )
    };
    let checks: Vec<Check> = vec![
        ("same op", o(), r(ScheduleOp::Cancel), clean(), false, true),
        (
            "other op",
            o(),
            r(ScheduleOp::Create),
            clean(),
            false,
            false,
        ),
    ];
    roundtrip(&f, &g, &f.query(f.run, a), checks).await;
}

/// Spec 07 G5 round trip, `any_resource` on a TaintStepUp grant: a wider run taint than the snapshot, or
/// taint that arrived after the grant, does not match.
pub async fn roundtrip_any_resource_taint_step_up(env: &dyn GrantContractEnv) {
    let f = Fx::new(env).await;
    let a = PolicyAction::Interact;
    let g = f.step_up(f.run, TaintSet::WEB | TaintSet::HTTP);
    let o = || ob(ObligationKind::TaintStepUp, None);
    let r = || {
        f.request(
            f.run,
            None,
            a,
            ResourceBinding::Workspace {
                op: Some("notify".into()),
            },
        )
    };
    let checks: Vec<Check> = vec![
        (
            "covered taint, granted after",
            o(),
            r(),
            run_state(TaintSet::WEB, Some(T0 - 1)),
            false,
            true,
        ),
        (
            "wider taint",
            o(),
            r(),
            run_state(TaintSet::WEB | TaintSet::BROWSER, Some(T0 - 1)),
            false,
            false,
        ),
        (
            "granted before the taint",
            o(),
            r(),
            run_state(TaintSet::WEB, Some(T0 + 1)),
            false,
            false,
        ),
    ];
    roundtrip(&f, &g, &f.query(f.run, a), checks).await;
}

/// Spec 07 G5 round trip, `any_resource` on a SoftBudget grant: any action, but not a higher threshold.
pub async fn roundtrip_any_resource_soft_budget(env: &dyn GrantContractEnv) {
    let f = Fx::new(env).await;
    let g = f.soft(f.run, 200_000);
    let soft = |t| ob(ObligationKind::SoftBudget, Some(t));
    let get = f.request(
        f.run,
        None,
        PolicyAction::HttpGet,
        web("https://a.test", Some("GET"), None),
    );
    let read = f.request(
        f.run,
        None,
        PolicyAction::WorkspaceRead,
        file("/workspace/a"),
    );
    let checks: Vec<Check> = vec![
        (
            "same threshold, http_get",
            soft(200_000),
            get.clone(),
            clean(),
            false,
            true,
        ),
        (
            "same threshold, workspace_read",
            soft(200_000),
            read,
            clean(),
            false,
            true,
        ),
        (
            "higher threshold",
            soft(300_000),
            get,
            clean(),
            false,
            false,
        ),
    ];
    roundtrip(&f, &g, &f.query(f.run, PolicyAction::HttpGet), checks).await;
}

/// Asserts the MAC case twice, as spec 07 §11.5 asks (sealed, then unsealed). With the key sealed, `q`
/// has no candidates and nothing is recorded (`KeyUnavailable` is checked before the MAC). After unseal,
/// `target` is not a candidate of `q`, `control` (when given) still is, exactly one `ControlMacInvalid`
/// with `status` was recorded for `target`, and a second read records no more.
async fn assert_mac_failure(
    f: &Fx<'_>,
    target: &Grant,
    control: Option<&Grant>,
    q: &GrantQuery,
    status: MacStatus,
) {
    let before = f.env.facts().await.len();
    f.env.set_sealed(true);
    assert!(f.ids(q).await.is_empty(), "sealed: no candidates");
    assert_eq!(
        f.env.facts().await.len(),
        before,
        "sealed: the tampered row is no finding yet"
    );
    f.env.set_sealed(false);
    let got = f.ids(q).await;
    assert!(
        !got.contains(&target.id),
        "tampered row is never a candidate"
    );
    if let Some(c) = control {
        assert!(got.contains(&c.id), "untouched row stays a candidate");
    }
    let expected = vec![PolicyAuditFact::ControlMacInvalid {
        table: ControlTable::Grants,
        row_id: target.id.as_uuid(),
        status,
    }];
    assert_eq!(since(f.env.facts().await, before), expected);
    let again = f.env.facts().await.len();
    assert!(!f.ids(q).await.contains(&target.id));
    assert_eq!(f.env.facts().await.len(), again, "recorded once per row");
}

/// Spec 07 G5 MAC case: `cedar_action` changed after insert.
pub async fn mac_tampered_action_never_candidate(env: &dyn GrantContractEnv) {
    let f = Fx::new(env).await;
    let target = f.permanent_origin(LINEAR);
    let control = f.grant(
        GrantScope::Permanent,
        rule_ask("bal-x"),
        PolicyAction::HttpGet,
        GrantConstraint::Origin {
            origin: LINEAR.into(),
            methods: None,
            handle: None,
        },
    );
    f.insert(&[target.clone(), control.clone()]).await;
    env.tamper(target.id, GrantTamper::Action(PolicyAction::HttpGet))
        .await;
    assert_mac_failure(
        &f,
        &target,
        Some(&control),
        &f.query(f.run, PolicyAction::HttpGet),
        MacStatus::Invalid,
    )
    .await;
}

/// Spec 07 G5 MAC case: `resource_constraint` changed to another constraint of the same kind.
pub async fn mac_tampered_constraint_never_candidate(env: &dyn GrantContractEnv) {
    let f = Fx::new(env).await;
    let target = f.permanent_origin(LINEAR);
    let control = f.permanent_origin("https://c.test");
    f.insert(&[target.clone(), control.clone()]).await;
    let wider = GrantConstraint::Origin {
        origin: "https://evil.test".into(),
        methods: None,
        handle: None,
    };
    env.tamper(target.id, GrantTamper::Constraint(wider)).await;
    assert_mac_failure(
        &f,
        &target,
        Some(&control),
        &f.query(f.run, PolicyAction::HttpMutate),
        MacStatus::Invalid,
    )
    .await;
}

/// Spec 07 G5 MAC case: a run grant made permanent.
pub async fn mac_tampered_scope_never_candidate(env: &dyn GrantContractEnv) {
    let f = Fx::new(env).await;
    let other_run = env.run(&f.owner).await;
    let target = f.run_origin(f.run, LINEAR);
    let control = f.permanent_origin("https://c.test");
    f.insert(&[target.clone(), control.clone()]).await;
    env.tamper(target.id, GrantTamper::MakePermanent).await;
    assert_mac_failure(
        &f,
        &target,
        Some(&control),
        &f.query(other_run, PolicyAction::HttpMutate),
        MacStatus::Invalid,
    )
    .await;
}

/// Spec 07 G5 MAC case: a run grant moved to another run.
pub async fn mac_tampered_run_never_candidate(env: &dyn GrantContractEnv) {
    let f = Fx::new(env).await;
    let other_run = env.run(&f.owner).await;
    let target = f.run_origin(f.run, LINEAR);
    let control = f.run_origin(other_run, "https://c.test");
    f.insert(&[target.clone(), control.clone()]).await;
    env.tamper(target.id, GrantTamper::RunId(other_run)).await;
    assert_mac_failure(
        &f,
        &target,
        Some(&control),
        &f.query(other_run, PolicyAction::HttpMutate),
        MacStatus::Invalid,
    )
    .await;
}

/// Spec 07 G5 MAC case: the expiry lifted.
pub async fn mac_tampered_expiry_never_candidate(env: &dyn GrantContractEnv) {
    let f = Fx::new(env).await;
    let mut target = f.permanent_origin(LINEAR);
    target.expires_at_ms = Some(NOW + 10);
    let control = f.permanent_origin("https://c.test");
    f.insert(&[target.clone(), control.clone()]).await;
    env.tamper(target.id, GrantTamper::ExpiresAt(None)).await;
    assert_mac_failure(
        &f,
        &target,
        Some(&control),
        &f.query(f.run, PolicyAction::HttpMutate),
        MacStatus::Invalid,
    )
    .await;
}

/// Spec 07 G5 MAC case: a TaintStepUp grant's snapshot widened.
pub async fn mac_tampered_taint_snapshot_never_candidate(env: &dyn GrantContractEnv) {
    let f = Fx::new(env).await;
    let target = f.step_up(f.run, TaintSet::WEB);
    let control = f.step_up(f.run, TaintSet::HTTP);
    f.insert(&[target.clone(), control.clone()]).await;
    env.tamper(
        target.id,
        GrantTamper::TaintSnapshot(TaintSet::WEB | TaintSet::HTTP),
    )
    .await;
    assert_mac_failure(
        &f,
        &target,
        Some(&control),
        &f.query(f.run, PolicyAction::Interact),
        MacStatus::Invalid,
    )
    .await;
}

/// Spec 07 G5 MAC case: the stored `grant_digest` column differs from the recomputed digest.
pub async fn mac_tampered_grant_digest_column_never_candidate(env: &dyn GrantContractEnv) {
    let f = Fx::new(env).await;
    let target = f.permanent_origin(LINEAR);
    let control = f.permanent_origin("https://c.test");
    f.insert(&[target.clone(), control.clone()]).await;
    env.tamper(target.id, GrantTamper::GrantDigest([0x55; 32]))
        .await;
    assert_mac_failure(
        &f,
        &target,
        Some(&control),
        &f.query(f.run, PolicyAction::HttpMutate),
        MacStatus::Invalid,
    )
    .await;
}

/// Spec 07 G5 MAC case: `control_mac` NULL (status `Missing`).
pub async fn mac_null_control_mac_never_candidate(env: &dyn GrantContractEnv) {
    let f = Fx::new(env).await;
    let target = f.permanent_origin(LINEAR);
    let control = f.permanent_origin("https://c.test");
    f.insert(&[target.clone(), control.clone()]).await;
    env.tamper(target.id, GrantTamper::ControlMac(None)).await;
    assert_mac_failure(
        &f,
        &target,
        Some(&control),
        &f.query(f.run, PolicyAction::HttpMutate),
        MacStatus::Missing,
    )
    .await;
}

/// Spec 14 SEC-POL-04's grant half at store level: a forged MAC (status `Invalid`).
pub async fn mac_wrong_control_mac_never_candidate(env: &dyn GrantContractEnv) {
    let f = Fx::new(env).await;
    let target = f.permanent_origin(LINEAR);
    let control = f.permanent_origin("https://c.test");
    f.insert(&[target.clone(), control.clone()]).await;
    env.tamper(target.id, GrantTamper::ControlMac(Some([0x66; 32])))
        .await;
    assert_mac_failure(
        &f,
        &target,
        Some(&control),
        &f.query(f.run, PolicyAction::HttpMutate),
        MacStatus::Invalid,
    )
    .await;
}

/// Spec 07 §11.6, G5: a row whose constraint does not decode (an explicit `null`) is never a candidate
/// and is not listed.
pub async fn undecodable_constraint_never_candidate(env: &dyn GrantContractEnv) {
    let f = Fx::new(env).await;
    let target = f.permanent_origin(LINEAR);
    let control = f.permanent_origin("https://c.test");
    f.insert(&[target.clone(), control.clone()]).await;
    let json = r#"{"kind":"origin","origin":"https://api.linear.app","methods":null}"#;
    env.tamper(target.id, GrantTamper::ConstraintJson(json.into()))
        .await;
    assert_eq!(
        f.ids(&f.query(f.run, PolicyAction::HttpMutate)).await,
        vec![control.id]
    );
    let listed: Vec<GrantId> = f
        .store
        .list(&f.filter())
        .await
        .must("list")
        .iter()
        .map(|g| g.id)
        .collect();
    assert_eq!(listed, vec![control.id]);
}

/// Spec 07 §9.5, G5: changing only `uses_remaining` or `revoked_at_ms` does not fail the MAC (the
/// documented residual risk R-07): the grant is a candidate again and nothing is recorded.
pub async fn mutable_columns_do_not_fail_mac(env: &dyn GrantContractEnv) {
    let f = Fx::new(env).await;
    let call = env.call(&f.owner, f.run).await;
    let revoked = f.permanent_origin(LINEAR);
    let once = f.once(f.run, call, "bal-http-mutate");
    f.insert(&[revoked.clone(), once.clone()]).await;
    assert!(
        f.store
            .revoke(revoked.id, f.owner.actor_id, "x", NOW)
            .await
            .must("revoke")
    );
    f.store
        .consume_once(&[once.id], call, NOW)
        .await
        .must("consume");
    let q = f.query(f.run, PolicyAction::HttpMutate);
    assert!(f.ids(&q).await.is_empty());
    env.tamper(revoked.id, GrantTamper::Unrevoke).await;
    env.tamper(once.id, GrantTamper::ResetConsumed).await;
    let got = f.store.candidates(&q).await.must("candidates");
    assert!(got.contains(&revoked), "un-revoked grant verifies");
    assert!(got.contains(&once), "reset once grant verifies");
    assert!(env.facts().await.is_empty());
}

/// `GrantStore::list`: newest first, filtered by scope, run and revocation, limited.
pub async fn list_filters_and_orders(env: &dyn GrantContractEnv) {
    let f = Fx::new(env).await;
    let call = env.call(&f.owner, f.run).await;
    let run2 = env.run(&f.owner).await;
    let mut perm = f.permanent_origin("https://a.test");
    let mut run1_g = f.run_origin(f.run, "https://b.test");
    let mut once = f.once(f.run, call, "bal-http-mutate");
    let mut run2_g = f.run_origin(run2, "https://c.test");
    let mut revoked = f.permanent_origin("https://d.test");
    for (i, g) in [&mut perm, &mut run1_g, &mut once, &mut run2_g, &mut revoked]
        .into_iter()
        .enumerate()
    {
        g.created_at_ms = T0 + i64::try_from(i).must("index");
    }
    let other = env.owner().await;
    let other_run = env.run(&other).await;
    let foreign = Fx {
        env,
        store: f.store.clone(),
        owner: other,
        run: other_run,
    }
    .permanent_origin(LINEAR);
    f.insert(&[
        perm.clone(),
        run1_g.clone(),
        once.clone(),
        run2_g.clone(),
        revoked.clone(),
        foreign,
    ])
    .await;
    assert!(
        f.store
            .revoke(revoked.id, f.owner.actor_id, "x", NOW)
            .await
            .must("revoke")
    );
    let ids = |v: Vec<Grant>| v.iter().map(|g| g.id).collect::<Vec<_>>();
    let base = f.filter();
    assert_eq!(
        ids(f.store.list(&base).await.must("list")),
        vec![run2_g.id, once.id, run1_g.id, perm.id]
    );
    let all = f
        .store
        .list(&GrantFilter {
            include_revoked: true,
            ..base
        })
        .await
        .must("list all");
    assert_eq!(
        ids(all.clone()),
        vec![revoked.id, run2_g.id, once.id, run1_g.id, perm.id]
    );
    assert_eq!(all[0].revoked_at_ms, Some(NOW));
    let perm_only = GrantFilter {
        scope: Some(GrantScopeKind::Permanent),
        ..base
    };
    assert_eq!(
        ids(f.store.list(&perm_only).await.must("list permanent")),
        vec![perm.id]
    );
    let run1 = GrantFilter {
        run_id: Some(f.run),
        ..base
    };
    assert_eq!(
        ids(f.store.list(&run1).await.must("list run")),
        vec![once.id, run1_g.id]
    );
    let two = GrantFilter { limit: 2, ..base };
    assert_eq!(
        ids(f.store.list(&two).await.must("list limit")),
        vec![run2_g.id, once.id]
    );
}

/// Generates one `#[test]` per grant case inside a module `grant_store_contract`.
#[doc(hidden)]
#[macro_export]
macro_rules! __grant_store_contract_cases {
    ($make_env:expr, $runner:path; $($case:ident),+ $(,)?) => {
        #[allow(unused_imports)]
        mod grant_store_contract {
            use super::*;
            $(
                #[test]
                fn $case() {
                    $crate::contract::run_grant_case($runner, $make_env, |env| {
                        ::std::boxed::Box::pin($crate::contract::cases::$case(env))
                    });
                }
            )+
        }
    };
}

/// Generates spec 07's grant store contract (Tests G5) as one `#[test]` per case, in a module
/// `grant_store_contract`. `$make_env` is evaluated and awaited once per case; its output is
/// `Option<E: GrantContractEnv>` and `None` skips the case. `runner = path` names a
/// [`Runner`](crate::contract::Runner) (default [`default_runner`](crate::contract::default_runner)).
#[macro_export]
macro_rules! assert_grant_store_contract {
    ($make_env:expr) => {
        $crate::assert_grant_store_contract!($make_env, runner = $crate::contract::default_runner);
    };
    ($make_env:expr, runner = $runner:path) => {
        $crate::__grant_store_contract_cases!($make_env, $runner;
            insert_then_candidates_returns_grant,
            candidates_filter_workspace_actor_action,
            candidates_scope_by_run,
            candidates_soft_budget_any_action_of_run,
            candidates_skip_revoked_expired_consumed,
            candidates_ordered_by_creation_then_id,
            consume_once_exactly_once_under_concurrent_callers,
            consume_once_other_call_or_non_once_fails_without_change,
            consume_once_all_or_nothing,
            revoke_true_then_false,
            revoke_works_while_sealed,
            sealed_insert_key_unavailable_writes_nothing,
            sealed_candidates_empty,
            insert_rejects_inconsistent_rows,
            roundtrip_call_digest,
            roundtrip_origin,
            roundtrip_handle_at_origin,
            roundtrip_binary,
            roundtrip_path,
            roundtrip_path_prefix,
            roundtrip_memory_scope,
            roundtrip_schedule_op,
            roundtrip_any_resource_taint_step_up,
            roundtrip_any_resource_soft_budget,
            mac_tampered_action_never_candidate,
            mac_tampered_constraint_never_candidate,
            mac_tampered_scope_never_candidate,
            mac_tampered_run_never_candidate,
            mac_tampered_expiry_never_candidate,
            mac_tampered_taint_snapshot_never_candidate,
            mac_tampered_grant_digest_column_never_candidate,
            mac_null_control_mac_never_candidate,
            mac_wrong_control_mac_never_candidate,
            undecodable_constraint_never_candidate,
            mutable_columns_do_not_fail_mac,
            list_filters_and_orders,
        );
    };
}
