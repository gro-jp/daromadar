//! Engine tests (spec 07 Tests): E1 rows 1 to 17, 19 and 20, E3 to E6, E7's raw-Cedar half, S3's step-up and
//! ask cases, the tool-call half of `soft_threshold_acts_as_hard_until_m4_policy`, T2, the sealed hold and the
//! fail-closed construction rules of §4.3. The policies come from Cedar text through the crate-internal test
//! constructor (spec 07 Tests, placement); P1 is in `prop`.

use std::collections::BTreeSet;
use std::net::IpAddr;

use daromadar_types::{
    ActorId, ApprovalId, CallId, GrantId, ProviderId, RunId, TaintSet, TriggerOrigin, TurnId,
    WorkspaceId,
};

use super::*;
use crate::action::PolicyAction;
use crate::budget::BudgetView;
use crate::bundle::tests::snapshot_from_cedar;
use crate::config::PolicyConfig;
use crate::grants::{Grant, GrantConstraint, GrantScope};
use crate::request::{
    ConnSource, HandleView, MemoryOp, NormOrigin, PolicyRequest, ResourceBinding, RunPolicyState,
    ScheduleOp,
};
use crate::vocab::RuleOrigin;

mod prop;

pub(crate) const WS: u128 = 0x0190_a0a0_0000_7000_8000_0000_0000_0001;
pub(crate) const ACTOR: u128 = 0x0190_a0a0_0000_7000_8000_0000_0000_0002;
pub(crate) const RUN: u128 = 0x0190_a0a0_0000_7000_8000_0000_0000_0003;
pub(crate) const CALL: u128 = 0x0190_a0a0_0000_7000_8000_0000_0000_0004;
pub(crate) const DIGEST: [u8; 32] = [0x5a; 32];
pub(crate) const NOW: i64 = 10_000;
pub(crate) const TAINTED_AT: i64 = 5_000;

pub(crate) fn ws() -> WorkspaceId {
    WorkspaceId::from_uuid(uuid::Uuid::from_u128(WS))
}
pub(crate) fn actor() -> ActorId {
    ActorId::from_uuid(uuid::Uuid::from_u128(ACTOR))
}
pub(crate) fn run_id() -> RunId {
    RunId::from_uuid(uuid::Uuid::from_u128(RUN))
}
pub(crate) fn call_id() -> CallId {
    CallId::from_uuid(uuid::Uuid::from_u128(CALL))
}

/// A run with this trigger and taint (`tainted_at_ms` set iff tainted).
pub(crate) fn run_state(trigger: TriggerOrigin, taint: TaintSet) -> RunPolicyState {
    RunPolicyState {
        trigger_origin: trigger,
        taint,
        tainted_at_ms: (!taint.is_empty()).then_some(TAINTED_AT),
        trusted_origins: BTreeSet::new(),
        workspace_origins: BTreeSet::new(),
    }
}

pub(crate) fn clean() -> RunPolicyState {
    run_state(TriggerOrigin::Interactive, TaintSet::EMPTY)
}

pub(crate) fn tainted() -> RunPolicyState {
    run_state(TriggerOrigin::Interactive, TaintSet::WEB | TaintSet::HTTP)
}

pub(crate) fn origin(text: &str) -> NormOrigin {
    NormOrigin::parse(text).unwrap()
}

pub(crate) fn web(origin_text: &str, method: &str) -> ResourceBinding {
    ResourceBinding::Web {
        origin: origin(origin_text),
        method: Some(method.to_owned()),
        url_path: Some("/v1/items".into()),
        ip: None,
        operator_allowlisted: false,
        vault_handle: None,
        op: None,
        opens_destination: true,
    }
}

pub(crate) fn workspace(op: Option<&str>) -> ResourceBinding {
    ResourceBinding::Workspace {
        op: op.map(str::to_owned),
    }
}

/// A request of the fixed run and call for this action and binding.
pub(crate) fn request(action: PolicyAction, binding: ResourceBinding) -> PolicyRequest {
    PolicyRequest {
        workspace_id: ws(),
        actor_id: actor(),
        run_id: run_id(),
        turn_id: Some(TurnId::from_uuid(uuid::Uuid::from_u128(RUN + 0x10))),
        call_id: Some(call_id()),
        tool: Some(tool_for(action).to_owned()),
        action,
        binding,
        call_digest: Some(DIGEST),
        provider: Some(ProviderId::claude()),
    }
}

fn tool_for(action: PolicyAction) -> &'static str {
    match action {
        PolicyAction::Interact => "ask_user",
        PolicyAction::ArtifactRead => "artifact_read",
        PolicyAction::DevEffect => "dev_effect_append",
        PolicyAction::HttpGet | PolicyAction::HttpMutate => "http_request",
        PolicyAction::WorkspaceRead => "workspace_grep",
        PolicyAction::WorkspaceWrite => "workspace_write_file",
        PolicyAction::WorkspaceExec => "workspace_exec",
        PolicyAction::MemoryRead => "memory_recall",
        PolicyAction::MemoryWrite => "memory_remember",
        PolicyAction::ScheduleManage => "schedule_create",
        PolicyAction::ScheduleRead => "schedule_list",
        PolicyAction::VaultList => "vault_list_handles",
        PolicyAction::BrowserRead => "browser_navigate",
        PolicyAction::BrowserInteract => "browser_click",
        PolicyAction::BrowserSecretFill => "browser_fill_secret",
        PolicyAction::EgressConnect => "",
    }
}

/// A grant of the fixed workspace and actor, created at `NOW - 1000`, no expiry.
pub(crate) fn grant(
    n: u128,
    obligation: ObligationKind,
    action: PolicyAction,
    scope: GrantScope,
    constraint: GrantConstraint,
) -> Grant {
    Grant {
        id: GrantId::from_uuid(uuid::Uuid::from_u128(0x1000 + n)),
        workspace_id: ws(),
        actor_id: actor(),
        scope,
        obligation,
        action,
        constraint,
        soft_threshold: None,
        taint_snapshot: None,
        uses_remaining: None,
        created_from_approval: ApprovalId::from_uuid(uuid::Uuid::from_u128(0x2000 + n)),
        created_by: actor(),
        created_at_ms: NOW - 1_000,
        expires_at_ms: None,
        revoked_at_ms: None,
        policy_hash_at_creation: NO_POLICY_HASH,
    }
}

pub(crate) fn rule_ask(id: &str) -> ObligationKind {
    ObligationKind::RuleAsk {
        rule_id: id.to_owned(),
    }
}

/// A run-scoped grant for a rule's `@ask` on this action, constraint by binding kind.
pub(crate) fn run_grant(
    n: u128,
    rule: &str,
    action: PolicyAction,
    constraint: GrantConstraint,
) -> Grant {
    grant(
        n,
        rule_ask(rule),
        action,
        GrantScope::Run { run_id: run_id() },
        constraint,
    )
}

/// The AllowOnce grant of the fixed call: `Once`, `CallDigest`, one use.
pub(crate) fn once_grant(
    n: u128,
    obligation: ObligationKind,
    action: PolicyAction,
    call: CallId,
) -> Grant {
    let mut g = grant(
        n,
        obligation,
        action,
        GrantScope::Once {
            run_id: run_id(),
            call_id: call,
        },
        GrantConstraint::CallDigest(DIGEST),
    );
    g.uses_remaining = Some(1);
    g
}

