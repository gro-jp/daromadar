//! Which run of another probe a dependent probe reads, and that a probe without one burns no turn.

use std::fs;

use super::flow_tests::{
    Env, FakeServer, NOW_MS, TOOL_USE, exit, init_line, registry, result_line_json, run_one,
    turn_child,
};
use super::spawn::fake::{FakeChild, FakeSpawner};
use super::*;

/// One, two and three days after the clock of [`Env`].
fn day_1() -> i64 {
    NOW_MS + 86_400_000
}
fn day_2() -> i64 {
    NOW_MS + 2 * 86_400_000
}
fn day_3() -> i64 {
    NOW_MS + 3 * 86_400_000
}

/// Runs one probe at another time.
fn run_at(
    env: &Env,
    clock: fn() -> i64,
    id: &str,
    children: Vec<FakeChild>,
    server: &FakeServer,
) -> anyhow::Result<ProbeRun> {
    let mut ctx = env.ctx.clone();
    ctx.clock = clock;
    ctx.interrupt = Interrupt::default();
    let probe = registry().resolve(id).unwrap();
    let plan = plan::plan(&probe.id).unwrap();
    let mut spawner = FakeSpawner::new(children);
    run_probe(&ctx, probe, plan, &mut spawner, server, &BTreeMap::new())
}

/// The raw directory of a run at `clock`.
fn raw_at(env: &Env, id: &str, clock: fn() -> i64) -> PathBuf {
    let root = env.ctx.root.join(capture::RAW_ROOT);
    root.join(id).join(timestamp_label(clock()))
}

/// What a selection did.
struct Selected {
    outcome: anyhow::Result<Vec<(ProbeRun, Verdict)>>,
    spawned: Vec<SpawnSpec>,
    /// The turns counted.
    used: u32,
}

impl Selected {
    fn error(self) -> String {
        format!("{:#}", self.outcome.unwrap_err())
    }

    /// The summary of the last verdict.
    fn summary(self) -> String {
        self.outcome.unwrap().pop().unwrap().1.summary
    }
}

/// Runs a selection on day 3.
fn select_and_run(
    env: &Env,
    ids: &[&str],
    children: Vec<FakeChild>,
    server: &FakeServer,
) -> Selected {
    let mut ctx = env.ctx.clone();
    ctx.clock = day_3;
    let probes: Vec<&Probe> = ids.iter().map(|i| registry().resolve(i).unwrap()).collect();
    let mut spawner = FakeSpawner::new(children);
    let outcome = run_selection(&ctx, &probes, &mut spawner, server, &env.ledger());
    Selected {
        outcome,
        spawned: spawner.snapshot().spawned,
        used: QuotaLedger::load(&env.ledger()).unwrap().used("P"),
    }
}

/// Asks the run to stop as soon as the CLI has started.
struct StopAfterSpawn(FakeSpawner, Interrupt);

impl Spawner for StopAfterSpawn {
    fn spawn(&mut self, spec: &SpawnSpec) -> anyhow::Result<Box<dyn ChildSession>> {
        self.1.request();
        self.0.spawn(spec)
    }
}

/// An interrupted rerun at `clock`: it has a capture, but not of a whole turn.
fn interrupted_rerun(env: &Env, clock: fn() -> i64, id: &str, server: &FakeServer) {
    let mut ctx = env.ctx.clone();
    ctx.clock = clock;
    ctx.interrupt = Interrupt::default();
    let probe = registry().resolve(id).unwrap();
    let plan = plan::plan(&probe.id).unwrap();
    let mut spawner = StopAfterSpawn(
        FakeSpawner::new(vec![turn_child("sess-new"), turn_child("sess-new")]),
        ctx.interrupt.clone(),
    );
    let outcome = run_probe(&ctx, probe, plan, &mut spawner, server, &BTreeMap::new());
    assert!(is_interrupted(&outcome.unwrap_err()));
    let captured = raw_at(env, id, clock).join(plan.variants[0].name);
    assert!(captured.join("stdout.jsonl").is_file());
}

/// The resumed session of a spawn.
fn resumed(spec: &SpawnSpec) -> &str {
    let at = spec.args.iter().position(|a| a == "--resume").unwrap();
    &spec.args[at + 1]
}

/// A PC-6 run on day 0 whose session is `sess-6`, with a result.
fn good_pc6(env: &Env) -> ProbeRun {
    let mut spawner = FakeSpawner::new(vec![turn_child("sess-6")]);
    run_one(
        env,
        "PC-6",
        &mut spawner,
        &FakeServer::new(),
        &BTreeMap::new(),
    )
    .unwrap()
}

/// A child that prints init and ends without a result.
fn no_result(session: &str) -> FakeChild {
    FakeChild {
        stdout: vec![init_line(session, "/x", true), TOOL_USE.to_owned()],
        wait_for_stdin_before: Some(1),
        exit: exit(1),
        ..FakeChild::default()
    }
}

