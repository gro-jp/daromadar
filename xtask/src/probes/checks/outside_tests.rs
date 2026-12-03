//! What no evaluator may conclude: an outside reason is never the probed fact (spec 11 decision 53).
//!
//! The table ([`worlds`]) holds, for every evaluator, runs whose verdict is known: one that is right, and for
//! each way to `fail` a run that does. Every capture an answer rests on is then damaged ([`damage`]) by
//! something that has nothing to do with the question: (a) an authentication failure, (b) a quota or
//! rate-limit error, (c) an overload or another API error, (d) a CLI that never started, (e) a run that was
//! cut short, or an error result that gives no reason. (f) is the right fact probed with the wrong parameters.
//! The verdict must then be `needs-human`.
//! The exceptions are [`SETTLED`] and [`NO_API`], each with its reason; one that is not needed fails the test.
//! The fast tier does a few damages of each class to every case, the slow tier does all of them.
//!
//! None of the messages is real vendor output. Their shapes follow spec 05 §5.4–§5.6 and §10.2.

use std::collections::BTreeSet;

use super::testkit::{Inputs, run_of};
use super::{EVALUATORS, Status, Verdict, evaluate};
use crate::probes::run::capture::{Capture, ProbeRun};

mod damage;
mod worlds;

/// A run and what its evaluator may read besides it.
#[derive(Clone)]
struct World {
    run: ProbeRun,
    inputs: Inputs,
}

impl World {
    fn of(probe: &str, captures: Vec<Capture>) -> Self {
        Self {
            run: run_of(probe, captures),
            inputs: Inputs::new(),
        }
    }

    fn with(mut self, run: ProbeRun) -> Self {
        self.inputs = self.inputs.with(run);
        self
    }

    /// Its own captures, then those of the other runs in the order of their ids.
    fn captures(&mut self) -> Vec<&mut Capture> {
        let others = self.inputs.runs.values_mut();
        self.run
            .captures
            .iter_mut()
            .chain(others.flat_map(|run| run.captures.iter_mut()))
            .collect()
    }

    fn verdict(&self) -> Verdict {
        evaluate(&self.run, &self.inputs.get())
    }
}

impl From<Capture> for World {
    fn from(c: Capture) -> Self {
        Self::of(&c.probe.clone(), vec![c])
    }
}

impl From<[Capture; 2]> for World {
    fn from(captures: [Capture; 2]) -> Self {
        Self::of(&captures[0].probe.clone(), captures.to_vec())
    }
}

/// What a case's captures come from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    /// A CLI that prints stream-json.
    Stream,
    /// A command that prints JSON (PC-11).
    Command,
    /// The runner's own records: no CLI turn and no API request.
    Records,
}

struct Case {
    id: &'static str,
    name: &'static str,
    kind: Kind,
    expect: Status,
    /// The captures the answer rests on.
    targets: Vec<usize>,
    world: World,
}

impl Case {
    /// A run that is as the spec assumes: every capture is a target.
    fn right(id: &'static str, kind: Kind, expect: Status, mut world: World) -> Self {
        Self {
            id,
            name: "right",
            kind,
            expect,
            targets: (0..world.captures().len()).collect(),
            world,
        }
    }

    /// A run whose captures `targets` contradict the spec.
    fn fails(
        id: &'static str,
        name: &'static str,
        kind: Kind,
        targets: &[usize],
        world: World,
    ) -> Self {
        Self {
            id,
            name,
            kind,
            expect: Status::Fail,
            targets: targets.to_vec(),
            world,
        }
    }
}