pub(crate) fn engine(cedar: &str) -> PolicyEngine {
    engine_with(cedar, PolicyConfig::default())
}

pub(crate) fn engine_with(cedar: &str, config: PolicyConfig) -> PolicyEngine {
    let e = PolicyEngine::new().unwrap();
    e.activate(snapshot_from_cedar(cedar, config).unwrap());
    e
}

/// An evaluation input of the fixed run (recheck off).
pub(crate) fn eval(
    e: &PolicyEngine,
    req: &PolicyRequest,
    run: &RunPolicyState,
    budget: &BudgetView,
    grants: &[Grant],
) -> Evaluation {
    e.evaluate(&EvalInput {
        request: req,
        run,
        budget,
        grants,
        now_ms: NOW,
        execution_recheck: false,
    })
}

pub(crate) fn rules(parts: &[&str]) -> String {
    parts.join("\n")
}

pub(crate) fn permit(id: &str, action: &str) -> String {
    format!(
        "@id(\"{id}\")\npermit (principal, action == Daromadar::Action::\"{action}\", resource);"
    )
}

pub(crate) fn ask(id: &str, action: &str) -> String {
    format!(
        "@id(\"{id}\")\n@ask(\"{id} needs you\")\npermit (principal, action == Daromadar::Action::\"{action}\", resource);"
    )
}

pub(crate) fn forbid(id: &str, action: &str) -> String {
    format!(
        "@id(\"{id}\")\n@reason(\"{id} forbids\")\nforbid (principal, action == Daromadar::Action::\"{action}\", resource);"
    )
}

/// Spec 07 E4's forbid: passes strict validation, errors at run time (Long overflow) once
/// `run_tokens_used >= 1`.
pub(crate) const ERRORING_FORBID: &str = "@id(\"guard-overflow\")\n@reason(\"overflow\")\nforbid (principal, action, resource) when { context.run_tokens_used + 9223372036854775807 > 0 };";

fn obligations(v: &Verdict) -> Vec<ObligationKind> {
    match v {
        Verdict::Ask(obs) => obs.iter().map(|o| o.kind.clone()).collect(),
        other => panic!("expected Ask, got {other:?}"),
    }
}

fn mutate() -> PolicyRequest {
    request(
        PolicyAction::HttpMutate,
        web("https://api.linear.app", "POST"),
    )
}

fn dev() -> PolicyRequest {
    request(PolicyAction::DevEffect, workspace(None))
}

fn none() -> BudgetView {
    BudgetView::default()
}

// ---- E1: the truth table of spec 07 §5.3, one test per row ----

#[test]
fn e1_row_01_hard_budget_beats_everything() {
    let e = engine(&rules(&[
        &permit("p", "http_mutate"),
        &ask("a", "http_mutate"),
    ]));
    let budget = BudgetView {
        turn_count: 31,
        ..BudgetView::default()
    };
    let grants = [run_grant(
        1,
        "a",
        PolicyAction::HttpMutate,
        GrantConstraint::AnyResource,
    )];
    let ev = eval(&e, &mutate(), &tainted(), &budget, &grants);
    assert_eq!(
        ev.verdict,
        Verdict::Deny(DenyReason::HardBudget {
            kind: crate::vocab::BudgetKind::Turns,
            used: 31,
            limit: 30
        })
    );
    assert!(ev.raised.is_empty() && ev.discharged.is_empty() && ev.determining.is_empty());
}

#[test]
fn e1_row_02_evaluation_error_denies() {
    let e = engine(&rules(&[&permit("p", "http_mutate"), ERRORING_FORBID]));
    let budget = BudgetView {
        tokens_used: 1,
        ..BudgetView::default()
    };
    let ev = eval(&e, &mutate(), &clean(), &budget, &[]);
    assert_eq!(
        ev.verdict,
        Verdict::Deny(DenyReason::EvaluationError { count: 1 })
    );
    assert!(ev.determining.is_empty());
}

#[test]
fn e1_row_03_forbid_beats_all_grants() {
    let e = engine(&rules(&[
        &permit("p", "http_mutate"),
        &ask("a", "http_mutate"),
        &forbid("f", "http_mutate"),
    ]));
    let grants = [
        run_grant(
            1,
            "a",
            PolicyAction::HttpMutate,
            GrantConstraint::AnyResource,
        ),
        once_grant(2, rule_ask("a"), PolicyAction::HttpMutate, call_id()),
        grant(
            3,
            ObligationKind::TaintStepUp,
            PolicyAction::HttpMutate,
            GrantScope::Permanent,
            GrantConstraint::AnyResource,
        ),
    ];
    let ev = eval(&e, &mutate(), &clean(), &none(), &grants);
    assert_eq!(
        ev.verdict,
        Verdict::Deny(DenyReason::Forbidden {
            rule_ids: vec!["f".into()]
        })
    );
    assert_eq!(ev.determining.len(), 1);
    assert_eq!(ev.determining[0].rule_id, "f");
    assert_eq!(ev.determining[0].reason.as_deref(), Some("f forbids"));
}

#[test]
fn e1_row_04_no_permit() {
    let e = engine(&permit("p", "interact"));
    let ev = eval(&e, &mutate(), &clean(), &none(), &[]);
    assert_eq!(ev.verdict, Verdict::Deny(DenyReason::NoPermit));
    assert!(ev.determining.is_empty());
}

#[test]
fn e1_row_05_plain_permit_allows() {
    let e = engine(&permit("p", "http_mutate"));
    let ev = eval(&e, &mutate(), &clean(), &none(), &[]);
    assert_eq!(ev.verdict, Verdict::Allow);
    assert!(ev.raised.is_empty());
    assert_eq!(
        ev.determining
            .iter()
            .map(|r| r.rule_id.as_str())
            .collect::<Vec<_>>(),
        ["p"]
    );
}

#[test]
fn e1_row_06_ask_beats_plain_permit() {
    let e = engine(&rules(&[
        &permit("p", "http_mutate"),
        &ask("a", "http_mutate"),
    ]));
    let ev = eval(&e, &mutate(), &clean(), &none(), &[]);
    assert_eq!(obligations(&ev.verdict), [rule_ask("a")]);
    match &ev.verdict {
        Verdict::Ask(obs) => assert_eq!(obs[0].reason, "a needs you"),
        _ => unreachable!(),
    }
    assert_eq!(ev.raised.len(), 1);
}

#[test]
fn e1_row_07_grant_discharges_the_ask() {
    let e = engine(&rules(&[
        &permit("p", "http_mutate"),
        &ask("a", "http_mutate"),
    ]));
    let g = run_grant(
        1,
        "a",
        PolicyAction::HttpMutate,
        origin_grant("https://api.linear.app"),
    );
    let ev = eval(&e, &mutate(), &clean(), &none(), std::slice::from_ref(&g));
    assert_eq!(ev.verdict, Verdict::Allow);
    assert_eq!(ev.discharged, [(rule_ask("a"), g.id)]);
    assert_eq!(ev.raised.len(), 1);
}

fn origin_grant(o: &str) -> GrantConstraint {
    GrantConstraint::Origin {
        origin: o.to_owned(),
        methods: None,
        handle: None,
    }
}

