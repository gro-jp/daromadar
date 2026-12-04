//! Grant matching: when a grant discharges an obligation (spec 07 §11.2, rules 1 to 9).

use crate::grants::{Grant, GrantConstraint, GrantScope};
use crate::request::{EvalInput, NormOrigin, PolicyRequest, ResourceBinding};
use crate::vocab::{Obligation, ObligationKind};

/// `true` iff grant `g` discharges obligation `ob` for evaluation input `inp` (spec 07 §11.2):
///
/// 1. same workspace and actor;
/// 2. same action (skipped for `SoftBudget`, §11.3);
/// 3. same obligation kind (for `RuleAsk`, the same rule id);
/// 4. not revoked, and `now_ms < expires_at_ms` when it expires;
/// 5. scope: `Run` → same run; `Once` → same run, the same call, and only in the re-check before
///    execution (`inp.execution_recheck`); `Permanent` → always;
/// 6. `uses_remaining != Some(0)`;
/// 7. the constraint matches the binding (an `Origin` / `HandleAtOrigin` constraint with origin `null`
///    never matches; `AnyResource` covers the `Workspace` resource type, or any type for `SoftBudget`);
/// 8. `TaintStepUp`: the run is tainted, the grant was created at or after `tainted_at_ms`, and the run's
///    taint is a subset of the grant's snapshot;
/// 9. `SoftBudget`: the grant's threshold is at least the obligation's.
pub fn matches(g: &Grant, ob: &Obligation, inp: &EvalInput<'_>) -> bool {
    let req = inp.request;
    let soft_budget = matches!(ob.kind, ObligationKind::SoftBudget);
    // Rule 1.
    if g.workspace_id != req.workspace_id || g.actor_id != req.actor_id {
        return false;
    }
    // Rule 2.
    if !soft_budget && g.action != req.action {
        return false;
    }
    // Rule 3.
    if g.obligation != ob.kind {
        return false;
    }
    // Rule 4.
    if g.revoked_at_ms.is_some() || g.expires_at_ms.is_some_and(|e| inp.now_ms >= e) {
        return false;
    }
    // Rule 5.
    let scope_ok = match g.scope {
        GrantScope::Run { run_id } => run_id == req.run_id,
        GrantScope::Once { run_id, call_id } => {
            run_id == req.run_id && req.call_id == Some(call_id) && inp.execution_recheck
        }
        GrantScope::Permanent => true,
    };
    if !scope_ok {
        return false;
    }
    // Rule 6.
    if g.uses_remaining == Some(0) {
        return false;
    }
    // Rule 7.
    if !constraint_matches(&g.constraint, req, soft_budget) {
        return false;
    }
    match ob.kind {
        // Rule 8.
        ObligationKind::TaintStepUp => {
            let run = inp.run;
            run.tainted_at_ms.is_some_and(|t| g.created_at_ms >= t)
                && g.taint_snapshot.is_some_and(|s| s.contains(run.taint))
        }
        // Rule 9.
        ObligationKind::SoftBudget => match (g.soft_threshold, ob.soft_threshold) {
            (Some(granted), Some(needed)) => granted >= needed,
            _ => false,
        },
        ObligationKind::RuleAsk { .. } => true,
    }
}