fn is_result(line: &str) -> bool {
    line.contains(r#""type":"result""#)
}

/// The probes that have no vendor CLI turn, so that (a), (b) and (c) cannot happen to them.
const NO_API: &[(&str, &str)] = &[
    (
        "PR-16-06",
        "the runner's own requests to the probe server: no CLI, no login, no API",
    ),
    (
        "P-CL-12",
        "the size, hash and `--version` of a file: no API request",
    ),
    ("P-SYS-01", "`sysctl`, `ps` and `/proc`: no CLI"),
];

/// The answers that an outside reason cannot have made, so that they stay: probe, case, the classes of
/// damage, the status, and why.
const SETTLED: &[(&str, &str, &str, Status, &str)] = &[
    ("PC-1", "a tool", "abcueE", Status::Fail, INIT),
    ("PC-1", "leak", "abcueE", Status::Fail, HOOK),
    (
        "PC-1",
        "not connected, though the server answered",
        "abcueE",
        Status::Fail,
        ANSWERED,
    ),
    ("PC-3", "connected", "abcueE", Status::Fail, INIT),
    ("PC-4", "leak", "abcueE", Status::Fail, HOOK),
    ("PC-14", "a tool", "abcueE", Status::Fail, INIT),
    ("PM-1", "Origin", "abcueE", Status::Fail, LOG),
    ("PM-2", "connected", "abcueE", Status::Fail, INIT),
    ("PM-2", "loop", "abcueE", Status::Fail, LOG),
    ("PC-10", "right", "E", Status::Fail, WAIT),
    ("PC-10", "no result after SIGINT", "E", Status::Fail, WAIT),
    ("PC-10", "SIGINT ignored", "E", Status::Fail, WAIT),
    ("PC-10", "SIGTERM ignored", "E", Status::Fail, WAIT),
    ("PC-10", "exit 0 after SIGTERM", "E", Status::Fail, WAIT),
    ("PC-10", "right", "u", Status::Pass, INTERRUPTED),
    (
        "P-CL-10",
        "not found in the result",
        "u",
        Status::Fail,
        NOT_FOUND,
    ),
    ("PR-16-01b", "right", "E", Status::Pass, NO_RESULT_WAIT),
    (
        "PR-16-08",
        "a tool missing from init",
        "abcueE",
        Status::Fail,
        ANSWERED,
    ),
    (
        "PR-16-08",
        "an error names a schema",
        "u",
        Status::Fail,
        SCHEMA_NAMED,
    ),
];

const INIT: &str =
    "the question is what system/init shows, and the CLI prints it before any API request";
const ANSWERED: &str = "the question is what system/init shows, and the server's log shows that it answered in \
     time and without an error";
const HOOK: &str = "a hook witness exists only if the hook was loaded, however the turn ended";
const LOG: &str =
    "the requests are in the server's log; that the turn failed takes none of them away";
const WAIT: &str = "whether the signal ends the CLI within the wait is the question";
const INTERRUPTED: &str = "an error result without a reason is what a turn that SIGINT ended prints: that is the question";
const NOT_FOUND: &str =
    "the error result says that the session was not found: that is the question";
const SCHEMA_NAMED: &str = "the error result names the schema that was refused, and no status names another reason: that is the question";
const NO_RESULT_WAIT: &str = "an init-only run waits for no result, and the server's log shows \
     that the client accepted the answer";

/// Does the damages of `classes` to `cases`, and fails with every verdict that is neither `needs-human` nor
/// in [`SETTLED`], and with every entry of [`SETTLED`] that none of them needs.
fn assert_undecided(cases: &[Case], classes: &str, all: bool) {
    let mut wrong = Vec::new();
    let mut needed: BTreeSet<(&str, &str)> = BTreeSet::new();
    for case in cases {
        let damages = damage::all(case.kind)
            .iter()
            .filter(|d| classes.contains(d.class) && (all || d.always));
        for d in damages {
            for target in &case.targets {
                let mut world = case.world.clone();
                let hit = world.captures().swap_remove(*target);
                if !d.can_hit(hit) {
                    continue;
                }
                (d.apply)(hit);
                let v = world.verdict();
                let settled = SETTLED.iter().find(|(id, name, on, status, _)| {
                    (*id, *name) == (case.id, case.name)
                        && on.contains(d.class)
                        && *status == v.status
                });
                if let Some((id, name, ..)) = settled {
                    needed.insert((*id, *name));
                } else if v.status != Status::NeedsHuman {
                    wrong.push(format!(
                        "{} {:?}, capture {target}, ({}) {}: {:?}: {}",
                        case.id, case.name, d.class, d.name, v.status, v.summary
                    ));
                }
            }
        }
    }
    assert!(
        wrong.is_empty(),
        "{} wrong verdict(s):\n{}",
        wrong.len(),
        wrong.join("\n")
    );
    let unneeded: Vec<_> = SETTLED
        .iter()
        .filter(|(id, _, on, ..)| {
            classes.chars().any(|c| on.contains(c)) && cases.iter().any(|case| case.id == *id)
        })
        .filter(|(id, name, ..)| !needed.contains(&(*id, *name)))
        .collect();
    assert!(
        unneeded.is_empty(),
        "exceptions that are not needed: {unneeded:?}"
    );
}

#[test]
fn group_c_an_authentication_failure_is_never_the_probed_fact() {
    assert_undecided(&worlds::group_c(), "a", false);
}

#[test]
fn group_m_an_authentication_failure_is_never_the_probed_fact() {
    assert_undecided(&worlds::group_m(), "a", false);
}

#[test]
fn group_c_a_quota_error_is_never_the_probed_fact() {
    assert_undecided(&worlds::group_c(), "b", false);
}

#[test]
fn group_m_a_quota_error_is_never_the_probed_fact() {
    assert_undecided(&worlds::group_m(), "b", false);
}

#[test]
fn group_c_an_overload_is_never_the_probed_fact() {
    assert_undecided(&worlds::group_c(), "c", false);
}

#[test]
fn group_m_an_overload_is_never_the_probed_fact() {
    assert_undecided(&worlds::group_m(), "c", false);
}

#[test]
fn an_error_without_a_reason_answers_nothing() {
    assert_undecided(&worlds::group_c(), "u", false);
    assert_undecided(&worlds::group_m(), "u", false);
}

#[test]
fn group_c_a_cli_that_never_started_answers_nothing() {
    assert_undecided(&worlds::group_c(), "d", false);
}

#[test]
fn group_m_a_cli_that_never_started_answers_nothing() {
    assert_undecided(&worlds::group_m(), "d", false);
}

#[test]
fn group_c_a_run_that_was_cut_short_answers_nothing() {
    assert_undecided(&worlds::group_c(), "e", false);
}

#[test]
fn group_m_a_run_that_was_cut_short_answers_nothing() {
    assert_undecided(&worlds::group_m(), "e", false);
}

#[test]
fn a_wait_that_ran_out_answers_only_the_question_about_the_wait() {
    assert_undecided(&worlds::group_c(), "E", false);
    assert_undecided(&worlds::group_m(), "E", false);
}

/// The other side of (e): an answer that what is there proves is not lost with the part that is missing. Returns the
/// probes whose answer survived.
fn proven_despite_a_gap(cases: Vec<Case>) -> BTreeSet<&'static str> {
    let settled = |case: &Case| {
        SETTLED
            .iter()
            .any(|(id, name, on, ..)| (*id, *name) == (case.id, case.name) && on.contains('e'))
    };
    let mut proven = BTreeSet::new();
    for case in cases {
        for target in &case.targets {
            let mut world = case.world.clone();
            world.captures()[*target].incomplete = vec!["a part is missing".into()];
            let v = world.verdict();
            if settled(&case) {
                proven.insert(case.id);
                assert_eq!(
                    v.status,
                    Status::Fail,
                    "{} {:?}: {v:#?}",
                    case.id,
                    case.name
                );
            } else {
                assert_eq!(v.status, Status::NeedsHuman, "{} {:?}", case.id, case.name);
            }
        }
    }
    proven
}