#[test]
fn e1_row_08_partial_grants_leave_the_other_ask() {
    let e = engine(&rules(&[
        &ask("a", "http_mutate"),
        &ask("b", "http_mutate"),
    ]));
    let g = run_grant(
        1,
        "a",
        PolicyAction::HttpMutate,
        origin_grant("https://api.linear.app"),
    );
    let ev = eval(&e, &mutate(), &clean(), &none(), &[g]);
    assert_eq!(obligations(&ev.verdict), [rule_ask("b")]);
    assert_eq!(ev.raised.len(), 2);
}

#[test]
fn e1_row_09_both_grants_allow() {
    let e = engine(&rules(&[
        &ask("a", "http_mutate"),
        &ask("b", "http_mutate"),
    ]));
    let grants = [
        run_grant(
            1,
            "a",
            PolicyAction::HttpMutate,
            origin_grant("https://api.linear.app"),
        ),
        run_grant(
            2,
            "b",
            PolicyAction::HttpMutate,
            origin_grant("https://api.linear.app"),
        ),
    ];
    let ev = eval(&e, &mutate(), &clean(), &none(), &grants);
    assert_eq!(ev.verdict, Verdict::Allow);
    assert_eq!(ev.discharged.len(), 2);
}

fn step_up_grant(n: u128, created_at_ms: i64, snapshot: TaintSet) -> Grant {
    let mut g = grant(
        n,
        ObligationKind::TaintStepUp,
        PolicyAction::DevEffect,
        GrantScope::Run { run_id: run_id() },
        GrantConstraint::AnyResource,
    );
    g.created_at_ms = created_at_ms;
    g.taint_snapshot = Some(snapshot);
    g
}

#[test]
fn e1_row_10_taint_step_up_asks() {
    let e = engine(&permit("p", "dev_effect"));
    let ev = eval(&e, &dev(), &tainted(), &none(), &[]);
    assert_eq!(obligations(&ev.verdict), [ObligationKind::TaintStepUp]);
    match &ev.verdict {
        Verdict::Ask(obs) => assert_eq!(
            obs[0].reason,
            "This run has read untrusted content (web, http), so this action needs your confirmation."
        ),
        _ => unreachable!(),
    }
}

#[test]
fn e1_row_11_step_up_grant_from_before_taint_does_not_count() {
    let e = engine(&permit("p", "dev_effect"));
    let g = step_up_grant(1, TAINTED_AT - 1, TaintSet::WEB | TaintSet::HTTP);
    let ev = eval(&e, &dev(), &tainted(), &none(), &[g]);
    assert_eq!(obligations(&ev.verdict), [ObligationKind::TaintStepUp]);
}

#[test]
fn e1_row_12_step_up_grant_from_after_taint_allows() {
    let e = engine(&permit("p", "dev_effect"));
    let g = step_up_grant(1, TAINTED_AT, TaintSet::WEB | TaintSet::HTTP);
    let ev = eval(&e, &dev(), &tainted(), &none(), std::slice::from_ref(&g));
    assert_eq!(ev.verdict, Verdict::Allow);
    assert_eq!(ev.discharged, [(ObligationKind::TaintStepUp, g.id)]);
}

#[test]
fn e1_row_13_rule_grant_leaves_step_up() {
    let e = engine(&ask("a", "dev_effect"));
    let g = run_grant(
        1,
        "a",
        PolicyAction::DevEffect,
        GrantConstraint::AnyResource,
    );
    let ev = eval(&e, &dev(), &tainted(), &none(), &[g]);
    assert_eq!(obligations(&ev.verdict), [ObligationKind::TaintStepUp]);
    assert_eq!(
        ev.raised.iter().map(|o| o.kind.clone()).collect::<Vec<_>>(),
        [rule_ask("a"), ObligationKind::TaintStepUp]
    );
}

/// Rows 14 and 15 at M2: a crossed soft threshold acts as a hard limit (§5.1 step 2, §12.2), so instead of
/// `Ask[SoftBudget]` the call is `Deny(HardBudget{RunTokens})`; the `SoftBudget` row values apply from
/// `m4-policy`.
#[test]
fn e1_row_14_soft_threshold_denies_until_m4_policy() {
    let e = engine(&permit("p", "http_mutate"));
    let budget = BudgetView {
        tokens_used: 200_000,
        ..BudgetView::default()
    };
    let ev = eval(&e, &mutate(), &clean(), &budget, &[]);
    assert_eq!(
        ev.verdict,
        Verdict::Deny(DenyReason::HardBudget {
            kind: crate::vocab::BudgetKind::RunTokens,
            used: 200_000,
            limit: 200_000
        })
    );
    assert!(ev.raised.is_empty());
}

#[test]
fn e1_row_15_ask_taint_and_soft_threshold_denies_until_m4_policy() {
    let e = engine(&ask("a", "dev_effect"));
    let budget = BudgetView {
        tokens_used: 150_000,
        tokens_reserved_open: 60_000,
        ..BudgetView::default()
    };
    let ev = eval(&e, &dev(), &tainted(), &budget, &[]);
    assert_eq!(
        ev.verdict,
        Verdict::Deny(DenyReason::HardBudget {
            kind: crate::vocab::BudgetKind::RunTokens,
            used: 210_000,
            limit: 200_000
        })
    );
    assert!(
        !ev.raised
            .iter()
            .any(|o| o.kind == ObligationKind::SoftBudget)
    );
}

#[test]
fn e1_row_16_grants_that_do_not_match() {
    let e = engine(&ask("a", "http_mutate"));
    let other_origin = run_grant(
        1,
        "a",
        PolicyAction::HttpMutate,
        origin_grant("https://other.example"),
    );
    let mut revoked = run_grant(
        2,
        "a",
        PolicyAction::HttpMutate,
        origin_grant("https://api.linear.app"),
    );
    revoked.revoked_at_ms = Some(NOW - 1);
    let mut expired = run_grant(
        3,
        "a",
        PolicyAction::HttpMutate,
        origin_grant("https://api.linear.app"),
    );
    expired.expires_at_ms = Some(NOW);
    let other_run = grant(
        4,
        rule_ask("a"),
        PolicyAction::HttpMutate,
        GrantScope::Run {
            run_id: RunId::from_uuid(uuid::Uuid::from_u128(RUN + 1)),
        },
        origin_grant("https://api.linear.app"),
    );
    for g in [other_origin, revoked, expired, other_run] {
        let ev = eval(&e, &mutate(), &clean(), &none(), std::slice::from_ref(&g));
        assert_eq!(obligations(&ev.verdict), [rule_ask("a")], "{:?}", g.id);
        assert!(ev.discharged.is_empty());
    }
}

#[test]
fn e1_row_17_once_grant_with_other_digest() {
    let e = engine(&ask("a", "http_mutate"));
    let mut g = once_grant(1, rule_ask("a"), PolicyAction::HttpMutate, call_id());
    g.constraint = GrantConstraint::CallDigest([0x11; 32]);
    let ev = e.evaluate(&EvalInput {
        request: &mutate(),
        run: &clean(),
        budget: &none(),
        grants: &[g],
        now_ms: NOW,
        execution_recheck: true,
    });
    assert_eq!(obligations(&ev.verdict), [rule_ask("a")]);
}

#[test]
fn e1_row_19_once_grant_of_a_sibling_call() {
    let e = engine(&ask("a", "http_mutate"));
    let sibling = CallId::from_uuid(uuid::Uuid::from_u128(CALL + 1));
    let g = once_grant(1, rule_ask("a"), PolicyAction::HttpMutate, sibling);
    let ev = e.evaluate(&EvalInput {
        request: &mutate(),
        run: &clean(),
        budget: &none(),
        grants: &[g],
        now_ms: NOW,
        execution_recheck: true,
    });
    assert_eq!(obligations(&ev.verdict), [rule_ask("a")]);
}