/// Rule 7: the constraint against the request's binding.
fn constraint_matches(c: &GrantConstraint, req: &PolicyRequest, soft_budget: bool) -> bool {
    let b = &req.binding;
    match c {
        GrantConstraint::CallDigest(d) => req.call_digest == Some(*d),
        GrantConstraint::Origin {
            origin,
            methods,
            handle,
        } => {
            let (target, method, used_handle) = match b {
                ResourceBinding::Web {
                    origin,
                    method,
                    vault_handle,
                    ..
                } => (
                    origin,
                    method.as_deref(),
                    vault_handle.as_ref().map(|h| h.handle.as_str()),
                ),
                ResourceBinding::Connection { origin, method, .. } => {
                    (origin, method.as_deref(), None)
                }
                _ => return false,
            };
            same_origin(origin, target)
                && methods
                    .as_ref()
                    .is_none_or(|set| method.is_some_and(|m| set.contains(m)))
                && handle.as_deref() == used_handle
        }
        GrantConstraint::HandleAtOrigin { handle, origin } => match b {
            ResourceBinding::SecretFill {
                handle: used,
                frame_origin,
            } => used.handle == *handle && same_origin(origin, frame_origin),
            _ => false,
        },
        GrantConstraint::Binary { name } => {
            matches!(b, ResourceBinding::Exec { interpreter } if *interpreter == name.as_str())
        }
        GrantConstraint::Path { path } => {
            matches!(b, ResourceBinding::File { path: p } if p == path)
        }
        GrantConstraint::PathPrefix { dir } => match b {
            ResourceBinding::File { path } => {
                path == dir
                    || path
                        .strip_prefix(dir.as_str())
                        .is_some_and(|rest| rest.starts_with('/'))
            }
            _ => false,
        },
        GrantConstraint::MemoryScope { scope } => {
            matches!(b, ResourceBinding::Memory { scope: s, .. } if s == scope)
        }
        GrantConstraint::ScheduleOp { op } => {
            matches!(b, ResourceBinding::Schedule { op: o, .. } if o == op)
        }
        GrantConstraint::AnyResource => soft_budget || b.is_workspace_resource(),
    }
}

