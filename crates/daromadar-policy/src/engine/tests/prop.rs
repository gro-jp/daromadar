//! P1 (spec 07 Tests): for random requests, policies from a generator and random grant sets, (a) any
//! satisfied forbid ⇒ Deny regardless of grants; (b) adding a grant never turns Deny into Allow or Ask and
//! never adds an obligation; (c) adding taint bits never turns Ask into Allow; (d) adding an `@ask` permit never
//! turns Ask into Allow; (e) evaluation is deterministic for equal inputs.
//!
//! A generated policy is a subset of the rule atoms below. To keep each fast test well under 100 ms, the fast
//! tier loads one snapshot with every atom and switches atoms on per request: each atom's condition starts with
//! `context.tool like "*|k|*"`, and the request's tool fact lists the active atoms (`|0|3|7|`). Cedar's `&&`
//! short-circuits, so an inactive atom is neither satisfied nor erroring, exactly as if it were absent. The slow
//! tier runs the properties with 10,000 cases and checks that this marker form gives the same verdicts as a
//! snapshot loaded from the chosen atoms alone.

use std::sync::OnceLock;

use proptest::prelude::*;

use super::*;

/// What an atom does.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Kind {
    Permit,
    Ask,
    Forbid,
}

/// The facts an atom's condition reads (a reference model of the Cedar conditions below).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Cond {
    Always,
    OpAsk,
    Tainted,
    Scheduled,
    TaintHttp,
    Unattended,
    HasOp,
    ProviderCodex,
    /// Spec 07 E4's overflow: an evaluation error once `run_tokens_used >= 1`, a satisfied forbid at 0.
    Overflow,
}

/// One rule atom: kind, the action it names (`None`: every action) and its condition.
const ATOMS: [(Kind, Option<PolicyAction>, Cond); 13] = [
    (Kind::Permit, Some(PolicyAction::Interact), Cond::Always),
    (Kind::Permit, Some(PolicyAction::DevEffect), Cond::Always),
    (Kind::Ask, Some(PolicyAction::Interact), Cond::OpAsk),
    (Kind::Ask, Some(PolicyAction::DevEffect), Cond::Always),
    (Kind::Ask, Some(PolicyAction::ArtifactRead), Cond::Tainted),
    (Kind::Permit, Some(PolicyAction::ArtifactRead), Cond::Always),
    (Kind::Forbid, Some(PolicyAction::Interact), Cond::Scheduled),
    (Kind::Forbid, Some(PolicyAction::DevEffect), Cond::TaintHttp),
    (Kind::Ask, Some(PolicyAction::Interact), Cond::Unattended),
    (Kind::Forbid, Some(PolicyAction::ArtifactRead), Cond::HasOp),
    (Kind::Forbid, None, Cond::Overflow),
    (Kind::Ask, None, Cond::ProviderCodex),
    (Kind::Permit, None, Cond::ProviderCodex),
];

const ACTIONS: [PolicyAction; 3] = [
    PolicyAction::Interact,
    PolicyAction::DevEffect,
    PolicyAction::ArtifactRead,
];

fn cedar_cond(c: Cond) -> &'static str {
    match c {
        Cond::Always => "true",
        Cond::OpAsk => "context has op && context.op == \"ask\"",
        Cond::Tainted => "context.tainted",
        Cond::Scheduled => "context.trigger_origin == \"scheduled\"",
        Cond::TaintHttp => "context.taint.contains(\"http\")",
        Cond::Unattended => "context.unattended",
        Cond::HasOp => "context has op",
        Cond::ProviderCodex => "context.provider == \"codex\"",
        Cond::Overflow => "context.run_tokens_used + 9223372036854775807 > 0",
    }
}

fn atom_id(k: usize) -> String {
    format!("atom-{k}")
}