#[test]
fn e1_row_20_once_grant_outside_the_recheck() {
    let e = engine(&ask("a", "http_mutate"));
    let g = once_grant(1, rule_ask("a"), PolicyAction::HttpMutate, call_id());
    let ev = eval(&e, &mutate(), &clean(), &none(), std::slice::from_ref(&g));
    assert_eq!(obligations(&ev.verdict), [rule_ask("a")]);
    // The same grant in the re-check discharges it.
    let ev = e.evaluate(&EvalInput {
        request: &mutate(),
        run: &clean(),
        budget: &none(),
        grants: std::slice::from_ref(&g),
        now_ms: NOW,
        execution_recheck: true,
    });
    assert_eq!(ev.verdict, Verdict::Allow);
    assert_eq!(ev.discharged, [(rule_ask("a"), g.id)]);
}

// ---- E3 to E7 ----

#[test]
fn e3_forbid_deny_lists_every_satisfied_forbid_sorted() {
    let text = rules(&[
        &permit("p", "http_mutate"),
        &forbid("z-forbid", "http_mutate"),
        &forbid("m-forbid", "http_mutate"),
        "@id(\"a-unsatisfied\")\n@reason(\"never\")\nforbid (principal, action, resource) when { context.provider == \"codex\" };",
        &forbid("other-action", "interact"),
    ]);
    let e = engine(&text);
    let ev = eval(&e, &mutate(), &clean(), &none(), &[]);
    assert_eq!(
        ev.verdict,
        Verdict::Deny(DenyReason::Forbidden {
            rule_ids: vec!["m-forbid".into(), "z-forbid".into()]
        })
    );
    assert_eq!(
        ev.determining
            .iter()
            .map(|r| r.rule_id.as_str())
            .collect::<Vec<_>>(),
        ["m-forbid", "z-forbid"]
    );
    // A forbid alone, without any permit, still names itself.
    let alone = engine(&forbid("f", "http_mutate"));
    assert_eq!(
        eval(&alone, &mutate(), &clean(), &none(), &[]).verdict,
        Verdict::Deny(DenyReason::Forbidden {
            rule_ids: vec!["f".into()]
        })
    );
    // A no-permit Deny lists none.
    let ev = eval(
        &e,
        &request(PolicyAction::ArtifactRead, workspace(None)),
        &clean(),
        &none(),
        &[],
    );
    assert_eq!(ev.verdict, Verdict::Deny(DenyReason::NoPermit));
    assert!(ev.determining.is_empty());
}

#[test]
fn e4_evaluation_error_beats_a_matching_permit() {
    let e = engine(&rules(&[
        &permit("p", "http_mutate"),
        &ask("a", "http_mutate"),
        ERRORING_FORBID,
    ]));
    // With run_tokens_used = 0 the sum does not overflow, so the forbid holds and names itself.
    let ev = eval(&e, &mutate(), &clean(), &none(), &[]);
    assert_eq!(
        ev.verdict,
        Verdict::Deny(DenyReason::Forbidden {
            rule_ids: vec!["guard-overflow".into()]
        })
    );
    for used in [1, 2, 199_999] {
        let budget = BudgetView {
            tokens_used: used,
            ..BudgetView::default()
        };
        let ev = eval(&e, &mutate(), &clean(), &budget, &[]);
        assert_eq!(
            ev.verdict,
            Verdict::Deny(DenyReason::EvaluationError { count: 1 }),
            "{used}"
        );
        assert!(ev.raised.is_empty() && ev.discharged.is_empty());
    }
}

#[test]
fn e5_mixed_permits_on_several_actions() {
    for (action, binding, constraint) in [
        (
            PolicyAction::HttpMutate,
            web("https://api.linear.app", "POST"),
            origin_grant("https://api.linear.app"),
        ),
        (
            PolicyAction::Interact,
            workspace(Some("ask")),
            GrantConstraint::AnyResource,
        ),
        (
            PolicyAction::ArtifactRead,
            workspace(None),
            GrantConstraint::AnyResource,
        ),
        (
            PolicyAction::DevEffect,
            workspace(None),
            GrantConstraint::AnyResource,
        ),
    ] {
        let name = action.cedar_name();
        let req = request(action, binding);
        let ga = run_grant(1, "a", action, constraint.clone());
        let gb = run_grant(2, "b", action, constraint);
        // Row 6: P + A.
        let e = engine(&rules(&[&permit("p", name), &ask("a", name)]));
        assert_eq!(
            obligations(&eval(&e, &req, &clean(), &none(), &[]).verdict),
            [rule_ask("a")],
            "{name}"
        );
        // Row 8: A + B with a grant for a.
        let e = engine(&rules(&[&ask("a", name), &ask("b", name)]));
        assert_eq!(
            obligations(&eval(&e, &req, &clean(), &none(), std::slice::from_ref(&ga)).verdict),
            [rule_ask("b")],
            "{name}"
        );
        assert_eq!(
            obligations(&eval(&e, &req, &clean(), &none(), std::slice::from_ref(&gb)).verdict),
            [rule_ask("a")],
            "{name}"
        );
        // Row 9: both grants.
        assert_eq!(
            eval(&e, &req, &clean(), &none(), &[ga, gb]).verdict,
            Verdict::Allow,
            "{name}"
        );
    }
}

#[test]
fn e6_every_determining_permit_reported_sorted() {
    let text = rules(&[
        &permit("zeta", "interact"),
        "@id(\"bal-local-read\")\n@reason(\"reads are fine\")\npermit (principal, action in [Daromadar::Action::\"interact\", Daromadar::Action::\"artifact_read\"], resource);",
        &ask("alpha", "interact"),
        "@id(\"unsatisfied\")\npermit (principal, action == Daromadar::Action::\"interact\", resource) when { context.tainted };",
        &permit("other", "artifact_read"),
    ]);
    let e = engine(&text);
    let ev = eval(
        &e,
        &request(PolicyAction::Interact, workspace(Some("notify"))),
        &clean(),
        &none(),
        &[],
    );
    let ids: Vec<&str> = ev.determining.iter().map(|r| r.rule_id.as_str()).collect();
    assert_eq!(ids, ["alpha", "bal-local-read", "zeta"]);
    let bal = &ev.determining[1];
    assert_eq!(
        bal.origin,
        RuleOrigin::Preset {
            name: "balanced".into()
        }
    );
    assert_eq!(bal.reason.as_deref(), Some("reads are fine"));
    assert_eq!(ev.determining[0].ask.as_deref(), Some("alpha needs you"));
    assert_eq!(ev.determining[0].origin, RuleOrigin::Toml);
    assert_eq!(obligations(&ev.verdict), [rule_ask("alpha")]);
}