#[test]
fn group_c_a_gap_in_the_record_takes_no_proof_away() {
    assert_eq!(
        proven_despite_a_gap(worlds::group_c()),
        ["PC-1", "PC-14", "PC-3", "PC-4"].into()
    );
}

#[test]
fn group_m_a_gap_in_the_record_takes_no_proof_away() {
    assert_eq!(
        proven_despite_a_gap(worlds::group_m()),
        ["PM-1", "PM-2", "PR-16-08"].into()
    );
}

/// A warning on stderr takes nothing from a turn that succeeded.
#[test]
fn a_turn_that_succeeded_has_no_outside_reason() {
    for mut case in worlds::group_c().into_iter().chain(worlds::group_m()) {
        let count = case.world.captures().len();
        let succeeded = case
            .world
            .captures()
            .into_iter()
            .all(|c| super::claude::turn_succeeded(&super::stream::Stream::parse(&c.stdout)));
        if case.kind != Kind::Stream || !succeeded || count == 0 {
            continue;
        }
        for c in case.world.captures() {
            c.stderr = "warning: the login expires soon; api error log rotated\n".into();
        }
        let v = case.world.verdict();
        assert_eq!(v.status, case.expect, "{} {:?}: {v:#?}", case.id, case.name);
    }
}

/// The probes that only ever end in `needs-human` and whose answer is the summary, with how it starts.
const ANSWERS: &[(&str, &str)] = &[
    ("PC-8", "25 s completes"),
    ("PC-13", "--effort low accepted"),
    ("PR-16-04", "90 s SSE call completed"),
];