/// Atom `k` as Cedar; with `marker`, its condition first requires the activation marker.
fn atom_text(k: usize, marker: bool) -> String {
    let (kind, action, cond) = ATOMS[k];
    let head = match kind {
        Kind::Permit => format!("@id(\"{}\")\npermit", atom_id(k)),
        Kind::Ask => format!("@id(\"{}\")\n@ask(\"atom {k} asks\")\npermit", atom_id(k)),
        Kind::Forbid => format!(
            "@id(\"{}\")\n@reason(\"atom {k} forbids\")\nforbid",
            atom_id(k)
        ),
    };
    let scope = match action {
        Some(a) => format!("action == Daromadar::Action::\"{}\"", a.cedar_name()),
        None => "action".to_owned(),
    };
    let gate = if marker {
        format!("context has tool && context.tool like \"*|{k}|*\" && ")
    } else {
        String::new()
    };
    format!(
        "{head} (principal, {scope}, resource) when {{ {gate}{} }};",
        cedar_cond(cond)
    )
}

/// The marker form of every atom, loaded once per test process.
fn marker_engine() -> &'static PolicyEngine {
    static ENGINE: OnceLock<PolicyEngine> = OnceLock::new();
    ENGINE.get_or_init(|| {
        let text: Vec<String> = (0..ATOMS.len()).map(|k| atom_text(k, true)).collect();
        engine(&text.join("\n"))
    })
}

/// One generated case: the request facts, the active atoms and the grants.
#[derive(Clone, Debug)]
struct Case {
    action: PolicyAction,
    op: Option<&'static str>,
    trigger: TriggerOrigin,
    taint: TaintSet,
    provider: Option<ProviderId>,
    tokens_used: u64,
    mask: u16,
    grants: Vec<Grant>,
    recheck: bool,
}

/// The pool grants are drawn from: run and once grants for every asking atom and action, and step-up grants
/// made before and after the taint, with a full and a narrow taint snapshot.
fn grant_pool() -> &'static [Grant] {
    static POOL: OnceLock<Vec<Grant>> = OnceLock::new();
    POOL.get_or_init(|| {
        let mut pool = Vec::new();
        let mut n = 0;
        for (k, (kind, action, _)) in ATOMS.iter().enumerate() {
            if *kind != Kind::Ask {
                continue;
            }
            for a in ACTIONS.iter().filter(|a| action.is_none_or(|x| x == **a)) {
                n += 1;
                pool.push(run_grant(n, &atom_id(k), *a, GrantConstraint::AnyResource));
                n += 1;
                pool.push(once_grant(n, rule_ask(&atom_id(k)), *a, call_id()));
            }
        }
        let all = TaintSet::from_bits(TaintSet::KNOWN_BITS).unwrap_or(TaintSet::EMPTY);
        for (created, snapshot) in [
            (TAINTED_AT - 1, all),
            (TAINTED_AT + 1, all),
            (TAINTED_AT + 1, TaintSet::WEB),
        ] {
            n += 1;
            let mut g = grant(
                n,
                ObligationKind::TaintStepUp,
                PolicyAction::DevEffect,
                GrantScope::Run { run_id: run_id() },
                GrantConstraint::AnyResource,
            );
            g.created_at_ms = created;
            g.taint_snapshot = Some(snapshot);
            pool.push(g);
        }
        pool
    })
}

fn case_strategy() -> impl Strategy<Value = Case> {
    let pool = grant_pool();
    (
        0..ACTIONS.len(),
        prop_oneof![Just(None), Just(Some("ask")), Just(Some("notify"))],
        0..TriggerOrigin::ALL.len(),
        0u16..0x20,
        0..3usize,
        0u64..2,
        any::<u16>(),
        proptest::collection::vec(0..pool.len(), 0..4),
        any::<bool>(),
    )
        .prop_map(
            move |(a, op, t, bits, p, tokens_used, mask, picks, recheck)| Case {
                action: ACTIONS[a],
                op,
                trigger: TriggerOrigin::ALL[t],
                taint: TaintSet::from_bits(bits).unwrap_or(TaintSet::EMPTY),
                provider: [Some(ProviderId::claude()), Some(ProviderId::codex()), None][p].clone(),
                tokens_used,
                mask: mask & ((1 << ATOMS.len()) - 1),
                grants: picks.into_iter().map(|i| pool[i].clone()).collect(),
                recheck,
            },
        )
}