#[test]
fn e7_unattended_fact_and_raw_cedar_rule() {
    for (trigger, unattended) in [
        (TriggerOrigin::Interactive, false),
        (TriggerOrigin::Api, false),
        (TriggerOrigin::Scheduled, true),
        (TriggerOrigin::Followup, true),
    ] {
        assert_eq!(
            run_state(trigger, TaintSet::EMPTY).unattended(),
            unattended,
            "{trigger}"
        );
    }
    let text = rules(&[
        &permit("p", "interact"),
        "@id(\"unattended-ask\")\n@ask(\"No owner present\")\npermit (principal, action == Daromadar::Action::\"interact\", resource) when { context.unattended };",
        "@id(\"followup-principal\")\n@ask(\"Followup run\")\npermit (principal, action == Daromadar::Action::\"interact\", resource) when { principal.trigger_origin == \"followup\" && context.trigger_origin == \"followup\" };",
    ]);
    let e = engine(&text);
    let req = request(PolicyAction::Interact, workspace(Some("notify")));
    let followup = eval(
        &e,
        &req,
        &run_state(TriggerOrigin::Followup, TaintSet::EMPTY),
        &none(),
        &[],
    );
    assert_eq!(
        obligations(&followup.verdict),
        [rule_ask("followup-principal"), rule_ask("unattended-ask")]
    );
    let scheduled = eval(
        &e,
        &req,
        &run_state(TriggerOrigin::Scheduled, TaintSet::EMPTY),
        &none(),
        &[],
    );
    assert_eq!(
        obligations(&scheduled.verdict),
        [rule_ask("unattended-ask")]
    );
    for trigger in [TriggerOrigin::Interactive, TriggerOrigin::Api] {
        let ev = eval(&e, &req, &run_state(trigger, TaintSet::EMPTY), &none(), &[]);
        assert_eq!(ev.verdict, Verdict::Allow, "{trigger}");
    }
}

// ---- S3: dev_effect ----

#[test]
fn s3_dev_effect_ask_rule_and_step_up() {
    // No rule names it: no permit.
    let e = engine(&permit("p", "interact"));
    assert_eq!(
        eval(&e, &dev(), &clean(), &none(), &[]).verdict,
        Verdict::Deny(DenyReason::NoPermit)
    );
    // An ask rule on it asks; a tainted run adds TaintStepUp.
    let e = engine(&ask("dev-ask", "dev_effect"));
    assert_eq!(
        obligations(&eval(&e, &dev(), &clean(), &none(), &[]).verdict),
        [rule_ask("dev-ask")]
    );
    assert_eq!(
        obligations(&eval(&e, &dev(), &tainted(), &none(), &[]).verdict),
        [rule_ask("dev-ask"), ObligationKind::TaintStepUp]
    );
    // Only an AllowOnce grant made after the taint, in the re-check of its call, discharges both.
    let mut step_up = once_grant(
        1,
        ObligationKind::TaintStepUp,
        PolicyAction::DevEffect,
        call_id(),
    );
    step_up.created_at_ms = TAINTED_AT + 1;
    step_up.taint_snapshot = Some(TaintSet::WEB | TaintSet::HTTP);
    let rule = once_grant(2, rule_ask("dev-ask"), PolicyAction::DevEffect, call_id());
    let ev = e.evaluate(&EvalInput {
        request: &dev(),
        run: &tainted(),
        budget: &none(),
        grants: &[step_up, rule],
        now_ms: NOW,
        execution_recheck: true,
    });
    assert_eq!(ev.verdict, Verdict::Allow);
    assert_eq!(ev.discharged.len(), 2);
}

// ---- soft_threshold_acts_as_hard_until_m4_policy, tool-call half ----

#[test]
fn soft_threshold_acts_as_hard_until_m4_policy() {
    let mut config = PolicyConfig::default();
    config.budgets.max_run_tokens = 1_000;
    config.budgets.soft_run_tokens = vec![400, 700];
    let e = engine_with(&permit("p", "interact"), config);
    let req = request(PolicyAction::Interact, workspace(Some("notify")));
    let at = |used: u64, open: u64| {
        let budget = BudgetView {
            tokens_used: used,
            tokens_reserved_open: open,
            ..BudgetView::default()
        };
        eval(&e, &req, &clean(), &budget, &[])
    };
    // t - 1 is allowed, t and t + 1 are denied, counting open reservations too.
    assert_eq!(at(399, 0).verdict, Verdict::Allow);
    assert_eq!(at(299, 100).verdict, Verdict::Allow);
    for (used, open) in [
        (400, 0),
        (401, 0),
        (0, 400),
        (250, 151),
        (699, 0),
        (700, 0),
        (999, 0),
    ] {
        let ev = at(used, open);
        assert_eq!(
            ev.verdict,
            Verdict::Deny(DenyReason::HardBudget {
                kind: crate::vocab::BudgetKind::RunTokens,
                used: used + open,
                limit: 400
            }),
            "{used}+{open}"
        );
        assert!(ev.raised.is_empty(), "never SoftBudget");
    }
    // The hard maximum still reports itself.
    assert_eq!(
        at(1_000, 0).verdict,
        Verdict::Deny(DenyReason::HardBudget {
            kind: crate::vocab::BudgetKind::RunTokens,
            used: 1_000,
            limit: 1_000
        })
    );
    // Without soft thresholds only the maximum counts.
    let mut no_soft = PolicyConfig::default();
    no_soft.budgets.max_run_tokens = 1_000;
    no_soft.budgets.soft_run_tokens = vec![];
    let e = engine_with(&permit("p", "interact"), no_soft);
    let budget = BudgetView {
        tokens_used: 999,
        ..BudgetView::default()
    };
    assert_eq!(
        eval(&e, &req, &clean(), &budget, &[]).verdict,
        Verdict::Allow
    );
}

// ---- T2 ----

#[test]
fn t2_taint_reported_and_never_shrinks() {
    let text = rules(&[
        &permit("p", "interact"),
        "@id(\"web-seen\")\n@ask(\"web\")\npermit (principal, action == Daromadar::Action::\"interact\", resource) when { context.taint.contains(\"web\") && context.tainted };",
        "@id(\"file-seen\")\n@ask(\"file\")\npermit (principal, action == Daromadar::Action::\"interact\", resource) when { context.taint.contains(\"file_from_network\") };",
    ]);
    let e = engine(&text);
    let req = request(PolicyAction::Interact, workspace(Some("ask")));
    let mut taint = TaintSet::EMPTY;
    let mut seen = 0;
    for bit in [
        TaintSet::HTTP,
        TaintSet::WEB,
        TaintSet::FILE_FROM_NETWORK,
        TaintSet::BROWSER,
    ] {
        let grown = taint | bit;
        assert!(grown.contains(taint) && grown.contains(bit));
        taint = grown;
        let ev = eval(
            &e,
            &req,
            &run_state(TriggerOrigin::Interactive, taint),
            &none(),
            &[],
        );
        assert_eq!(ev.taint, taint);
        let raised = ev.raised.len();
        assert!(raised >= seen, "more taint never removes an obligation");
        seen = raised;
    }
    assert_eq!(seen, 2);
}

// ---- Fail closed: no policy, sealed hold, construction errors ----