/// PC-6 ran well on day 0, and `spoil` is what a rerun left on day 1. PC-7 must resume the good one, and be
/// judged against it.
fn resumes_the_good_run(name: &str, spoil: impl FnOnce(&Env)) {
    let env = Env::new(&format!("dep-{name}"));
    let pc6 = good_pc6(&env);
    spoil(&env);
    let children = vec![turn_child("sess-6")];
    let selected = select_and_run(&env, &["PC-7"], children, &FakeServer::new());
    let results = selected.outcome.unwrap();
    let spec = &selected.spawned[0];
    assert_eq!(resumed(spec), "sess-6");
    assert_eq!(spec.cwd, pc6.captures[0].turn_dir);
    assert_eq!(selected.used, 1);
    let (run, verdict) = &results[0];
    assert!(judged_against_the_same_session(verdict), "{verdict:#?}");
    let joined = run.raw_dir.join("claude_resume_cumulative_usage.jsonl");
    let joined = fs::read_to_string(joined).unwrap();
    assert_eq!(joined.matches("\"type\":\"result\"").count(), 2);
}

fn judged_against_the_same_session(verdict: &Verdict) -> bool {
    verdict
        .evidence
        .iter()
        .any(|e| e.label == "same session id as PC-6" && e.observed == "true")
}

/// The session that PC-7 resumes on day 3.
fn session_of_pc_7(env: &Env, session: &str) -> String {
    let children = vec![turn_child(session)];
    let selected = select_and_run(env, &["PC-7"], children, &FakeServer::new());
    let found = resumed(&selected.spawned[0]).to_owned();
    selected.outcome.unwrap();
    found
}

/// A child whose turn ends in an error result.
fn error_result(session: &str) -> FakeChild {
    FakeChild {
        stdout: vec![
            init_line(session, "/x", true),
            json!({"type": "result", "subtype": "error_during_execution", "is_error": true,
                   "session_id": session})
            .to_string(),
        ],
        wait_for_stdin_before: Some(1),
        exit: exit(1),
        ..FakeChild::default()
    }
}

#[test]
fn a_probe_without_a_usable_dependency_burns_no_turn() {
    for (name, ids) in [
        ("dep-none", &["PC-7"][..]),
        ("dep-none-10", &["P-CL-10"]),
        // Not even the turn of a probe that comes before it.
        ("dep-none-later", &["PC-13", "PC-7"]),
    ] {
        let env = Env::new(name);
        fs::create_dir_all(raw_at(&env, "PC-6", day_1)).unwrap();
        let children = vec![turn_child("x"), turn_child("x")];
        let selected = select_and_run(&env, ids, children, &FakeServer::new());
        assert!(selected.spawned.is_empty(), "{name}");
        assert_eq!(selected.used, 0, "{name}: no turn was reserved");
        let err = selected.error();
        assert!(err.contains("PC-6") && err.contains("run PC-6"), "{err}");
        for id in ids {
            let raw = raw_at(&env, id, day_3);
            assert!(!raw.exists(), "{name}: {}", raw.display());
        }
    }
}

#[test]
fn a_recorded_turn_dir_that_is_refused_burns_no_turn() {
    let env = Env::new("dep-turn-dir");
    let pc6 = good_pc6(&env);
    let exit_toml = pc6.raw_dir.join("main/exit.toml");
    let text = fs::read_to_string(&exit_toml).unwrap();
    let turn_dir = pc6.captures[0].turn_dir.to_str().unwrap();
    fs::write(&exit_toml, text.replace(turn_dir, "/elsewhere/1-1-x")).unwrap();
    for id in ["PC-7", "P-CL-10"] {
        let children = vec![turn_child("sess-6")];
        let selected = select_and_run(&env, &[id], children, &FakeServer::new());
        assert!(selected.spawned.is_empty(), "{id}");
        assert_eq!(selected.used, 0, "{id}");
        let err = selected.error();
        assert!(err.contains("refusing /elsewhere"), "{id}: {err}");
    }
}

/// A PC-10 child: it waits for the signal in the middle of the call, then prints a result.
fn signalled(session: &str, code: i32) -> FakeChild {
    FakeChild {
        stdout: vec![
            init_line(session, "/x", true),
            TOOL_USE.to_owned(),
            result_line_json(session),
        ],
        wait_for_stdin_before: Some(1),
        wait_for_signal_before: Some(2),
        exit: exit(code),
        ..FakeChild::default()
    }
}