fn marker(mask: u16) -> String {
    let mut s = String::from("|");
    for k in (0..ATOMS.len()).filter(|k| mask & (1 << k) != 0) {
        s.push_str(&k.to_string());
        s.push('|');
    }
    s
}

impl Case {
    fn request(&self, mask: u16) -> PolicyRequest {
        let mut req = request(self.action, workspace(self.op));
        req.tool = Some(marker(mask));
        req.provider = self.provider.clone();
        req
    }

    fn budget(&self) -> BudgetView {
        BudgetView {
            tokens_used: self.tokens_used,
            ..BudgetView::default()
        }
    }

    /// Evaluates with these active atoms, taint and grants on the marker engine.
    fn eval_with(&self, mask: u16, taint: TaintSet, grants: &[Grant]) -> Evaluation {
        self.eval_on(marker_engine(), mask, taint, grants)
    }

    fn eval_on(
        &self,
        e: &PolicyEngine,
        mask: u16,
        taint: TaintSet,
        grants: &[Grant],
    ) -> Evaluation {
        e.evaluate(&EvalInput {
            request: &self.request(mask),
            run: &run_state(self.trigger, taint),
            budget: &self.budget(),
            grants,
            now_ms: NOW,
            execution_recheck: self.recheck,
        })
    }

    fn eval(&self) -> Evaluation {
        self.eval_with(self.mask, self.taint, &self.grants)
    }

    /// The reference model: whether an active forbid atom applies to this request.
    fn forbid_holds(&self) -> bool {
        (0..ATOMS.len()).any(|k| {
            let (kind, action, cond) = ATOMS[k];
            kind == Kind::Forbid
                && self.mask & (1 << k) != 0
                && action.is_none_or(|a| a == self.action)
                && match cond {
                    Cond::Scheduled => self.trigger == TriggerOrigin::Scheduled,
                    Cond::TaintHttp => self.taint.contains(TaintSet::HTTP),
                    Cond::HasOp => self.op.is_some(),
                    // Satisfied at 0 tokens, an evaluation error from 1: Deny either way.
                    Cond::Overflow => true,
                    _ => false,
                }
        })
    }
}

fn remaining(v: &Verdict) -> Vec<ObligationKind> {
    match v {
        Verdict::Ask(obs) => obs.iter().map(|o| o.kind.clone()).collect(),
        _ => Vec::new(),
    }
}

fn check_a(c: &Case) {
    if c.forbid_holds() {
        let ev = c.eval();
        assert!(
            matches!(ev.verdict, Verdict::Deny(_)),
            "{c:?} -> {:?}",
            ev.verdict
        );
        assert!(ev.discharged.is_empty());
    }
}

fn check_b(c: &Case, extra: &Grant) {
    let before = c.eval();
    let mut more = c.grants.clone();
    more.push(extra.clone());
    let after = c.eval_with(c.mask, c.taint, &more);
    if let Verdict::Deny(reason) = &before.verdict {
        assert_eq!(after.verdict, Verdict::Deny(reason.clone()), "{c:?}");
    }
    assert_eq!(after.raised, before.raised, "{c:?}");
    let was = remaining(&before.verdict);
    assert!(
        remaining(&after.verdict).iter().all(|k| was.contains(k)),
        "{c:?}"
    );
}

fn check_c(c: &Case, extra_bits: u16) {
    let before = c.eval();
    let more = c.taint | TaintSet::from_bits(extra_bits).unwrap_or(TaintSet::EMPTY);
    let after = c.eval_with(c.mask, more, &c.grants);
    if matches!(before.verdict, Verdict::Ask(_)) {
        assert_ne!(after.verdict, Verdict::Allow, "{c:?} + {more:?}");
    }
}

fn check_d(c: &Case, ask_atom: usize) {
    let before = c.eval();
    let after = c.eval_with(c.mask | (1 << ask_atom), c.taint, &c.grants);
    if matches!(before.verdict, Verdict::Ask(_)) {
        assert_ne!(after.verdict, Verdict::Allow, "{c:?} + atom {ask_atom}");
    }
}