#[test]
fn unavailable_engine_denies_everything() {
    let e = PolicyEngine::new().unwrap();
    assert!(matches!(&*e.current(), PolicyState::Unavailable { error } if error == NOT_ACTIVATED));
    let ev = eval(
        &e,
        &request(PolicyAction::Interact, workspace(None)),
        &clean(),
        &none(),
        &[],
    );
    assert_eq!(ev.verdict, Verdict::Deny(DenyReason::PolicyUnavailable));
    assert_eq!(ev.policy_hash, NO_POLICY_HASH);
    assert!(!is_sealed_hold(&ev));
    assert!(ev.destination_trusted);
    // A load error after a snapshot was active makes it unavailable again (no fallback).
    let e = engine(&permit("p", "interact"));
    e.mark_unavailable(&PolicyLoadError::Version(2));
    assert!(
        matches!(&*e.current(), PolicyState::Unavailable { error } if error.contains("version 2"))
    );
    let ev = eval(
        &e,
        &request(PolicyAction::Interact, workspace(None)),
        &clean(),
        &none(),
        &[],
    );
    assert_eq!(ev.verdict, Verdict::Deny(DenyReason::PolicyUnavailable));
    assert!(!is_sealed_hold(&ev));
    // The hold set on an unavailable engine still reads as no policy: there is no snapshot to hold.
    e.set_sealed_hold(true);
    let ev = eval(
        &e,
        &request(PolicyAction::Interact, workspace(None)),
        &clean(),
        &none(),
        &[],
    );
    assert_eq!(ev.policy_hash, NO_POLICY_HASH);
    assert!(!is_sealed_hold(&ev));
    e.set_sealed_hold(false);
    let untrusted = eval(&e, &mutate(), &clean(), &none(), &[]);
    assert!(!untrusted.destination_trusted);
}

#[test]
fn sealed_hold_denies_and_clears() {
    let e = engine(&permit("p", "interact"));
    let req = request(PolicyAction::Interact, workspace(None));
    let hash = match &*e.current() {
        PolicyState::Active(s) => s.hash(),
        PolicyState::Unavailable { .. } => unreachable!(),
    };
    assert!(!e.sealed_hold());
    e.set_sealed_hold(true);
    assert!(e.sealed_hold());
    let ev = eval(&e, &req, &clean(), &none(), &[]);
    assert_eq!(ev.verdict, Verdict::Deny(DenyReason::PolicyUnavailable));
    assert_eq!(ev.policy_hash, hash);
    assert_ne!(hash, NO_POLICY_HASH);
    // The evaluation alone names the case (audit detail `sealed_hold`), whatever the flag is by now.
    e.set_sealed_hold(false);
    assert!(is_sealed_hold(&ev));
    assert_eq!(SEALED_HOLD_DETAIL, "sealed_hold");
    let ev = eval(&e, &req, &clean(), &none(), &[]);
    assert_eq!(ev.verdict, Verdict::Allow);
    assert_eq!(ev.policy_hash, hash);
    assert!(!is_sealed_hold(&ev));
    // Other denies made on the active snapshot are not the hold.
    let forbidden = engine(&forbid("f", "interact"));
    let ev = eval(&forbidden, &req, &clean(), &none(), &[]);
    assert!(matches!(
        ev.verdict,
        Verdict::Deny(DenyReason::Forbidden { .. })
    ));
    assert!(!is_sealed_hold(&ev));
}

#[test]
fn activation_swaps_the_snapshot() {
    let e = engine(&permit("p", "interact"));
    let req = request(PolicyAction::Interact, workspace(None));
    let before = e.current();
    let first = eval(&e, &req, &clean(), &none(), &[]);
    e.activate(snapshot_from_cedar(&forbid("f", "interact"), PolicyConfig::default()).unwrap());
    let second = eval(&e, &req, &clean(), &none(), &[]);
    assert_eq!(first.verdict, Verdict::Allow);
    assert!(matches!(
        second.verdict,
        Verdict::Deny(DenyReason::Forbidden { .. })
    ));
    assert_ne!(first.policy_hash, second.policy_hash);
    // A holder of the old state still sees the old snapshot.
    assert!(matches!(&*before, PolicyState::Active(s) if s.hash() == first.policy_hash));
    assert!(Arc::ptr_eq(&e.schema(), &e.schema()));
}

fn invalid(ev: &Evaluation) -> &str {
    match &ev.verdict {
        Verdict::Deny(DenyReason::InvalidRequest { detail }) => detail,
        other => panic!("expected InvalidRequest, got {other:?}"),
    }
}

#[test]
fn construction_errors_are_invalid_request() {
    let e = engine(&rules(&[
        "@id(\"all\")\npermit (principal, action, resource);",
    ]));
    let ok_handle = HandleView {
        handle: "vault://gh/login".into(),
        namespace: "gh".into(),
        key: "login".into(),
        kind: "password".into(),
        pins: vec![],
        pin_match: true,
    };
    let cases: Vec<(PolicyRequest, &str)> = vec![
        // The binding does not fit the action.
        (
            request(PolicyAction::Interact, web("https://x.test", "GET")),
            crate::entities::detail::MISMATCH,
        ),
        (
            request(PolicyAction::HttpGet, workspace(None)),
            crate::entities::detail::MISMATCH,
        ),
        (
            request(
                PolicyAction::HttpGet,
                ResourceBinding::Connection {
                    origin: origin("https://x.test"),
                    ip: "127.0.0.1".parse().unwrap(),
                    source: ConnSource::Provider,
                    method: None,
                    provider_origin: true,
                    operator_allowlisted: true,
                },
            ),
            crate::entities::detail::MISMATCH,
        ),
        // Values §4.4 refuses.
        (
            request(
                PolicyAction::WorkspaceRead,
                ResourceBinding::File {
                    path: "/etc/passwd".into(),
                },
            ),
            crate::entities::detail::PATH,
        ),
        (
            request(PolicyAction::HttpGet, web("https://x.test", "get")),
            crate::entities::detail::METHOD,
        ),
        (
            request(
                PolicyAction::BrowserSecretFill,
                ResourceBinding::SecretFill {
                    handle: HandleView {
                        handle: "vault://GH/login".into(),
                        ..ok_handle.clone()
                    },
                    frame_origin: origin("https://github.com"),
                },
            ),
            crate::entities::detail::HANDLE,
        ),
        (
            request(
                PolicyAction::WorkspaceExec,
                ResourceBinding::Exec {
                    interpreter: "bash",
                },
            ),
            crate::entities::detail::INTERPRETER,
        ),
    ];
    for (req, detail) in cases {
        let ev = eval(&e, &req, &clean(), &none(), &[]);
        assert_eq!(invalid(&ev), detail, "{:?}", req.binding);
        assert!(ev.determining.is_empty());
    }
    // A Web binding whose handle is malformed.
    let mut bad = web("https://x.test", "GET");
    if let ResourceBinding::Web { vault_handle, .. } = &mut bad {
        *vault_handle = Some(HandleView {
            namespace: "other".into(),
            ..ok_handle.clone()
        });
    }
    let ev = eval(
        &e,
        &request(PolicyAction::HttpGet, bad),
        &clean(),
        &none(),
        &[],
    );
    assert_eq!(invalid(&ev), crate::entities::detail::HANDLE);
    let mut bad_conn_method = request(
        PolicyAction::EgressConnect,
        ResourceBinding::Connection {
            origin: origin("http://x.test"),
            ip: "203.0.113.5".parse().unwrap(),
            source: ConnSource::Workspace,
            method: Some("post".into()),
            provider_origin: false,
            operator_allowlisted: false,
        },
    );
    bad_conn_method.tool = None;
    let ev = eval(&e, &bad_conn_method, &clean(), &none(), &[]);
    assert_eq!(invalid(&ev), crate::entities::detail::METHOD);
    // A workspace file call whose tool is missing, not a file tool, or of the other action has no `op` fact,
    // so a `paths` forbid's ancestor term could not match it: InvalidRequest, never an evaluation without it.
    let file = || ResourceBinding::File {
        path: "/workspace".into(),
    };
    for (action, tool) in [
        (PolicyAction::WorkspaceRead, None),
        (PolicyAction::WorkspaceRead, Some("")),
        (PolicyAction::WorkspaceRead, Some("workspace_exec")),
        (PolicyAction::WorkspaceRead, Some("workspace_write_file")),
        (PolicyAction::WorkspaceRead, Some("workspace_edit_file")),
        (PolicyAction::WorkspaceWrite, None),
        (PolicyAction::WorkspaceWrite, Some("workspace_grep")),
        (PolicyAction::WorkspaceWrite, Some("workspace_read_file")),
    ] {
        let mut req = request(action, file());
        req.tool = tool.map(str::to_owned);
        let ev = eval(&e, &req, &clean(), &none(), &[]);
        assert_eq!(
            invalid(&ev),
            crate::entities::detail::OP,
            "{action} {tool:?}"
        );
        assert!(ev.determining.is_empty());
    }
    for (action, tool) in [
        (PolicyAction::WorkspaceRead, "workspace_read_file"),
        (PolicyAction::WorkspaceRead, "workspace_list_dir"),
        (PolicyAction::WorkspaceRead, "workspace_glob"),
        (PolicyAction::WorkspaceRead, "workspace_grep"),
        (PolicyAction::WorkspaceWrite, "workspace_write_file"),
        (PolicyAction::WorkspaceWrite, "workspace_edit_file"),
    ] {
        let mut req = request(action, file());
        req.tool = Some(tool.to_owned());
        let ev = eval(&e, &req, &clean(), &none(), &[]);
        assert_eq!(ev.verdict, Verdict::Allow, "{action} {tool}");
    }
}