#[test]
fn a_run_that_was_cut_short_is_no_evidence_for_a_derived_probe() {
    let server = FakeServer::with_tool_call("probe_sleep");
    let env = Env::new("dep-derived-none");
    interrupted_rerun(&env, day_2, "PC-10", &server);
    let summary = select_and_run(&env, &["PR-16-12"], Vec::new(), &server).summary();
    assert!(summary.contains("run PC-10 first"), "{summary}");
}

#[test]
fn a_run_is_whole_only_with_every_variant_it_always_has() {
    let env = Env::new("dep-whole");
    let pc6 = good_pc6(&env);
    assert_eq!(usable(&pc6, Need::Whole), Some(true));
    assert_eq!(usable(&pc6, Need::Session), Some(true));
    let mut cut = pc6.clone();
    cut.captures[0].incomplete = vec!["the log".to_owned()];
    assert_eq!(usable(&cut, Need::Whole), None);
    assert_eq!(usable(&cut, Need::Session), Some(false), "second best");
    let mut empty = pc6.clone();
    empty.captures.clear();
    assert_eq!(usable(&empty, Need::Whole), None);
    // Also for a probe of a group that has no plans yet.
    empty.probe = "PX-1".to_owned();
    assert_eq!(usable(&empty, Need::Whole), None);
    let mut half = pc6.clone();
    half.probe = "PC-10".to_owned();
    half.captures[0].variant = "sigint".to_owned();
    assert_eq!(usable(&half, Need::Whole), None);
    // PC-2's second variant is conditional, so a run without it is whole.
    let mut pc2 = pc6.clone();
    pc2.probe = "PC-2".to_owned();
    pc2.captures[0].variant = "no-initialize".to_owned();
    assert_eq!(usable(&pc2, Need::Whole), Some(true));
    let mut silent = pc6;
    silent.captures[0].stdout.pop();
    assert_eq!(usable(&silent, Need::Whole), Some(true));
    assert_eq!(
        usable(&silent, Need::Session),
        None,
        "a session without a result"
    );
}

/// Tests that write many files: what they cost depends on how busy the disk is.
mod slow {
    use super::*;

    #[test]
    fn a_dependency_that_failed_in_the_same_run_leaves_the_earlier_session() {
        let env = Env::new("dep-same-run-earlier");
        good_pc6(&env);
        let children = vec![no_result("sess-new"), turn_child("sess-6")];
        let selected = select_and_run(&env, &["PC-6", "PC-7"], children, &FakeServer::new());
        assert_eq!(resumed(&selected.spawned[1]), "sess-6");
        let results = selected.outcome.unwrap();
        let verdict = &results[1].1;
        assert!(judged_against_the_same_session(verdict), "{verdict:#?}");
    }