fn check_e(c: &Case) {
    assert_eq!(c.eval(), c.eval(), "{c:?}");
}

/// The asking atoms, for property (d).
const ASK_ATOMS: [usize; 5] = [2, 3, 4, 8, 11];

proptest! {
    #![proptest_config(ProptestConfig::with_cases(32))]

    #[test]
    fn p1_a_satisfied_forbid_denies(c in case_strategy()) {
        check_a(&c);
    }

    #[test]
    fn p1_b_grants_never_loosen_a_deny(c in case_strategy(), pick in 0..grant_pool().len()) {
        check_b(&c, &grant_pool()[pick]);
    }

    #[test]
    fn p1_c_more_taint_never_allows_an_ask(c in case_strategy(), bits in 1u16..0x20) {
        check_c(&c, bits);
    }

    #[test]
    fn p1_d_more_asks_never_allow_an_ask(c in case_strategy(), pick in 0..ASK_ATOMS.len()) {
        check_d(&c, ASK_ATOMS[pick]);
    }

    #[test]
    fn p1_e_deterministic(c in case_strategy()) {
        check_e(&c);
    }
}

#[test]
fn p1_atoms_and_markers() {
    assert_eq!(
        ASK_ATOMS.to_vec(),
        (0..ATOMS.len())
            .filter(|k| ATOMS[*k].0 == Kind::Ask)
            .collect::<Vec<_>>()
    );
    assert_eq!(marker(0), "|");
    assert_eq!(marker(0b100_0000_0101), "|0|2|10|");
    // Nothing active: no permit. Atom 0 active: interact is allowed; with atom 6, a scheduled run is forbidden.
    let c = Case {
        action: PolicyAction::Interact,
        op: None,
        trigger: TriggerOrigin::Scheduled,
        taint: TaintSet::EMPTY,
        provider: Some(ProviderId::claude()),
        tokens_used: 1,
        mask: 0,
        grants: Vec::new(),
        recheck: false,
    };
    assert!(!c.forbid_holds());
    assert_eq!(c.eval().verdict, Verdict::Deny(DenyReason::NoPermit));
    assert_eq!(c.eval_with(1, TaintSet::EMPTY, &[]).verdict, Verdict::Allow);
    assert_eq!(
        c.eval_with(1 | (1 << 6), TaintSet::EMPTY, &[]).verdict,
        Verdict::Deny(DenyReason::Forbidden {
            rule_ids: vec![atom_id(6)]
        })
    );
    // The erroring atom errors only when active.
    assert_eq!(
        c.eval_with(1 | (1 << 10), TaintSet::EMPTY, &[]).verdict,
        Verdict::Deny(DenyReason::EvaluationError { count: 1 })
    );
}

mod slow {
    use super::*;

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(10_000))]

        #[test]
        fn p1_properties_10000(
            c in case_strategy(),
            pick in 0..grant_pool().len(),
            bits in 1u16..0x20,
            ask in 0..ASK_ATOMS.len(),
        ) {
            check_a(&c);
            check_b(&c, &grant_pool()[pick]);
            check_c(&c, bits);
            check_d(&c, ASK_ATOMS[ask]);
            check_e(&c);
        }
    }

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(256))]

        // The marker form equals a snapshot loaded from the active atoms alone.
        #[test]
        fn p1_marker_form_matches_loaded_subsets(c in case_strategy()) {
            let text: Vec<String> = (0..ATOMS.len())
                .filter(|k| c.mask & (1 << k) != 0)
                .map(|k| atom_text(k, false))
                .collect();
            let alone = engine(&text.join("\n"));
            let marked = c.eval();
            let loaded = c.eval_on(&alone, c.mask, c.taint, &c.grants);
            let ids = |e: &Evaluation| e.determining.iter().map(|r| r.rule_id.clone()).collect::<Vec<_>>();
            prop_assert_eq!(ids(&marked), ids(&loaded));
            prop_assert_eq!(marked.verdict, loaded.verdict);
            prop_assert_eq!(marked.raised, loaded.raised);
            prop_assert_eq!(marked.discharged, loaded.discharged);
        }
    }
}