// A forbid on `/workspace/s/**` with its §6.4 ancestor term beside a plain read permit: a recursive read at
// `/workspace` is forbidden; the same read without its tool is InvalidRequest, never the permit's Allow.
#[test]
fn recursive_read_without_tool_never_skips_a_paths_forbid() {
    let e = engine(&rules(&[
        "@id(\"read\")\npermit (principal, action == Daromadar::Action::\"workspace_read\", resource);",
        "@id(\"secret\")\nforbid (principal, action == Daromadar::Action::\"workspace_read\", resource) when { \
         context has path && (context.path == \"/workspace/s\" || context.path like \"/workspace/s/*\" || \
         (context has op && [\"list_dir\", \"glob\", \"grep\"].contains(context.op) && \
         [\"/workspace\"].contains(context.path))) };",
    ]));
    let mut req = request(
        PolicyAction::WorkspaceRead,
        ResourceBinding::File {
            path: "/workspace".into(),
        },
    );
    let ev = eval(&e, &req, &clean(), &none(), &[]);
    assert_eq!(
        ev.verdict,
        Verdict::Deny(DenyReason::Forbidden {
            rule_ids: vec!["secret".into()]
        })
    );
    req.tool = Some("workspace_read_file".into());
    assert_eq!(
        eval(&e, &req, &clean(), &none(), &[]).verdict,
        Verdict::Allow
    );
    req.tool = None;
    let ev = eval(&e, &req, &clean(), &none(), &[]);
    assert_eq!(invalid(&ev), crate::entities::detail::OP);
}

// ---- §4.2 / §4.3: every context fact and entity reaches Cedar ----

/// A policy whose one permit holds only when every listed condition holds: Allow proves the facts.
fn facts_engine(action: &str, conditions: &[&str]) -> PolicyEngine {
    engine(&format!(
        "@id(\"facts\")\npermit (principal, action == Daromadar::Action::\"{action}\", resource) when {{ {} }};",
        conditions.join(" && ")
    ))
}

fn assert_allows(e: &PolicyEngine, req: &PolicyRequest, run: &RunPolicyState, budget: &BudgetView) {
    let ev = eval(e, req, run, budget, &[]);
    assert_eq!(ev.verdict, Verdict::Allow, "{:?}", req.binding);
}

fn principal_conditions() -> Vec<String> {
    vec![
        format!("principal == Daromadar::Run::\"{}\"", run_id()),
        format!("principal in Daromadar::Actor::\"{}\"", actor()),
        format!("principal in Daromadar::Workspace::\"{}\"", ws()),
        "principal.trigger_origin == \"scheduled\"".to_owned(),
    ]
}

#[test]
fn context_run_facts_reach_cedar() {
    let mut conditions = principal_conditions();
    conditions.extend(
        [
            "context.trigger_origin == \"scheduled\"",
            "context.unattended",
            "context.tainted",
            "context.taint == [\"web\", \"browser\"]",
            "context.run_tokens_used == 7",
            "context.run_tokens_reserved == 9",
            "context.turn_count == 3",
            "context.consecutive_tool_errors == 2",
            "context.destination_trusted",
            "context.provider == \"claude\"",
            "context has tool && context.tool == \"ask_user\"",
            "context has op && context.op == \"ask\"",
            "!(context has host)",
            "!(context has ip)",
            "resource == Daromadar::Workspace::\"0190a0a0-0000-7000-8000-000000000001\"",
        ]
        .map(str::to_owned),
    );
    let refs: Vec<&str> = conditions.iter().map(String::as_str).collect();
    let e = facts_engine("interact", &refs);
    let run = run_state(TriggerOrigin::Scheduled, TaintSet::WEB | TaintSet::BROWSER);
    let budget = BudgetView {
        tokens_used: 7,
        tokens_reserved_open: 9,
        turn_count: 3,
        consecutive_tool_errors: 2,
        consecutive_unknown_usage: 0,
    };
    assert_allows(
        &e,
        &request(PolicyAction::Interact, workspace(Some("ask"))),
        &run,
        &budget,
    );
    // No provider: the empty string, never an absent fact; no tool: absent.
    let e = facts_engine(
        "interact",
        &[
            "context.provider == \"\"",
            "!(context has tool)",
            "!(context has op)",
        ],
    );
    let mut req = request(PolicyAction::Interact, workspace(None));
    req.provider = None;
    req.tool = None;
    assert_allows(&e, &req, &clean(), &none());
}