/// Equal normalised origins; the opaque origin `null` never matches (spec 07 §4.2).
fn same_origin(granted: &str, target: &NormOrigin) -> bool {
    granted != NormOrigin::NULL && !target.is_null() && granted == target.as_str()
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use daromadar_types::{
        ActorId, ApprovalId, CallId, GrantId, RunId, TaintSet, TriggerOrigin, WorkspaceId,
    };

    use super::*;
    use crate::action::PolicyAction;
    use crate::budget::BudgetView;
    use crate::request::ScheduleOp;
    use crate::request::{HandleView, MemoryOp, RunPolicyState};
    use crate::vocab::PolicyHash;

    const NOW: i64 = 10_000;

    fn id(n: u128) -> uuid::Uuid {
        uuid::Uuid::from_u128(n)
    }

    fn ws() -> WorkspaceId {
        WorkspaceId::from_uuid(id(1))
    }
    fn actor() -> ActorId {
        ActorId::from_uuid(id(2))
    }
    fn run() -> RunId {
        RunId::from_uuid(id(3))
    }
    fn call() -> CallId {
        CallId::from_uuid(id(4))
    }

    fn origin(s: &str) -> NormOrigin {
        NormOrigin::parse(s).unwrap()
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

    fn handle_view(h: &str) -> HandleView {
        HandleView {
            handle: h.to_owned(),
            namespace: "ns".into(),
            key: "k".into(),
            kind: "password".into(),
            pins: vec![],
            pin_match: true,
        }
    }

    fn req(action: PolicyAction, binding: ResourceBinding) -> PolicyRequest {
        PolicyRequest {
            workspace_id: ws(),
            actor_id: actor(),
            run_id: run(),
            turn_id: None,
            call_id: Some(call()),
            tool: None,
            action,
            binding,
            call_digest: Some([7; 32]),
            provider: None,
        }
    }

    fn run_state(taint: TaintSet, tainted_at: Option<i64>) -> RunPolicyState {
        RunPolicyState {
            trigger_origin: TriggerOrigin::Interactive,
            taint,
            tainted_at_ms: tainted_at,
            trusted_origins: BTreeSet::new(),
            workspace_origins: BTreeSet::new(),
        }
    }

    fn rule_ask(rule: &str) -> Obligation {
        Obligation {
            kind: ObligationKind::RuleAsk {
                rule_id: rule.into(),
            },
            reason: "r".into(),
            soft_threshold: None,
        }
    }

    fn grant(action: PolicyAction, constraint: GrantConstraint) -> Grant {
        Grant {
            id: GrantId::from_uuid(id(9)),
            workspace_id: ws(),
            actor_id: actor(),
            scope: GrantScope::Permanent,
            obligation: ObligationKind::RuleAsk {
                rule_id: "bal-x".into(),
            },
            action,
            constraint,
            soft_threshold: None,
            taint_snapshot: None,
            uses_remaining: None,
            created_from_approval: ApprovalId::from_uuid(id(10)),
            created_by: actor(),
            created_at_ms: 5_000,
            expires_at_ms: None,
            revoked_at_ms: None,
            policy_hash_at_creation: PolicyHash([0; 32]),
        }
    }

    fn check(
        g: &Grant,
        ob: &Obligation,
        r: &PolicyRequest,
        run: &RunPolicyState,
        recheck: bool,
    ) -> bool {
        let budget = BudgetView::default();
        let inp = EvalInput {
            request: r,
            run,
            budget: &budget,
            grants: std::slice::from_ref(g),
            now_ms: NOW,
            execution_recheck: recheck,
        };
        matches(g, ob, &inp)
    }

    fn clean() -> RunPolicyState {
        run_state(TaintSet::EMPTY, None)
    }

    fn origin_grant() -> Grant {
        grant(
            PolicyAction::HttpMutate,
            GrantConstraint::Origin {
                origin: "https://api.linear.app".into(),
                methods: Some(BTreeSet::from(["POST".to_owned()])),
                handle: None,
            },
        )
    }

    #[test]
    fn rules_1_to_4_identity_action_kind_liveness() {
        let g = origin_grant();
        let ob = rule_ask("bal-x");
        let r = req(
            PolicyAction::HttpMutate,
            web("https://api.linear.app", Some("POST"), None),
        );
        assert!(check(&g, &ob, &r, &clean(), false));
        // Rule 1.
        let other_ws = Grant {
            workspace_id: WorkspaceId::from_uuid(id(99)),
            ..g.clone()
        };
        assert!(!check(&other_ws, &ob, &r, &clean(), false));
        let other_actor = Grant {
            actor_id: ActorId::from_uuid(id(99)),
            ..g.clone()
        };
        assert!(!check(&other_actor, &ob, &r, &clean(), false));
        // Rule 2.
        let r_get = req(
            PolicyAction::HttpGet,
            web("https://api.linear.app", Some("POST"), None),
        );
        assert!(!check(&g, &ob, &r_get, &clean(), false));
        // Rule 3.
        assert!(!check(&g, &rule_ask("bal-other"), &r, &clean(), false));
        let step_up = Obligation {
            kind: ObligationKind::TaintStepUp,
            reason: "r".into(),
            soft_threshold: None,
        };
        assert!(!check(&g, &step_up, &r, &clean(), false));
        // Rule 4: revoked; expiry boundary (now < e).
        let revoked = Grant {
            revoked_at_ms: Some(1),
            ..g.clone()
        };
        assert!(!check(&revoked, &ob, &r, &clean(), false));
        let expires_now = Grant {
            expires_at_ms: Some(NOW),
            ..g.clone()
        };
        assert!(!check(&expires_now, &ob, &r, &clean(), false));
        let expires_later = Grant {
            expires_at_ms: Some(NOW + 1),
            ..g
        };
        assert!(check(&expires_later, &ob, &r, &clean(), false));
    }

    #[test]
    fn rules_5_and_6_scope_and_uses() {
        let r = req(
            PolicyAction::HttpMutate,
            web("https://api.linear.app", Some("POST"), None),
        );
        let ob = rule_ask("bal-x");
        let run_grant = Grant {
            scope: GrantScope::Run { run_id: run() },
            ..origin_grant()
        };
        assert!(check(&run_grant, &ob, &r, &clean(), false));
        let other_run = Grant {
            scope: GrantScope::Run {
                run_id: RunId::from_uuid(id(99)),
            },
            ..origin_grant()
        };
        assert!(!check(&other_run, &ob, &r, &clean(), false));

        let once = Grant {
            scope: GrantScope::Once {
                run_id: run(),
                call_id: call(),
            },
            constraint: GrantConstraint::CallDigest([7; 32]),
            uses_remaining: Some(1),
            ..origin_grant()
        };
        // Only in the re-check before execution, only for its own call, only with its digest.
        assert!(check(&once, &ob, &r, &clean(), true));
        assert!(!check(&once, &ob, &r, &clean(), false));
        let sibling = PolicyRequest {
            call_id: Some(CallId::from_uuid(id(98))),
            ..r.clone()
        };
        assert!(!check(&once, &ob, &sibling, &clean(), true));
        let other_digest = PolicyRequest {
            call_digest: Some([8; 32]),
            ..r.clone()
        };
        assert!(!check(&once, &ob, &other_digest, &clean(), true));
        let other_run_once = Grant {
            scope: GrantScope::Once {
                run_id: RunId::from_uuid(id(99)),
                call_id: call(),
            },
            ..once.clone()
        };
        assert!(!check(&other_run_once, &ob, &r, &clean(), true));
        // Rule 6.
        let consumed = Grant {
            uses_remaining: Some(0),
            ..once
        };
        assert!(!check(&consumed, &ob, &r, &clean(), true));
    }

    #[test]
    fn rule_7_origin_methods_and_handle() {
        let ob = rule_ask("bal-x");
        let g = grant(
            PolicyAction::HttpMutate,
            GrantConstraint::Origin {
                origin: "https://api.github.com".into(),
                methods: Some(BTreeSet::from(["POST".to_owned(), "PUT".to_owned()])),
                handle: Some("vault://gh/token".into()),
            },
        );
        let a = PolicyAction::HttpMutate;
        let o = "https://api.github.com";
        assert!(check(
            &g,
            &ob,
            &req(a, web(o, Some("PUT"), Some("vault://gh/token"))),
            &clean(),
            false
        ));
        assert!(!check(
            &g,
            &ob,
            &req(a, web(o, Some("DELETE"), Some("vault://gh/token"))),
            &clean(),
            false
        ));
        assert!(!check(
            &g,
            &ob,
            &req(a, web(o, None, Some("vault://gh/token"))),
            &clean(),
            false
        ));
        assert!(!check(
            &g,
            &ob,
            &req(a, web(o, Some("PUT"), Some("vault://gh/other"))),
            &clean(),
            false
        ));
        assert!(!check(
            &g,
            &ob,
            &req(a, web(o, Some("PUT"), None)),
            &clean(),
            false
        ));
        assert!(!check(
            &g,
            &ob,
            &req(
                a,
                web("https://github.com", Some("PUT"), Some("vault://gh/token"))
            ),
            &clean(),
            false
        ));
        // methods None = any method; handle None matches only calls without a handle.
        let any = grant(
            a,
            GrantConstraint::Origin {
                origin: o.into(),
                methods: None,
                handle: None,
            },
        );
        assert!(check(
            &any,
            &ob,
            &req(a, web(o, Some("DELETE"), None)),
            &clean(),
            false
        ));
        assert!(!check(
            &any,
            &ob,
            &req(a, web(o, Some("DELETE"), Some("vault://gh/token"))),
            &clean(),
            false
        ));
        // A connection binding matches an Origin grant too (egress cards, spec 07 §11.3).
        let conn = ResourceBinding::Connection {
            origin: origin(o),
            ip: "203.0.114.1".parse().unwrap(),
            source: crate::request::ConnSource::Workspace,
            method: None,
            provider_origin: false,
            operator_allowlisted: false,
        };
        let egress = grant(
            PolicyAction::EgressConnect,
            GrantConstraint::Origin {
                origin: o.into(),
                methods: None,
                handle: None,
            },
        );
        assert!(check(
            &egress,
            &ob,
            &req(PolicyAction::EgressConnect, conn),
            &clean(),
            false
        ));
        // Other binding kinds never match an Origin grant.
        assert!(!check(
            &any,
            &ob,
            &req(a, ResourceBinding::Workspace { op: None }),
            &clean(),
            false
        ));
    }

    #[test]
    fn rule_7_null_origin_never_matches() {
        let ob = rule_ask("bal-x");
        let a = PolicyAction::BrowserRead;
        let null_grant = grant(
            a,
            GrantConstraint::Origin {
                origin: "null".into(),
                methods: None,
                handle: None,
            },
        );
        assert!(!check(
            &null_grant,
            &ob,
            &req(a, web("null", None, None)),
            &clean(),
            false
        ));
        let fill = ResourceBinding::SecretFill {
            handle: handle_view("vault://gh/login"),
            frame_origin: NormOrigin::null(),
        };
        let null_fill = grant(
            PolicyAction::BrowserSecretFill,
            GrantConstraint::HandleAtOrigin {
                handle: "vault://gh/login".into(),
                origin: "null".into(),
            },
        );
        assert!(!check(
            &null_fill,
            &ob,
            &req(PolicyAction::BrowserSecretFill, fill),
            &clean(),
            false
        ));
    }

    #[test]
    fn rule_7_other_constraints() {
        use GrantConstraint as C;
        use PolicyAction as A;
        use ResourceBinding as B;
        let fill = |h: &str, o: &str| B::SecretFill {
            handle: handle_view(h),
            frame_origin: origin(o),
        };
        let file = |p: &str| B::File { path: p.into() };
        let mem = |s: &str| B::Memory {
            scope: s.into(),
            quarantine: false,
            op: MemoryOp::Remember,
        };
        let sched = |op| B::Schedule {
            schedule_id: None,
            agent_created: true,
            op,
        };
        let hao = || C::HandleAtOrigin {
            handle: "vault://gh/login".into(),
            origin: "https://github.com".into(),
        };
        let path = || C::Path {
            path: "/workspace/notes.md".into(),
        };
        let prefix = || C::PathPrefix {
            dir: "/workspace/src".into(),
        };
        let scope = || C::MemoryScope {
            scope: "main".into(),
        };
        let cancel = || C::ScheduleOp {
            op: ScheduleOp::Cancel,
        };
        let sh = || C::Binary { name: "sh".into() };
        let bash = || C::Binary {
            name: "bash".into(),
        };
        let exec = || B::Exec { interpreter: "sh" };
        let cases: Vec<(A, C, B, bool)> = vec![
            (
                A::BrowserSecretFill,
                hao(),
                fill("vault://gh/login", "https://github.com"),
                true,
            ),
            (
                A::BrowserSecretFill,
                hao(),
                fill("vault://gh/other", "https://github.com"),
                false,
            ),
            (
                A::BrowserSecretFill,
                hao(),
                fill("vault://gh/login", "https://gist.github.com"),
                false,
            ),
            (A::WorkspaceExec, sh(), exec(), true),
            (A::WorkspaceExec, bash(), exec(), false),
            (A::WorkspaceWrite, path(), file("/workspace/notes.md"), true),
            (
                A::WorkspaceWrite,
                path(),
                file("/workspace/notes.md/x"),
                false,
            ),
            (A::WorkspaceWrite, prefix(), file("/workspace/src"), true),
            (
                A::WorkspaceWrite,
                prefix(),
                file("/workspace/src/a/b.rs"),
                true,
            ),
            (A::WorkspaceWrite, prefix(), file("/workspace/srcx"), false),
            (A::WorkspaceWrite, prefix(), file("/workspace"), false),
            (A::MemoryWrite, scope(), mem("main"), true),
            (A::MemoryWrite, scope(), mem("quarantine"), false),
            (A::ScheduleManage, cancel(), sched(ScheduleOp::Cancel), true),
            (
                A::ScheduleManage,
                cancel(),
                sched(ScheduleOp::Create),
                false,
            ),
            (
                A::Interact,
                C::AnyResource,
                B::Workspace {
                    op: Some("ask".into()),
                },
                true,
            ),
            (
                A::WorkspaceWrite,
                C::AnyResource,
                file("/workspace/a"),
                false,
            ),
            (
                A::WorkspaceWrite,
                C::CallDigest([7; 32]),
                file("/workspace/a"),
                true,
            ),
            // A constraint of one kind never matches another binding kind.
            (A::WorkspaceWrite, path(), mem("/workspace/notes.md"), false),
        ];
        let ob = rule_ask("bal-x");
        for (i, (action, constraint, binding, expected)) in cases.into_iter().enumerate() {
            let g = grant(action, constraint);
            assert_eq!(
                check(&g, &ob, &req(action, binding), &clean(), false),
                expected,
                "case {i}"
            );
        }
        // A CallDigest grant needs the request's digest.
        let digest = grant(A::WorkspaceWrite, C::CallDigest([7; 32]));
        let no_digest = PolicyRequest {
            call_digest: None,
            ..req(A::WorkspaceWrite, file("/workspace/a"))
        };
        assert!(!check(&digest, &ob, &no_digest, &clean(), false));
    }

    fn step_up_grant(snapshot: TaintSet, created_at: i64) -> Grant {
        Grant {
            scope: GrantScope::Run { run_id: run() },
            obligation: ObligationKind::TaintStepUp,
            taint_snapshot: Some(snapshot),
            created_at_ms: created_at,
            ..grant(PolicyAction::Interact, GrantConstraint::AnyResource)
        }
    }

    /// Spec 07 G3: taint-before-grant.
    #[test]
    fn rule_8_taint_step_up_needs_a_post_taint_grant_covering_the_taint() {
        let ob = Obligation {
            kind: ObligationKind::TaintStepUp,
            reason: "r".into(),
            soft_threshold: None,
        };
        let r = req(
            PolicyAction::Interact,
            ResourceBinding::Workspace { op: None },
        );
        let tainted = run_state(TaintSet::WEB | TaintSet::HTTP, Some(4_000));
        // Created after taint, snapshot covers it.
        assert!(check(
            &step_up_grant(TaintSet::WEB | TaintSet::HTTP, 4_000),
            &ob,
            &r,
            &tainted,
            false
        ));
        assert!(check(
            &step_up_grant(TaintSet::WEB | TaintSet::HTTP | TaintSet::BROWSER, 4_500),
            &ob,
            &r,
            &tainted,
            false
        ));
        // Created before taint.
        assert!(!check(
            &step_up_grant(TaintSet::WEB | TaintSet::HTTP, 3_999),
            &ob,
            &r,
            &tainted,
            false
        ));
        // Created after taint, but a new kind of taint arrived since (run taint ⊄ snapshot).
        let wider = run_state(
            TaintSet::WEB | TaintSet::HTTP | TaintSet::BROWSER,
            Some(4_000),
        );
        assert!(!check(
            &step_up_grant(TaintSet::WEB | TaintSet::HTTP, 4_500),
            &ob,
            &r,
            &wider,
            false
        ));
        // An untainted run never has a step-up grant matched.
        assert!(!check(
            &step_up_grant(TaintSet::WEB, 4_500),
            &ob,
            &r,
            &clean(),
            false
        ));
        // No snapshot stored: never matches.
        let no_snapshot = Grant {
            taint_snapshot: None,
            ..step_up_grant(TaintSet::WEB, 4_500)
        };
        assert!(!check(&no_snapshot, &ob, &r, &tainted, false));
    }

    #[test]
    fn rule_9_and_rule_2_skip_for_soft_budget() {
        let soft = |t: u64| Obligation {
            kind: ObligationKind::SoftBudget,
            reason: "r".into(),
            soft_threshold: Some(t),
        };
        let g = Grant {
            scope: GrantScope::Run { run_id: run() },
            obligation: ObligationKind::SoftBudget,
            soft_threshold: Some(200_000),
            ..grant(PolicyAction::HttpGet, GrantConstraint::AnyResource)
        };
        // Spec 07 G1's last sentence: one SoftBudget AnyResource run grant covers every action.
        let reqs = [
            req(
                PolicyAction::HttpGet,
                web("https://a.test", Some("GET"), None),
            ),
            req(
                PolicyAction::WorkspaceRead,
                ResourceBinding::File {
                    path: "/workspace/a".into(),
                },
            ),
            req(
                PolicyAction::MemoryRead,
                ResourceBinding::Memory {
                    scope: "main".into(),
                    quarantine: false,
                    op: MemoryOp::Recall,
                },
            ),
        ];
        for r in &reqs {
            assert!(check(&g, &soft(200_000), r, &clean(), false));
            assert!(check(&g, &soft(150_000), r, &clean(), false));
            assert!(!check(&g, &soft(300_000), r, &clean(), false));
        }
        let missing = Obligation {
            soft_threshold: None,
            ..soft(1)
        };
        assert!(!check(&g, &missing, &reqs[0], &clean(), false));
        let other_run = Grant {
            scope: GrantScope::Run {
                run_id: RunId::from_uuid(id(99)),
            },
            ..g
        };
        assert!(!check(
            &other_run,
            &soft(200_000),
            &reqs[0],
            &clean(),
            false
        ));
    }
}