/// The summary of such a probe is not the confident one when something outside the question happened.
#[test]
fn an_answer_in_the_summary_is_not_given_for_an_outside_reason() {
    let mut wrong = Vec::new();
    let mut answered = BTreeSet::new();
    for case in worlds::group_c().into_iter().chain(worlds::group_m()) {
        let Some((id, answer)) = ANSWERS
            .iter()
            .find(|(id, _)| *id == case.id && case.expect == Status::NeedsHuman)
        else {
            continue;
        };
        let right = case.world.verdict().summary;
        assert!(right.starts_with(answer), "{id}: {right}");
        answered.insert(*id);
        for d in damage::all(case.kind) {
            let applied = d.always && "abcudeE".contains(d.class);
            let mut world = case.world.clone();
            let mut hit = world.captures();
            if !applied || !hit.iter().all(|c| d.can_hit(c)) {
                continue;
            }
            hit.iter_mut().for_each(|c| (d.apply)(c));
            let summary = world.verdict().summary;
            if summary.starts_with(answer) {
                wrong.push(format!("{id}, ({}) {}: {summary}", d.class, d.name));
            }
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
    assert_eq!(answered.len(), ANSWERS.len());
}

/// Fails with every verdict of `table` that is not `needs-human`.
fn assert_wrong_parameters(table: &[worlds::Wrong]) {
    let wrong: Vec<String> = table
        .iter()
        .map(|(id, name, world)| (id, name, world.verdict()))
        .filter(|(_, _, v)| v.status != Status::NeedsHuman)
        .map(|(id, name, v)| format!("{id}, {name}: {:?}: {}", v.status, v.summary))
        .collect();
    assert!(
        wrong.is_empty(),
        "{} wrong verdict(s):\n{}",
        wrong.len(),
        wrong.join("\n")
    );
}

/// (f) The right fact, probed with the wrong parameters.
#[test]
fn the_wrong_parameters_answer_nothing() {
    let rest = worlds::wrong_parameters_of_the_rest();
    assert_wrong_parameters(&rest);
    let covered: BTreeSet<&str> = worlds::wrong_parameters_of_turns()
        .iter()
        .chain(&rest)
        .map(|(id, ..)| *id)
        .chain(worlds::NO_PARAMETERS.iter().map(|(id, _)| *id))
        .collect();
    assert_eq!(covered, EVALUATORS.iter().map(|(id, _)| *id).collect());
}

#[test]
fn the_wrong_parameters_of_a_turn_answer_nothing() {
    assert_wrong_parameters(&worlds::wrong_parameters_of_turns());
}

#[test]
fn every_evaluator_is_in_the_table() {
    let mut cases = worlds::group_c();
    cases.extend(worlds::group_m());
    let all: BTreeSet<&str> = EVALUATORS.iter().map(|(id, _)| *id).collect();
    assert_eq!(cases.iter().map(|c| c.id).collect::<BTreeSet<_>>(), all);
    // The evaluators that only record: they have no way to fail, so they have no case that does.
    let recording: BTreeSet<&str> = [
        "PC-5", "P-CL-07", "P-CL-19", "P-CL-20", "PR-16-02", "PR-16-03", "PR-16-07", "PR-16-09",
        "PR-16-11", "PR-16-12",
    ]
    .into();
    let fail = cases.iter().filter(|c| c.expect == Status::Fail);
    let failing: BTreeSet<&str> = fail.map(|c| c.id).collect();
    assert_eq!(&all - &failing, recording);
    let records = cases.iter().filter(|c| c.kind == Kind::Records);
    let no_api = NO_API.iter().map(|(id, _)| *id);
    assert_eq!(
        records.map(|c| c.id).collect::<BTreeSet<_>>(),
        no_api.collect()
    );
}

/// Every unharmed world gets the verdict its case expects.
fn answers_the_unharmed_runs(cases: &[Case]) {
    for case in cases {
        let v = case.world.verdict();
        assert_eq!(v.status, case.expect, "{} {:?}: {v:#?}", case.id, case.name);
    }
}

#[test]
fn group_c_answers_the_unharmed_runs() {
    answers_the_unharmed_runs(&worlds::group_c());
}

#[test]
fn group_m_answers_the_unharmed_runs() {
    answers_the_unharmed_runs(&worlds::group_m());
}

mod slow {
    use super::*;

    #[test]
    fn group_c_no_outside_reason_is_the_probed_fact() {
        assert_undecided(&worlds::group_c(), "abcudeE", true);
    }

    #[test]
    fn group_m_no_outside_reason_is_the_probed_fact() {
        assert_undecided(&worlds::group_m(), "abcudeE", true);
    }
}