#[test]
fn context_web_facts_reach_cedar() {
    let e = facts_engine(
        "http_get",
        &[
            "context has http_method && context.http_method == \"GET\"",
            "context has origin && context.origin == \"https://api.example:8443\"",
            "context has host && context.host == \"api.example\"",
            "context has port && context.port == 8443",
            "context has url_path && context.url_path == \"/v1/items\"",
            "context has ip && context.ip == ip(\"10.1.2.3\")",
            "context has operator_allowlisted && context.operator_allowlisted",
            "context has vault_handle && context.vault_handle == \"vault://gh/login\"",
            "context has pin_match && context.pin_match",
            "context has op && context.op == \"navigate\"",
            "context has tool && context.tool == \"http_request\"",
            "!context.destination_trusted",
            "resource == Daromadar::Origin::\"https://api.example:8443\"",
            "resource in Daromadar::Host::\"api.example\"",
            "resource.scheme == \"https\" && resource.host == \"api.example\" && resource.port == 8443",
        ],
    );
    let binding = ResourceBinding::Web {
        origin: origin("https://api.example:8443"),
        method: Some("GET".into()),
        url_path: Some("/v1/items".into()),
        ip: Some("::ffff:10.1.2.3".parse::<IpAddr>().unwrap()),
        operator_allowlisted: true,
        vault_handle: Some(HandleView {
            handle: "vault://gh/login".into(),
            namespace: "gh".into(),
            key: "login".into(),
            kind: "api_key".into(),
            pins: vec!["https://api.example:8443".into()],
            pin_match: true,
        }),
        op: Some("navigate".into()),
        opens_destination: true,
    };
    assert_allows(
        &e,
        &request(PolicyAction::HttpGet, binding),
        &clean(),
        &none(),
    );
    // The opaque origin: no host or port fact; `url_path` and `ip` absent when unknown.
    let e = facts_engine(
        "browser_read",
        &[
            "context has origin && context.origin == \"null\"",
            "!(context has host)",
            "!(context has port)",
            "!(context has url_path)",
            "!(context has ip)",
            "!(context has operator_allowlisted)",
            "!(context has vault_handle)",
            "context.destination_trusted",
            "resource.scheme == \"about\" && resource.host == \"\" && resource.port == 0",
        ],
    );
    let binding = ResourceBinding::Web {
        origin: NormOrigin::null(),
        method: None,
        url_path: None,
        ip: None,
        operator_allowlisted: false,
        vault_handle: None,
        op: Some("snapshot".into()),
        opens_destination: false,
    };
    assert_allows(
        &e,
        &request(PolicyAction::BrowserRead, binding),
        &clean(),
        &none(),
    );
}

#[test]
fn context_secret_fill_exec_file_facts_reach_cedar() {
    let e = facts_engine(
        "browser_secret_fill",
        &[
            "context has origin && context.origin == \"https://github.com\"",
            "context has host && context.host == \"github.com\" && context has port && context.port == 443",
            "context has vault_handle && context.vault_handle == \"vault://gh/login\"",
            "context has pin_match && !context.pin_match",
            "resource == Daromadar::VaultHandle::\"vault://gh/login\"",
            "resource.namespace == \"gh\" && resource.key == \"login\" && resource.kind == \"password\"",
            "resource.pins.contains(\"https://github.com:443\")",
        ],
    );
    let binding = ResourceBinding::SecretFill {
        handle: HandleView {
            handle: "vault://gh/login".into(),
            namespace: "gh".into(),
            key: "login".into(),
            kind: "password".into(),
            pins: vec!["https://github.com:443".into()],
            pin_match: false,
        },
        frame_origin: origin("https://github.com"),
    };
    assert_allows(
        &e,
        &request(PolicyAction::BrowserSecretFill, binding),
        &clean(),
        &none(),
    );
    let e = facts_engine(
        "workspace_exec",
        &[
            "context has binary && context.binary == \"sh\"",
            "resource == Daromadar::Binary::\"sh\" && resource.name == \"sh\"",
        ],
    );
    assert_allows(
        &e,
        &request(
            PolicyAction::WorkspaceExec,
            ResourceBinding::Exec { interpreter: "sh" },
        ),
        &clean(),
        &none(),
    );
    let e = facts_engine(
        "workspace_read",
        &[
            "context has path && context.path == \"/workspace/src\"",
            "context has op && context.op == \"grep\"",
            "resource == Daromadar::Path::\"/workspace/src\" && resource.path == \"/workspace/src\"",
        ],
    );
    assert_allows(
        &e,
        &request(
            PolicyAction::WorkspaceRead,
            ResourceBinding::File {
                path: "/workspace/src".into(),
            },
        ),
        &clean(),
        &none(),
    );
}

#[test]
fn context_memory_schedule_connection_facts_reach_cedar() {
    let e = facts_engine(
        "memory_write",
        &[
            "context has op && context.op == \"remember\"",
            "resource == Daromadar::MemoryScope::\"main\" && resource.quarantine",
        ],
    );
    let binding = ResourceBinding::Memory {
        scope: "main".into(),
        quarantine: true,
        op: MemoryOp::Remember,
    };
    assert_allows(
        &e,
        &request(PolicyAction::MemoryWrite, binding),
        &clean(),
        &none(),
    );
    let e = facts_engine(
        "schedule_manage",
        &[
            "context has op && context.op == \"create\"",
            "resource == Daromadar::Schedule::\"new\" && resource.agent_created",
        ],
    );
    let binding = ResourceBinding::Schedule {
        schedule_id: None,
        agent_created: true,
        op: ScheduleOp::Create,
    };
    assert_allows(
        &e,
        &request(PolicyAction::ScheduleManage, binding),
        &clean(),
        &none(),
    );
    let e = facts_engine(
        "schedule_manage",
        &[
            "context has op && context.op == \"cancel\"",
            "resource == Daromadar::Schedule::\"s-1\" && !resource.agent_created",
        ],
    );
    let binding = ResourceBinding::Schedule {
        schedule_id: Some("s-1".into()),
        agent_created: false,
        op: ScheduleOp::Cancel,
    };
    assert_allows(
        &e,
        &request(PolicyAction::ScheduleManage, binding),
        &clean(),
        &none(),
    );
    // A provider connection: source, origin, ip and the allowlist fact always; provider_origin for provider.
    let e = facts_engine(
        "egress_connect",
        &[
            "context has source && context.source == \"provider\"",
            "context has origin && context.origin == \"http://localhost:11434\"",
            "context has host && context.host == \"localhost\" && context has port && context.port == 11434",
            "context has ip && context.ip == ip(\"127.0.0.1\")",
            "context has operator_allowlisted && context.operator_allowlisted",
            "context has provider_origin && context.provider_origin",
            "context has http_method && context.http_method == \"POST\"",
            "!(context has tool)",
        ],
    );
    let mut req = request(
        PolicyAction::EgressConnect,
        ResourceBinding::Connection {
            origin: origin("http://localhost:11434"),
            ip: "127.0.0.1".parse().unwrap(),
            source: ConnSource::Provider,
            method: Some("POST".into()),
            provider_origin: true,
            operator_allowlisted: true,
        },
    );
    req.tool = None;
    req.call_id = None;
    req.call_digest = None;
    assert_allows(&e, &req, &clean(), &none());
    // A workspace connection carries no provider_origin fact.
    let e = facts_engine(
        "egress_connect",
        &[
            "context has source && context.source == \"workspace\"",
            "!(context has provider_origin)",
            "!(context has http_method)",
        ],
    );
    req.binding = ResourceBinding::Connection {
        origin: origin("https://pypi.org"),
        ip: "2001:db8::7".parse().unwrap(),
        source: ConnSource::Workspace,
        method: None,
        provider_origin: true,
        operator_allowlisted: false,
    };
    assert_allows(&e, &req, &clean(), &none());
}

#[test]
fn counters_saturate_at_i64_max() {
    let mut config = PolicyConfig::default();
    config.budgets.max_run_tokens = u64::MAX;
    config.budgets.soft_run_tokens = vec![];
    let e = engine_with(
        "@id(\"facts\")\npermit (principal, action == Daromadar::Action::\"interact\", resource) when { context.run_tokens_used == 9223372036854775807 && context.run_tokens_reserved == 9223372036854775807 };",
        config,
    );
    let budget = BudgetView {
        tokens_used: u64::MAX - 1,
        tokens_reserved_open: u64::MAX,
        ..BudgetView::default()
    };
    assert_allows(
        &e,
        &request(PolicyAction::Interact, workspace(None)),
        &clean(),
        &budget,
    );
}