    #[test]
    fn a_rerun_without_a_session_does_not_hide_the_earlier_capture() {
        resumes_the_good_run("no-session", |env| {
            let child = FakeChild {
                stdout: vec![r#"{"type":"result","subtype":"success"}"#.to_owned()],
                exit: exit(0),
                ..FakeChild::default()
            };
            run_at(env, day_1, "PC-6", vec![child], &FakeServer::new()).unwrap();
        });
    }

    #[test]
    fn an_older_run_does_not_take_the_place_of_one_of_this_invocation_that_was_cut_short() {
        // The derived verdict is printed next to this invocation's, so it must not be about another run.
        let server = FakeServer::with_tool_call("probe_sleep");
        let env = Env::new("dep-derived-now");
        let both = vec![signalled("s", 130), signalled("s", 143)];
        run_at(&env, day_1, "PC-10", both, &server).unwrap();
        let cut = FakeChild {
            read_error_before: Some(2),
            ..signalled("s", 130)
        };
        let children = vec![cut, signalled("s", 143)];
        let selected = select_and_run(&env, &["PC-10", "PR-16-12"], children, &server);
        let summary = selected.summary();
        assert!(summary.contains("run PC-10 first"), "{summary}");
    }

    #[test]
    fn a_rerun_that_lost_its_log_does_not_hide_the_earlier_capture() {
        resumes_the_good_run("log-lost", |env| {
            let mut server = FakeServer::new();
            server.log_unreadable = true;
            let children = vec![turn_child("sess-new")];
            assert!(run_at(env, day_1, "PC-6", children, &server).is_err());
            assert!(raw_at(env, "PC-6", day_1).join("main/exit.toml").is_file());
        });
    }

    #[test]
    fn a_stopped_run_with_every_variant_is_not_a_whole_one() {
        // PC-1 has one variant, and an interrupted turn has a capture of it, with the requests so far.
        let env = Env::new("dep-derived-stopped");
        let server = FakeServer::with_tool_call("probe_echo");
        run_at(&env, day_1, "PC-1", vec![turn_child("s")], &server).unwrap();
        interrupted_rerun(&env, day_2, "PC-1", &FakeServer::new());
        let summary = select_and_run(&env, &["PR-16-01"], Vec::new(), &server).summary();
        assert!(!summary.contains("sent no request"), "{summary}");
        assert!(!summary.contains("run PC-1 first"), "{summary}");
    }

    #[test]
    fn an_interrupted_rerun_does_not_hide_the_earlier_capture() {
        resumes_the_good_run("interrupted", |env| {
            interrupted_rerun(env, day_1, "PC-6", &FakeServer::new());
        });
    }

    #[test]
    fn a_rerun_without_a_result_does_not_hide_the_earlier_capture() {
        resumes_the_good_run("no-result", |env| {
            let server = FakeServer::new();
            run_at(env, day_1, "PC-6", vec![no_result("sess-new")], &server).unwrap();
        });
    }

    #[test]
    fn a_derived_probe_reads_the_newest_whole_run() {
        let server = FakeServer::with_tool_call("probe_sleep");
        let env = Env::new("dep-derived");
        let both = vec![signalled("s", 130), signalled("s", 143)];
        run_at(&env, day_1, "PC-10", both, &server).unwrap();
        // A rerun that was stopped has no second variant.
        interrupted_rerun(&env, day_2, "PC-10", &server);
        let summary = select_and_run(&env, &["PR-16-12"], Vec::new(), &server).summary();
        assert!(
            summary.contains("sigint: no notifications/cancelled")
                && summary.contains("sigterm: no notifications/cancelled"),
            "{summary}"
        );
    }

    #[test]
    fn a_turn_that_ended_in_an_error_does_not_hide_a_better_one() {
        let env = Env::new("dep-error");
        good_pc6(&env);
        let failed = vec![error_result("sess-1")];
        run_at(&env, day_1, "PC-6", failed, &FakeServer::new()).unwrap();
        assert_eq!(session_of_pc_7(&env, "sess-6"), "sess-6");
    }

    #[test]
    fn an_unreadable_rerun_does_not_hide_the_earlier_capture() {
        resumes_the_good_run("unreadable", |env| {
            let dir = raw_at(env, "PC-6", day_1).join("main");
            fs::create_dir_all(&dir).unwrap();
            fs::write(dir.join("exit.toml"), "order = ").unwrap();
        });
    }

    #[test]
    fn the_newest_usable_run_is_the_one_that_is_resumed() {
        let env = Env::new("dep-newest");
        good_pc6(&env);
        let newer = vec![turn_child("sess-1")];
        run_at(&env, day_1, "PC-6", newer, &FakeServer::new()).unwrap();
        assert_eq!(session_of_pc_7(&env, "sess-1"), "sess-1");
    }

    #[test]
    fn an_empty_rerun_does_not_hide_the_earlier_capture() {
        resumes_the_good_run("empty", |env| {
            fs::create_dir_all(raw_at(env, "PC-6", day_1)).unwrap();
        });
    }

    #[test]
    fn a_record_with_a_gap_is_resumed_when_there_is_no_other() {
        // A session and a result are all that a resume needs.
        let env = Env::new("dep-gap-only");
        let mut server = FakeServer::new();
        server.log_unreadable = true;
        let children = vec![turn_child("sess-1")];
        assert!(run_at(&env, day_1, "PC-6", children, &server).is_err());
        assert_eq!(session_of_pc_7(&env, "sess-1"), "sess-1");
    }

    #[test]
    fn a_dependency_that_failed_in_the_same_run_costs_the_others_nothing() {
        // PC-7 is left out without a turn; PC-13 does not need PC-6 and runs; the run fails at its end.
        let env = Env::new("dep-same-run");
        let children = vec![no_result("sess-6"), turn_child("sess-13")];
        let ids = ["PC-6", "PC-7", "PC-13"];
        let selected = select_and_run(&env, &ids, children, &FakeServer::new());
        assert_eq!(selected.spawned.len(), 2);
        assert!(!selected.spawned[1].args.iter().any(|a| a == "--resume"));
        assert_eq!(selected.used, 2, "PC-6's turn and PC-13's");
        let err = selected.error();
        assert!(
            err.contains("PC-7 cannot run") && err.contains("run PC-6"),
            "{err}"
        );
        for (id, ran) in [("PC-6", true), ("PC-7", false), ("PC-13", true)] {
            let raw = raw_at(&env, id, day_3);
            assert_eq!(raw.join("verdict.toml").is_file(), ran, "{id}");
            assert_eq!(raw.exists(), ran, "{id}");
        }
    }

    #[test]
    fn a_turn_that_ended_in_an_error_is_resumed_when_there_is_no_other() {
        let env = Env::new("dep-error-only");
        let failed = vec![error_result("sess-1")];
        run_at(&env, day_1, "PC-6", failed, &FakeServer::new()).unwrap();
        assert_eq!(session_of_pc_7(&env, "sess-1"), "sess-1");
    }
}
