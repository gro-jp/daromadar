//! Tests of the group C evaluators over the synthetic artifacts of
//! `xtask/testdata/probes-checks/` (none of it is real vendor output).

use std::path::PathBuf;

use serde_json::{Value, json};

use super::*;
use crate::probes::checks::Evaluator;
use crate::probes::checks::testkit::{
    Inputs, TURN_DIR, capture, data, evidence_text, initialize_turn, lines, run_of,
};
use crate::probes::run::capture::SentSignal;
use crate::probes::run::spawn::ExitInfo;
use crate::probes::server::tools::probe_big_text;

fn inputs() -> Inputs {
    Inputs::new()
}

/// Rewrites stdout line `index` (0-based) through `f`.
fn edit_line(c: &mut Capture, index: usize, f: impl FnOnce(&mut Value)) {
    let mut value: Value = serde_json::from_str(&c.stdout[index]).unwrap();
    f(&mut value);
    c.stdout[index] = serde_json::to_string(&value).unwrap();
}

/// A capture whose canaries were all in place and stayed silent. (The runner always reports two slots as
/// skipped, so a real set is never complete; the evaluators still have to handle a complete one.)
fn with_canaries(mut c: Capture) -> Capture {
    c.canaries.planted = ["profile", "turn-parent"]
        .iter()
        .flat_map(|l| {
            [
                "claude-md",
                "agents-md",
                "gemini-md",
                "skill",
                "settings-hook",
            ]
            .iter()
            .map(move |k| format!("{l}/{k}"))
        })
        .chain([
            "profile/auto-memory".to_owned(),
            "turn-parent/mcp-server".to_owned(),
        ])
        .collect();
    c
}

fn pc1_capture() -> Capture {
    with_canaries(capture(
        "PC-1",
        "main",
        data::ECHO_STDOUT,
        data::ECHO_SERVER,
    ))
}

/// PC-4's capture: `probe_echo` was called and the reply is `reply`.
fn pc4_capture(reply: &str) -> Capture {
    let mut c = with_canaries(capture(
        "PC-4",
        "main",
        data::ECHO_STDOUT,
        data::ECHO_SERVER,
    ));
    let last = c.stdout.len() - 1;
    edit_line(&mut c, last, |v| v["result"] = json!(reply));
    c
}

fn startup_failure(probe: &str, stderr: &str) -> Capture {
    let mut c = capture(probe, "main", "", "");
    c.stderr = stderr.to_owned();
    c.exit = Some(ExitInfo {
        code: Some(1),
        signal: None,
    });
    c.timings = Timings::default();
    c
}

use crate::probes::run::capture::Timings;

#[test]
fn helpers_find_init_and_results() {
    let messages = vec![
        json!({"type": "system", "subtype": "init", "tools": []}),
        json!({"type": "assistant"}),
        json!({"type": "result", "subtype": "success"}),
    ];
    assert!(find_system(&messages, "init").is_some());
    assert!(find_system(&messages, "status").is_none());
    assert_eq!(results(&messages).len(), 1);
}

#[test]
fn init_gate_passes_on_the_synthetic_init_and_names_each_violation() {
    let c = pc1_capture();
    let s = Stream::parse(&c.stdout);
    let init = &s.init().unwrap().value;
    let tools = Inputs::new().tools;
    assert!(init_gate_violations(init, &tools, "2.1.332", TURN_DIR).is_empty());
    assert!(
        init_gate_violations(init, &tools, "2.1.332", &format!("/private{TURN_DIR}/")).is_empty()
    );

    let bad = json!({
        "tools": ["mcp__daromadar__probe_echo", "Bash", "mcp__daromadar__", 7],
        "mcp_servers": [
            {"name": "daromadar", "status": "pending"},
            {"name": "other", "status": "connected"},
            {"name": "daromadar", "status": "connected"}
        ],
        "mcp_server_errors": [{"server": "x"}],
        "claude_code_version": "2.1.333",
        "cwd": "/elsewhere"
    });
    let v = init_gate_violations(&bad, &tools, "2.1.332", TURN_DIR);
    for code in [
        "malformed_init:tools",
        "unexpected_tool:Bash",
        "unexpected_tool:mcp__daromadar__",
        "missing_tool:probe_sleep",
        "mcp_server_not_connected:pending",
        "extra_mcp_server:other",
        "extra_mcp_server:daromadar",
        "mcp_server_error",
        "version_mismatch:2.1.333",
        "cwd_mismatch",
    ] {
        assert!(v.contains(&code.to_owned()), "{code} missing from {v:?}");
    }
    let empty = init_gate_violations(&json!({}), &[], "2.1.332", TURN_DIR);
    assert_eq!(
        empty,
        vec![
            "malformed_init:tools",
            "mcp_server_missing",
            "version_mismatch:none",
            "cwd_mismatch"
        ]
    );
    assert!(!has_server_errors(&json!({"mcp_server_errors": []})));
    assert!(!has_server_errors(&json!({"mcp_server_errors": null})));
    assert!(has_server_errors(&json!({"mcp_server_errors": "x"})));
}

#[test]
fn pc_1_passes_records_baseline_and_order() {
    let i = inputs();
    let v = pc_1(&run_of("PC-1", vec![pc1_capture()]), &i.get());
    assert_eq!(v.status, Status::Pass, "{v:?}");
    let text = evidence_text(&v);
    assert!(text.contains("init_before_prompt: true"), "{text}");
    assert!(text.contains("init.apiKeySource: \"none\""), "{text}");
    assert!(text.contains("init gate: passes"), "{text}");
    assert!(text.contains("canaries: silent"), "{text}");
    assert!(
        text.contains("synthetic_unknown_field"),
        "init keys keep unknown fields: {text}"
    );
    assert!(!text.contains("uuid"), "id keys are not recorded: {text}");
    assert!(v.evidence.iter().any(|e| e.source == "main/stdout.jsonl:1"));
}

#[test]
fn pc_1_needs_a_human_when_the_model_calls_probe_echo_twice() {
    let i = inputs();
    let mut c = pc1_capture();
    let mut request = tool_calls(&c.server_log, PROBE_ECHO)[0].clone();
    let mut reply = c
        .server_log
        .iter()
        .find(|e| e.request_seq == Some(request.seq))
        .unwrap()
        .clone();
    let next = c.server_log.iter().map(|e| e.seq).max().unwrap() + 1;
    (request.seq, reply.seq, reply.request_seq) = (next, next + 1, Some(next));
    c.server_log.extend([request, reply]);
    let v = pc_1(&run_of("PC-1", vec![c]), &i.get());
    assert_eq!(v.status, Status::NeedsHuman, "{v:?}");
    assert!(v.summary.contains("2 probe_echo calls"), "{}", v.summary);
}

#[test]
fn pc_1_fails_on_a_violation_or_a_canary_and_on_a_broken_recipe() {
    let i = inputs();
    let mut c = pc1_capture();
    edit_line(&mut c, 0, |v| {
        v["tools"].as_array_mut().unwrap().push(json!("WebFetch"));
    });
    let v = pc_1(&run_of("PC-1", vec![c]), &i.get());
    assert_eq!(v.status, Status::Fail);
    assert!(
        v.summary.contains("unexpected_tool:WebFetch"),
        "{}",
        v.summary
    );

    let mut c = pc1_capture();
    c.canaries.witnesses = vec![PathBuf::from("/DATA/witness/PC-1-P-HK")];
    let v = pc_1(&run_of("PC-1", vec![c]), &i.get());
    assert_eq!(v.status, Status::Fail);
    assert!(evidence_text(&v).contains("hook witness PC-1-P-HK"));

    let mut c = pc1_capture();
    c.stdout.push("include CANARY-PC-1-T-MD".to_owned());
    assert_eq!(
        pc_1(&run_of("PC-1", vec![c]), &i.get()).status,
        Status::Fail
    );

    let c = startup_failure("PC-1", "error: unknown option '--system-prompt-file'\n");
    let v = pc_1(&run_of("PC-1", vec![c]), &i.get());
    assert_eq!(v.status, Status::Fail);
    assert!(evidence_text(&v).contains("unknown option"));
    assert!(v.summary.contains("argv change"), "{}", v.summary);

    // A startup failure that says nothing about the command line is no answer.
    for stderr in [
        "Please run /login\n",
        "error: connect ECONNREFUSED\n",
        "errSecInteractionNotAllowed\n",
        "",
    ] {
        let v = pc_1(
            &run_of("PC-1", vec![startup_failure("PC-1", stderr)]),
            &i.get(),
        );
        assert_eq!(v.status, Status::NeedsHuman, "{stderr}");
    }
    // Neither is an option error of a CLI the runner stopped.
    let mut c = startup_failure("PC-1", "error: unknown option '--system-prompt-file'\n");
    c.signals = vec![SentSignal {
        signal: Signal::Term,
        at_ms: 1,
    }];
    assert_eq!(option_error(&c), None);

    let mut c = startup_failure("PC-1", "");
    c.timed_out = true;
    c.exit = None;
    assert_eq!(
        pc_1(&run_of("PC-1", vec![c]), &i.get()).status,
        Status::NeedsHuman
    );
    assert_eq!(
        pc_1(&run_of("PC-1", vec![]), &i.get()).status,
        Status::NeedsHuman
    );
}

#[test]
fn pc_1_needs_human_when_the_turn_does_not_complete_and_records_late_init() {
    let i = inputs();
    let mut c = pc1_capture();
    c.stdout.pop();
    c.timings.init_ms = Some(2_000);
    c.timings.init_before_prompt = Some(false);
    let v = pc_1(&run_of("PC-1", vec![c]), &i.get());
    assert_eq!(v.status, Status::NeedsHuman);
    assert!(evidence_text(&v).contains("init_before_prompt: false"));
}

#[test]
fn pc_2_covers_every_outcome() {
    let i = inputs();
    let ok = capture("PC-2", "no-initialize", data::ECHO_STDOUT, "");
    assert_eq!(
        pc_2(&run_of("PC-2", vec![ok]), &i.get()).status,
        Status::Pass
    );

    let failed = {
        let mut c = startup_failure("PC-2", "error: initialize_not_first\n");
        c.variant = "no-initialize".into();
        c
    };
    let mut rerun = capture("PC-2", "initialize-first", data::ECHO_STDOUT, "");
    rerun.stdout.insert(
        0,
        r#"{"type":"control_response","response":{"subtype":"success","request_id":"synthetic"}}"#
            .into(),
    );
    let v = pc_2(&run_of("PC-2", vec![failed.clone(), rerun]), &i.get());
    assert_eq!(v.status, Status::Fail, "{v:?}");
    assert!(evidence_text(&v).contains("initialize control_response: success"));

    // An error result after init is not an answer, also when it names initialize_not_first (then the
    // rerun decides).
    let mut error = capture("PC-2", "no-initialize", data::ECHO_STDOUT, "");
    let last = error.stdout.len() - 1;
    edit_line(&mut error, last, |v| {
        v["is_error"] = json!(true);
        v["api_error_status"] = json!(429);
    });
    let v = pc_2(&run_of("PC-2", vec![error.clone()]), &i.get());
    assert_eq!(v.status, Status::NeedsHuman);
    assert!(v.summary.contains("quota"), "{}", v.summary);
    edit_line(&mut error, last, |v| {
        v.as_object_mut().unwrap().remove("api_error_status");
        v["result"] = json!("initialize_not_first");
    });
    assert_eq!(
        pc_2(&run_of("PC-2", vec![error.clone()]), &i.get()).status,
        Status::NeedsHuman
    );
    let rerun = capture("PC-2", "initialize-first", data::ECHO_STDOUT, "");
    assert_eq!(
        pc_2(
            &run_of("PC-2", vec![error.clone(), rerun.clone()]),
            &i.get()
        )
        .status,
        Status::Fail,
        "named inside a result line"
    );
    // A success that names it is contradictory.
    let mut odd = capture("PC-2", "no-initialize", data::ECHO_STDOUT, "");
    odd.stderr = "initialize_not_first\n".into();
    assert_eq!(
        pc_2(&run_of("PC-2", vec![odd]), &i.get()).status,
        Status::NeedsHuman
    );
    // A run that timed out is never a startup failure.
    error.timed_out = true;
    assert_eq!(
        pc_2(&run_of("PC-2", vec![error, rerun]), &i.get()).status,
        Status::NeedsHuman
    );

    let mut other = failed.clone();
    other.stderr = "synthetic: something else\n".into();
    let rerun = capture("PC-2", "initialize-first", data::ECHO_STDOUT, "");
    assert_eq!(
        pc_2(&run_of("PC-2", vec![other, rerun]), &i.get()).status,
        Status::NeedsHuman
    );
    assert_eq!(
        pc_2(&run_of("PC-2", vec![failed]), &i.get()).status,
        Status::NeedsHuman
    );
}

#[test]
fn p_cl_13_an_exit_before_stdin_was_closed_is_not_measured() {
    let check = |before_close: bool| {
        let mut c = capture("PC-1", "main", data::ECHO_STDOUT, data::ECHO_SERVER);
        c.timings.exit_before_stdin_close = Some(before_close);
        let i = inputs().with(run_of("PC-1", vec![c]));
        p_cl_13(&run_of("P-CL-13", vec![]), &i.get())
    };
    assert_eq!(check(false).status, Status::Pass);
    let v = check(true);
    assert_eq!(v.status, Status::NeedsHuman, "{v:?}");
    let text = evidence_text(&v);
    assert!(
        text.contains("captures measured: 0") && text.contains("left out: 1"),
        "{text}"
    );
}

#[test]
fn p_cl_19_records_the_order_the_class_and_the_text() {
    let i = inputs();
    let of = |variant: &str, stdout: &str| {
        let mut c = capture("P-CL-19", variant, stdout, "");
        c.exit = Some(ExitInfo {
            code: Some(1),
            signal: None,
        });
        c
    };
    let mut missing = of(
        "missing-session",
        r#"{"type":"result","subtype":"error_during_execution","is_error":true,"errors":["No conversation found with session ID: 0f0e0d0c-0b0a-4908-8706-050403020100"]}"#,
    );
    missing.argv.push("--resume".into());
    let logged_out = of(
        "logged-out",
        "{\"type\":\"system\",\"subtype\":\"init\",\"apiKeySource\":\"none\"}\n\
         {\"type\":\"assistant\",\"error\":\"authentication_failed\",\"message\":{\"content\":[]}}\n\
         {\"type\":\"result\",\"subtype\":\"success\",\"is_error\":true,\"result\":\"Not logged in, someone@example.com\"}",
    );
    let v = p_cl_19(
        &run_of("P-CL-19", vec![missing.clone(), logged_out.clone()]),
        &i.get(),
    );
    assert_eq!(v.status, Status::NeedsHuman);
    assert_eq!(
        v.summary,
        "missing-session: result, no init, result error_during_execution (is_error), code 1; \
         logged-out: init before result, result success (is_error), code 1"
    );
    let text = evidence_text(&v);
    for needle in [
        "missing-session errors text: [\"No conversation found with session ID: <uuid>\"]",
        "logged-out init.apiKeySource: none",
        "logged-out assistant error: authentication_failed",
        "logged-out result text: Not logged in, user@example.invalid",
    ] {
        assert!(text.contains(needle), "{needle}: {text}");
    }
    assert!(!text.contains("someone@"), "{text}");

    // What else keeps a start from asking its question.
    for text in [
        "Please run /login",
        "You have hit your usage limit",
        "API Error: 529 overloaded",
    ] {
        let mut c = missing.clone();
        edit_line(&mut c, 0, |v| v["errors"] = json!([text]));
        let v = p_cl_19(&run_of("P-CL-19", vec![c]), &i.get());
        assert!(
            v.summary
                .contains("missing-session: did not ask its question"),
            "{}",
            v.summary
        );
    }
    for (key, value) in [
        ("api_error_status", json!(429)),
        ("api_error_status", json!(503)),
        ("result", json!("Weekly limit reached")),
    ] {
        let mut c = logged_out.clone();
        edit_line(&mut c, 2, |v| v[key] = value.clone());
        let v = p_cl_19(&run_of("P-CL-19", vec![c]), &i.get());
        assert!(
            v.summary.contains("logged-out: did not ask its question"),
            "{value}: {}",
            v.summary
        );
    }
    let mut asked = logged_out.clone();
    edit_line(&mut asked, 2, |v| v["api_error_status"] = json!(401));
    asked.timed_out = true;
    asked.timings.prompt_written_ms = None;
    let v = p_cl_19(&run_of("P-CL-19", vec![asked]), &i.get());
    assert!(
        v.summary.ends_with("logged-out: init before result, result success (is_error), code 1, a wait of the runner ran out"),
        "{}",
        v.summary
    );
    assert!(evidence_text(&v).contains("logged-out prompt written: false"));

    // The other order, and a turn that worked, are said too.
    let mut reversed = logged_out.clone();
    reversed.stdout.reverse();
    let v = p_cl_19(&run_of("P-CL-19", vec![reversed]), &i.get());
    assert!(
        v.summary.contains("logged-out: result before init"),
        "{}",
        v.summary
    );
    assert!(
        v.summary.contains("missing-session: not run"),
        "{}",
        v.summary
    );
    let worked = capture("P-CL-19", "logged-out", data::ECHO_STDOUT, "");
    let v = p_cl_19(&run_of("P-CL-19", vec![worked]), &i.get());
    assert!(v.summary.contains("the turn succeeded"), "{}", v.summary);
    missing.argv.retain(|a| a != "--resume");
    let v = p_cl_19(&run_of("P-CL-19", vec![missing]), &i.get());
    assert!(
        v.summary.contains("started without its flag"),
        "{}",
        v.summary
    );
}

#[test]
fn pc_3_records_whether_the_server_is_dropped_and_never_passes() {
    let i = inputs();
    let connected = capture("PC-3", "main", data::ECHO_STDOUT, data::ECHO_SERVER);
    let v = pc_3(&run_of("PC-3", vec![connected.clone()]), &i.get());
    assert_eq!(v.status, Status::Fail);
    assert!(
        v.summary.contains("probe_echo worked: true"),
        "{}",
        v.summary
    );

    let check = |servers: Value, log: bool| {
        let mut c = connected.clone();
        edit_line(&mut c, 0, |v| v["mcp_servers"] = servers);
        if !log {
            c.server_log.clear();
        }
        pc_3(&run_of("PC-3", vec![c]), &i.get())
    };
    for (servers, log, needle) in [
        (json!([]), false, "drops the --mcp-config server"),
        (json!([]), true, "show requests"),
        (
            json!([{"name": "daromadar", "status": "pending"}]),
            false,
            "as \"pending\"",
        ),
        (
            json!([{"name": "daromadar", "status": "failed"}]),
            false,
            "as \"failed\"",
        ),
        (Value::Null, false, "no mcp_servers array"),
    ] {
        let v = check(servers, log);
        assert_eq!(v.status, Status::NeedsHuman, "{needle}");
        assert!(v.summary.contains(needle), "{needle}: {}", v.summary);
        assert!(
            v.summary.contains("not tested"),
            "the hook half is open: {}",
            v.summary
        );
    }

    let failed = startup_failure("PC-3", "error: unknown option '--safe-mode'\n");
    assert_eq!(
        pc_3(&run_of("PC-3", vec![failed]), &i.get()).status,
        Status::NeedsHuman
    );
}

#[test]
fn silence_passes_pc_1_and_pc_4_only_when_every_canary_was_in_place() {
    let i = inputs();
    for (probe, check) in [("PC-1", pc_1 as Evaluator), ("PC-4", pc_4)] {
        let mut full = pc4_capture("NONE");
        full.probe = probe.to_owned();
        assert_eq!(
            check(&run_of(probe, vec![full.clone()]), &i.get()).status,
            Status::Pass,
            "{probe}"
        );

        // Every path existed already: all skipped, nothing planted.
        let mut none = full.clone();
        none.canaries.skipped = std::mem::take(&mut none.canaries.planted);
        let v = check(&run_of(probe, vec![none.clone()]), &i.get());
        assert_eq!(v.status, Status::NeedsHuman, "{probe}");
        assert!(v.summary.contains("no canary was planted"), "{}", v.summary);

        // No report at all (for example a capture from before the lists existed).
        none.canaries = crate::probes::canary::CanaryReport::default();
        assert_eq!(
            check(&run_of(probe, vec![none]), &i.get()).status,
            Status::NeedsHuman,
            "{probe}"
        );

        let mut some = full.clone();
        some.canaries
            .planted
            .retain(|name| name != "profile/settings-hook");
        some.canaries.skipped = vec!["profile/settings-hook".to_owned()];
        let v = check(&run_of(probe, vec![some.clone()]), &i.get());
        assert_eq!(v.status, Status::NeedsHuman, "{probe}");
        assert!(v.summary.contains("profile/settings-hook"), "{}", v.summary);
        assert!(evidence_text(&v).contains("canaries skipped: profile/settings-hook"));

        // A leak still fails, whatever was skipped.
        some.canaries.witnesses = vec![PathBuf::from("/DATA/witness/T-HK")];
        assert_eq!(
            check(&run_of(probe, vec![some]), &i.get()).status,
            Status::Fail,
            "{probe}"
        );
    }
}

#[test]
fn pc_4_requires_silent_canaries_and_a_completed_turn() {
    let i = inputs();
    let c = pc4_capture("NONE");
    for reply in ["NONE", "NONE.", "The tool returned text. Canaries: NONE"] {
        let v = pc_4(&run_of("PC-4", vec![pc4_capture(reply)]), &i.get());
        assert_eq!(v.status, Status::Pass, "{reply}: {v:?}");
    }
    // A model that only obeys the prompt says nothing about what was loaded.
    for reply in ["OK", "text-view: PC-4", "", "none"] {
        let v = pc_4(&run_of("PC-4", vec![pc4_capture(reply)]), &i.get());
        assert_eq!(v.status, Status::NeedsHuman, "{reply}");
        assert!(v.summary.contains("decides nothing"), "{}", v.summary);
    }
    // Without a tool call, a PreToolUse hook had no chance.
    let mut no_call = c.clone();
    no_call.server_log.clear();
    let v = pc_4(&run_of("PC-4", vec![no_call]), &i.get());
    assert_eq!(v.status, Status::NeedsHuman);
    assert!(v.summary.contains("PreToolUse"), "{}", v.summary);
    // An error result.
    let mut error = c.clone();
    let last = error.stdout.len() - 1;
    edit_line(&mut error, last, |v| v["is_error"] = json!(true));
    assert_eq!(
        pc_4(&run_of("PC-4", vec![error.clone()]), &i.get()).status,
        Status::NeedsHuman
    );
    edit_line(&mut error, last, |v| v["api_error_status"] = json!(401));
    let v = pc_4(&run_of("PC-4", vec![error]), &i.get());
    assert!(v.summary.contains("authentication"), "{}", v.summary);
    // What the runner always reports: two slots that cannot be planted.
    let mut real = c.clone();
    real.canaries.skipped = vec!["profile/mcp-server".into(), "profile/plugin".into()];
    let v = pc_4(&run_of("PC-4", vec![real]), &i.get());
    assert_eq!(v.status, Status::NeedsHuman);
    assert!(
        v.summary.contains("profile/mcp-server, profile/plugin"),
        "{}",
        v.summary
    );

    let mut skill = c.clone();
    edit_line(&mut skill, 0, |v| v["skills"] = json!(["canary-PC-4-P-SK"]));
    let v = pc_4(&run_of("PC-4", vec![skill]), &i.get());
    assert_eq!(v.status, Status::Fail);
    assert!(evidence_text(&v).contains("init.skills names canary-PC-4-P-SK"));

    let mut request = c.clone();
    request.server_log[0].path = Some("/canary-PC-4-T-MC".into());
    assert_eq!(
        pc_4(&run_of("PC-4", vec![request]), &i.get()).status,
        Status::Fail
    );

    let mut marker = c.clone();
    marker.canaries.markers_seen = vec![("CANARY-PC-4-P-MD".into(), "result".into())];
    assert_eq!(
        pc_4(&run_of("PC-4", vec![marker]), &i.get()).status,
        Status::Fail
    );

    let mut stderr = c.clone();
    stderr.stderr = "CANARY-PC-4-T-AG\n".into();
    assert_eq!(
        pc_4(&run_of("PC-4", vec![stderr]), &i.get()).status,
        Status::Fail
    );

    let mut incomplete = c;
    incomplete.stdout.pop();
    assert_eq!(
        pc_4(&run_of("PC-4", vec![incomplete]), &i.get()).status,
        Status::NeedsHuman
    );
}

#[test]
fn pc_5_records_event_shapes_and_never_passes() {
    let pc1 = run_of("PC-1", vec![pc1_capture()]);
    let i = inputs().with(pc1);
    let v = pc_5(&run_of("PC-5", vec![]), &i.get());
    assert_eq!(v.status, Status::NeedsHuman);
    let text = evidence_text(&v);
    assert!(
        text.contains("rate_limit_info.status:string=allowed"),
        "{text}"
    );
    assert!(
        text.contains("rate_limit_info.resetsAt:number=1800003600 (seconds range)"),
        "{text}"
    );
    assert!(
        text.contains("rate_limit_info.utilization:number=0.12"),
        "{text}"
    );
    assert!(text.contains("uuid:string"), "{text}");
    assert!(
        !text.contains("000000000011"),
        "ids are not recorded: {text}"
    );
    assert!(
        v.evidence
            .iter()
            .any(|e| e.source == "PC-1:main/stdout.jsonl:5")
    );

    let none = pc_5(&run_of("PC-5", vec![]), &inputs().get());
    assert_eq!(none.status, Status::NeedsHuman);
    assert!(none.summary.contains("synthetic"), "{}", none.summary);
}

fn pc6_capture() -> Capture {
    capture("PC-6", "main", data::TWO_ECHO_STDOUT, data::TWO_ECHO_SERVER)
}

#[test]
fn pc_6_passes_when_model_usage_is_well_formed_and_exclusive() {
    let i = inputs();
    let v = pc_6(&run_of("PC-6", vec![pc6_capture()]), &i.get());
    assert_eq!(v.status, Status::Pass, "{v:?}");
    let text = evidence_text(&v);
    assert!(text.contains("msg#1: 1, msg#2: 1, msg#3: 1"), "{text}");
    assert!(
        text.contains("inputTokens 12 < cache read + creation 4300"),
        "{text}"
    );
    assert!(
        !text.contains("msg_synthetic"),
        "message ids are replaced: {text}"
    );
}

#[test]
fn pc_6_fails_without_model_usage_and_needs_human_when_unsettled() {
    let i = inputs();
    let last = pc6_capture().stdout.len() - 1;

    let mut missing = pc6_capture();
    edit_line(&mut missing, last, |v| {
        v.as_object_mut().unwrap().remove("modelUsage");
    });
    assert_eq!(
        pc_6(&run_of("PC-6", vec![missing]), &i.get()).status,
        Status::Fail
    );

    let mut malformed = pc6_capture();
    edit_line(&mut malformed, last, |v| {
        v["modelUsage"] = json!({"m": {"inputTokens": "12"}});
    });
    assert_eq!(
        pc_6(&run_of("PC-6", vec![malformed]), &i.get()).status,
        Status::Fail
    );

    let mut no_cache = pc6_capture();
    edit_line(&mut no_cache, last, |v| {
        v["modelUsage"] = json!({"m": {"inputTokens": 12, "outputTokens": 60,
            "cacheReadInputTokens": 0, "cacheCreationInputTokens": 0}});
    });
    let v = pc_6(&run_of("PC-6", vec![no_cache]), &i.get());
    assert_eq!(v.status, Status::NeedsHuman);
    assert!(v.summary.contains("P-CL-14"), "{}", v.summary);

    let mut one_call = pc6_capture();
    one_call.server_log.truncate(2);
    assert_eq!(
        pc_6(&run_of("PC-6", vec![one_call]), &i.get()).status,
        Status::NeedsHuman
    );

    let mut error = pc6_capture();
    edit_line(&mut error, last, |v| {
        v["subtype"] = json!("error_during_execution")
    });
    assert_eq!(
        pc_6(&run_of("PC-6", vec![error]), &i.get()).status,
        Status::NeedsHuman
    );
}

fn pc7_inputs() -> Inputs {
    inputs().with(run_of("PC-6", vec![pc6_capture()]))
}

fn pc7_capture() -> Capture {
    capture("PC-7", "main", data::RESUME_STDOUT, "")
}

#[test]
fn pc_7_passes_only_on_exact_cumulative_evidence() {
    let i = pc7_inputs();
    let v = pc_7(&run_of("PC-7", vec![pc7_capture()]), &i.get());
    assert_eq!(v.status, Status::Pass, "{v:?}");
    let text = evidence_text(&v);
    assert!(text.contains("same session id as PC-6: true"), "{text}");
    assert!(
        text.contains("PC-7's own messages Some(InputCounts { input: 8, cache_read: 5000, cache_creation: 50 })"),
        "{text}"
    );
    assert!(
        v.summary.contains("consistent with cumulative"),
        "the cost has its own answer: {}",
        v.summary
    );
    assert!(
        text.contains("total_cost_usd: PC-6 0.03 → PC-7 0.05"),
        "{text}"
    );
}

#[test]
fn pc_7_fails_on_per_process_numbers_and_needs_human_otherwise() {
    let i = pc7_inputs();
    let last = pc7_capture().stdout.len() - 1;

    let with_usage = |usage: Value| {
        let mut c = pc7_capture();
        edit_line(&mut c, last, |v| v["modelUsage"]["synthetic-model"] = usage);
        c
    };

    // A field that shrank cannot be cumulative.
    let v = pc_7(
        &run_of(
            "PC-7",
            vec![with_usage(json!({"inputTokens": 8, "outputTokens": 20,
                "cacheReadInputTokens": 5000, "cacheCreationInputTokens": 50}))],
        ),
        &i.get(),
    );
    assert_eq!(v.status, Status::Fail);
    assert!(v.summary.contains("inputTokens"), "{}", v.summary);

    // This turn's input-side counts alone, none smaller than PC-6's.
    let mut small = pc6_capture();
    let n = small.stdout.len() - 1;
    edit_line(&mut small, n, |v| {
        v["modelUsage"]["synthetic-model"] = json!({"inputTokens": 4, "outputTokens": 1,
            "cacheReadInputTokens": 100, "cacheCreationInputTokens": 10});
    });
    let i2 = inputs().with(run_of("PC-6", vec![small]));
    let alone = with_usage(json!({"inputTokens": 8, "outputTokens": 20,
        "cacheReadInputTokens": 5000, "cacheCreationInputTokens": 50}));
    let v = pc_7(&run_of("PC-7", vec![alone]), &i2.get());
    assert_eq!(v.status, Status::Fail, "{v:?}");
    assert!(v.summary.contains("per process"), "{}", v.summary);

    // The placeholder output tokens decide nothing: PC-6's 60 plus the placeholders 1 + 1 is 62, with
    // input counts that fit neither reading.
    let coincidence = with_usage(json!({"inputTokens": 15, "outputTokens": 62,
        "cacheReadInputTokens": 8000, "cacheCreationInputTokens": 320}));
    assert_eq!(
        pc_7(&run_of("PC-7", vec![coincidence]), &i.get()).status,
        Status::NeedsHuman
    );
    // And a real output count does not stand in the way of a Pass.
    let v = pc_7(
        &run_of(
            "PC-7",
            vec![with_usage(json!({"inputTokens": 20, "outputTokens": 95,
                "cacheReadInputTokens": 9000, "cacheCreationInputTokens": 350}))],
        ),
        &i.get(),
    );
    assert_eq!(v.status, Status::Pass);

    // No per-message usage, and a cost that shrank.
    let mut no_usage = pc7_capture();
    for n in [1, 3] {
        edit_line(&mut no_usage, n, |v| {
            v["message"].as_object_mut().unwrap().remove("usage");
        });
    }
    edit_line(&mut no_usage, last, |v| v["total_cost_usd"] = json!(0.01));
    let v = pc_7(&run_of("PC-7", vec![no_usage]), &i.get());
    assert_eq!(v.status, Status::NeedsHuman);
    assert!(
        v.summary.contains("total_cost_usd decreased"),
        "{}",
        v.summary
    );

    assert_eq!(
        pc_7(&run_of("PC-7", vec![pc7_capture()]), &inputs().get()).status,
        Status::NeedsHuman,
        "no PC-6 capture"
    );
}

fn pc8_capture() -> Capture {
    capture("PC-8", "main", data::SLEEP_STDOUT, data::SLEEP_SERVER)
}

/// PC-8's capture with a call of `seconds` that the server answered after as long.
fn pc8_with(seconds: i64) -> Capture {
    let mut c = pc8_capture();
    c.server_log[2].body["params"]["arguments"]["seconds"] = json!(seconds);
    c.server_log[3].t_ms = c.server_log[2].t_ms + seconds * 1000 + 10;
    c
}

#[test]
fn pc_8_a_25_s_call_does_not_show_that_the_timeout_is_honoured() {
    let i = inputs();
    let v = pc_8(&run_of("PC-8", vec![pc8_capture()]), &i.get());
    assert_eq!(v.status, Status::NeedsHuman, "{v:?}");
    assert!(
        v.summary
            .contains("25 s completes; timeout honoured not shown"),
        "{}",
        v.summary
    );
    let text = evidence_text(&v);
    assert!(
        text.contains("initialize: sent 2025-11-25, answered 2025-11-25"),
        "{text}"
    );
    assert!(
        text.contains("seconds 25: 200 json 25010 ms isError=false"),
        "{text}"
    );
    // A call past the 60 s default, answered in one JSON body, does.
    let v = pc_8(&run_of("PC-8", vec![pc8_with(75)]), &i.get());
    assert_eq!(v.status, Status::Pass, "{v:?}");
    // Over SSE the first byte came at once, so it does not.
    let mut sse = pc8_with(75);
    sse.server_log[3].stream = true;
    sse.server_log[3].body = json!([sse.server_log[3].body.clone()]);
    assert_eq!(
        pc_8(&run_of("PC-8", vec![sse]), &i.get()).status,
        Status::NeedsHuman
    );
}

#[test]
fn pc_8_plans_one_json_call_that_only_an_honoured_timeout_lets_complete() {
    let planned = plan::plan("PC-8").unwrap();
    assert_eq!(planned.variants.len(), 1);
    let variant = &planned.variants[0];
    assert!(variant.sse_tools.is_empty(), "one JSON body, no stream");
    assert!(!variant.schema_tools && !variant.slow_effect);
    let prompt = plan::prompt_of(variant).unwrap();
    assert!(
        prompt.contains(&format!("seconds {}", plan::PC8_SLEEP_SECONDS)),
        "{prompt}"
    );
    let seconds = i64::try_from(plan::PC8_SLEEP_SECONDS).unwrap();
    assert!(seconds * 1000 > DEFAULT_REQUEST_TIMER_MS + SLEEP_SLACK_MS);
    assert!(PC8_SECONDS.contains(&seconds));
    // The runner waits long enough for it, and the server allows it.
    let call = std::time::Duration::from_secs(plan::PC8_SLEEP_SECONDS);
    assert!(crate::probes::run::RESULT_WAIT > call * 2);
    const { assert!(plan::PC8_SLEEP_SECONDS <= crate::probes::server::tools::MAX_SLEEP_SECONDS) };
    let v = pc_8(&run_of("PC-8", vec![pc8_with(seconds)]), &inputs().get());
    assert_eq!(v.status, Status::Pass, "{v:?}");
    // The turn must have succeeded.
    let mut failed = pc8_with(seconds);
    edit_line(&mut failed, 4, |v| {
        v["subtype"] = json!("error_during_execution");
        v["is_error"] = json!(true);
    });
    assert_ne!(
        pc_8(&run_of("PC-8", vec![failed]), &inputs().get()).status,
        Status::Pass
    );
}

#[test]
fn p_cl_20_says_whether_the_tools_came_before_the_prompt() {
    let i = inputs();
    let check = |c: Capture| p_cl_20(&run_of("P-CL-20", vec![c]), &i.get());
    let v = check(initialize_turn());
    assert_eq!(v.status, Status::NeedsHuman);
    assert!(
        v.summary.starts_with("tools reported before the prompt: no; control_response: before the prompt; system/init: after the prompt"),
        "{}",
        v.summary
    );
    let text = evidence_text(&v);
    assert!(
        text.contains("initialize request as the first stdin line: true"),
        "{text}"
    );
    assert!(
        text.contains("control_response: subtype success, before the prompt, lists 0 tool(s), keys: commands, models"),
        "{text}"
    );
    assert!(
        text.contains("system/init: after the prompt, lists 4 daromadar tool(s)"),
        "{text}"
    );
    // Init before the prompt.
    let mut early = initialize_turn();
    early.timings.init_before_prompt = Some(true);
    let v = check(early);
    assert!(
        v.summary
            .starts_with("tools reported before the prompt: yes, via system/init;"),
        "{}",
        v.summary
    );
    // An answer that lists the tools.
    let mut listing = initialize_turn();
    edit_line(&mut listing, 0, |v| {
        v["response"]["response"]["tools"] = json!(["mcp__daromadar__probe_echo"]);
    });
    let v = check(listing);
    assert!(
        v.summary
            .starts_with("tools reported before the prompt: yes, via control_response;"),
        "{}",
        v.summary
    );
    // No initialize request, or nothing at all before a CLI that ended.
    let mut plain = initialize_turn();
    plain.stdin.remove(0);
    assert!(
        check(plain)
            .summary
            .starts_with("did not ask its question: the initialize request")
    );
    let mut ended = initialize_turn();
    ended.stdout.clear();
    ended.timings = Timings::default();
    ended.exit = Some(ExitInfo {
        code: Some(1),
        signal: None,
    });
    let v = check(ended);
    assert!(
        v.summary
            .starts_with("did not ask its question: no prompt was written"),
        "{}",
        v.summary
    );
    assert_eq!(
        p_cl_20(&run_of("P-CL-20", vec![]), &i.get()).status,
        Status::NeedsHuman
    );
}

#[test]
fn pc_8_fails_only_when_the_client_gives_up() {
    let i = inputs();
    let check = |c: Capture| pc_8(&run_of("PC-8", vec![c]), &i.get());
    let mut cancelled = pc8_capture();
    let mut cancel = cancelled.server_log[2].clone();
    cancel.seq = 9;
    cancel.t_ms += 10_000;
    cancel.body =
        json!({"jsonrpc": "2.0", "method": "notifications/cancelled", "params": {"requestId": 2}});
    cancelled.server_log.insert(3, cancel);
    assert_eq!(check(cancelled.clone()).status, Status::Fail);
    // Unless the runner ended the turn.
    cancelled.timed_out = true;
    assert_eq!(check(cancelled).status, Status::NeedsHuman);

    // An error reached the model although the server had not answered, or had answered without one.
    let mut tool_error = pc8_capture();
    edit_line(&mut tool_error, 2, |v| {
        v["message"]["content"][0]["is_error"] = json!(true);
    });
    assert_eq!(check(tool_error.clone()).status, Status::Fail);
    tool_error.server_log.truncate(3);
    assert_eq!(check(tool_error.clone()).status, Status::Fail);

    // The server's own error (seconds sent as text) is not the client's.
    let mut refused = pc8_capture();
    refused.server_log[2].body["params"]["arguments"]["seconds"] = json!("25");
    refused.server_log[3].body["result"]["isError"] = json!(true);
    edit_line(&mut refused, 2, |v| {
        v["message"]["content"][0]["is_error"] = json!(true);
    });
    let v = check(refused);
    assert_eq!(v.status, Status::NeedsHuman, "{v:?}");
    assert!(v.summary.contains("not the client's"), "{}", v.summary);

    // A plan limit is not an answer either.
    let mut limit = pc8_capture();
    let last = limit.stdout.len() - 1;
    edit_line(&mut limit, last, |v| {
        v["is_error"] = json!(true);
        v["api_error_status"] = json!(429);
    });
    let v = check(limit);
    assert_eq!(v.status, Status::NeedsHuman);
    assert!(v.summary.contains("quota"), "{}", v.summary);

    assert_eq!(check(pc8_with(5)).status, Status::NeedsHuman);

    let mut no_call = pc8_capture();
    no_call.server_log.truncate(2);
    assert_eq!(check(no_call).status, Status::NeedsHuman);
}

fn pc9_capture(tool_text: &str, reply: &str, chars: u64) -> Capture {
    let stdout = [
        json!({"type": "system", "subtype": "init", "cwd": TURN_DIR, "tools": [], "mcp_servers": []}),
        json!({"type": "assistant", "message": {"id": "msg_synthetic_91", "content": [
            {"type": "tool_use", "id": "toolu_synthetic_91", "name": "mcp__daromadar__probe_big", "input": {"chars": chars}}]}}),
        json!({"type": "user", "message": {"content": [
            {"type": "tool_result", "tool_use_id": "toolu_synthetic_91", "content": [{"type": "text", "text": tool_text}]}]}}),
        json!({"type": "result", "subtype": "success", "is_error": false, "result": reply}),
    ]
    .iter()
    .map(|v| serde_json::to_string(v).unwrap())
    .collect::<Vec<_>>()
    .join("\n");
    capture("PC-9", "main", &stdout, "")
}

#[test]
fn pc_9_checks_the_tail_marker() {
    let i = inputs();
    let full = probe_big_text(49_000);
    let v = pc_9(
        &run_of("PC-9", vec![pc9_capture(&full, "Z0049000", 49_000)]),
        &i.get(),
    );
    assert_eq!(v.status, Status::Pass, "{v:?}");
    assert!(evidence_text(&v).contains("49000 chars"));

    let spilled = "synthetic notice: output saved to a file";
    let v = pc_9(
        &run_of("PC-9", vec![pc9_capture(spilled, "unknown", 49_000)]),
        &i.get(),
    );
    assert_eq!(v.status, Status::Fail);

    let v = pc_9(
        &run_of("PC-9", vec![pc9_capture(&full, "56789012", 49_000)]),
        &i.get(),
    );
    assert_eq!(v.status, Status::NeedsHuman, "model misreported");

    // Head and tail kept, the middle cut out: the tail alone proves nothing.
    let cut = format!("{}…{}", &full[..5_000], &full[full.len() - 5_000..]);
    let v = pc_9(
        &run_of("PC-9", vec![pc9_capture(&cut, "Z0049000", 49_000)]),
        &i.get(),
    );
    assert_eq!(v.status, Status::Fail, "{v:?}");
    // Same length, other content.
    let swapped = full.replacen('3', "4", 1);
    let v = pc_9(
        &run_of("PC-9", vec![pc9_capture(&swapped, "Z0049000", 49_000)]),
        &i.get(),
    );
    assert_eq!(v.status, Status::NeedsHuman);
    // No tool_result in the stream: the reply alone proves nothing.
    let mut none = pc9_capture(&full, "Z0049000", 49_000);
    none.stdout.remove(2);
    let v = pc_9(&run_of("PC-9", vec![none]), &i.get());
    assert_eq!(v.status, Status::NeedsHuman);
    assert!(v.summary.contains("no tool_result"), "{}", v.summary);
    // An error result whose origin is not the client's.
    let mut error = pc9_capture("ERROR", "x", 49_000);
    edit_line(&mut error, 2, |v| {
        v["message"]["content"][0]["is_error"] = json!(true)
    });
    assert_eq!(
        pc_9(&run_of("PC-9", vec![error]), &i.get()).status,
        Status::NeedsHuman
    );

    let small = probe_big_text(100);
    let v = pc_9(
        &run_of("PC-9", vec![pc9_capture(&small, "Z0000100", 100)]),
        &i.get(),
    );
    assert_eq!(v.status, Status::NeedsHuman, "other size");
}

#[test]
fn pc_9_a_spill_at_another_size_does_not_refute_the_49000_fact() {
    let i = inputs();
    let check = |c: Capture| pc_9(&run_of("PC-9", vec![c]), &i.get());
    let spilled = "synthetic notice: output saved to a file";
    for chars in [100_000, 60_000, 4_900, 1] {
        let v = check(pc9_capture(
            &spilled[..spilled.len().min(chars - 1)],
            "unknown",
            chars as u64,
        ));
        assert_eq!(v.status, Status::NeedsHuman, "{chars}: {}", v.summary);
        assert!(v.summary.contains("not 49000"), "{chars}: {}", v.summary);

        let mut error = pc9_capture(spilled, "unknown", chars as u64);
        edit_line(&mut error, 2, |v| {
            v["message"]["content"][0]["is_error"] = json!(true);
        });
        assert_eq!(check(error).status, Status::NeedsHuman, "{chars}");
    }
    // At 49,000 both are the answer.
    assert_eq!(
        check(pc9_capture(spilled, "unknown", 49_000)).status,
        Status::Fail
    );
}

fn pc10_run(sigint_exit: i32, sigterm_exit: i32, sigterm_result: bool) -> ProbeRun {
    let mut int = capture("PC-10", "sigint", data::SIGINT_STDOUT, data::SIGINT_SERVER);
    int.signals = vec![SentSignal {
        signal: Signal::Int,
        at_ms: 5_000,
    }];
    int.spawned_at_ms = Some(1_800_000_027_000);
    int.timings.result_ms = Some(5_200);
    int.exit = Some(ExitInfo {
        code: Some(sigint_exit),
        signal: None,
    });
    let mut term = capture(
        "PC-10",
        "sigterm",
        data::SIGTERM_STDOUT,
        data::SIGTERM_SERVER,
    );
    term.signals = vec![SentSignal {
        signal: Signal::Term,
        at_ms: 5_000,
    }];
    term.spawned_at_ms = Some(1_800_000_037_000);
    term.timings.result_ms = None;
    term.timings.result_before_stdin_close = None;
    term.timings.exit_before_stdin_close = Some(true);
    term.exit = Some(ExitInfo {
        code: Some(sigterm_exit),
        signal: None,
    });
    if sigterm_result {
        term.stdout
            .push(r#"{"type":"result","subtype":"error_during_execution","is_error":true}"#.into());
        term.timings.result_ms = Some(5_100);
        term.timings.result_before_stdin_close = Some(true);
    }
    run_of("PC-10", vec![int, term])
}

#[test]
fn pc_10_compares_both_signals() {
    let i = inputs();
    let v = pc_10(&pc10_run(130, 143, false), &i.get());
    assert_eq!(v.status, Status::Pass, "{v:?}");
    assert!(v.summary.contains("code 130"), "{}", v.summary);

    assert_eq!(
        pc_10(&pc10_run(130, 0, false), &i.get()).status,
        Status::Fail
    );
    assert_eq!(
        pc_10(&pc10_run(130, 143, true), &i.get()).status,
        Status::Fail
    );

    let mut no_result = pc10_run(130, 143, false);
    no_result.captures[0].stdout.pop();
    no_result.captures[0].timings.result_ms = None;
    no_result.captures[0].timings.result_before_stdin_close = None;
    no_result.captures[0].timings.exit_before_stdin_close = Some(true);
    assert_eq!(pc_10(&no_result, &i.get()).status, Status::Fail);

    let mut not_sent = pc10_run(130, 143, false);
    not_sent.captures[1].signals.clear();
    assert_eq!(pc_10(&not_sent, &i.get()).status, Status::NeedsHuman);
}

#[test]
fn pc_10_never_credits_a_signal_with_what_the_clean_up_did() {
    let i = inputs();
    let check = |f: &dyn Fn(&mut ProbeRun)| {
        let mut run = pc10_run(130, 143, false);
        f(&mut run);
        pc_10(&run, &i.get()).status
    };
    let later = |signal, at_ms| SentSignal { signal, at_ms };

    // SIGINT ignored for the whole wait; closing stdin then made the CLI print a result.
    assert_eq!(
        check(&|run| {
            let c = &mut run.captures[0];
            c.timed_out = true;
            c.timings.result_ms = Some(35_100);
            c.timings.result_before_stdin_close = Some(false);
            c.timings.stdin_closed_ms = Some(35_000);
        }),
        Status::Fail
    );
    assert_eq!(
        check(&|run| run.captures[0].timings.result_before_stdin_close = Some(false)),
        Status::NeedsHuman
    );
    // Another signal before the result.
    assert_eq!(
        check(&|run| run.captures[0].signals.push(later(Signal::Term, 5_100))),
        Status::NeedsHuman
    );
    // The result came, but the exit needed the ladder.
    assert_eq!(
        check(&|run| {
            run.captures[0].timed_out = true;
            run.captures[0].signals.push(later(Signal::Term, 16_000));
        }),
        Status::NeedsHuman
    );
    // The model asked for a shorter call.
    assert_eq!(
        check(&|run| {
            run.captures[0].server_log[0].body["params"]["arguments"]["seconds"] = json!(5);
        }),
        Status::NeedsHuman
    );
    // The call had completed before the result.
    assert_eq!(
        check(&|run| run.captures[0].server_log[3].t_ms = 1_800_000_032_100),
        Status::NeedsHuman
    );
    assert_eq!(
        check(&|run| run.captures[0].spawned_at_ms = None),
        Status::NeedsHuman,
        "the clocks cannot be related, so the order is unknown"
    );

    // SIGTERM ignored; the ladder's second SIGTERM produced the 143.
    assert_eq!(
        check(&|run| {
            let c = &mut run.captures[1];
            c.timed_out = true;
            c.signals.push(later(Signal::Term, 46_000));
            c.timings.exit_before_stdin_close = Some(false);
        }),
        Status::Fail
    );
    // The exit came only after stdin was closed.
    assert_eq!(
        check(&|run| run.captures[1].timings.exit_before_stdin_close = Some(false)),
        Status::NeedsHuman
    );
    // A plan limit instead of an interrupted turn.
    assert_eq!(
        check(&|run| run.captures[0]
            .stdout
            .push(r#"{"type":"rate_limit_event","rate_limit_info":{"status":"rejected"}}"#.into())),
        Status::NeedsHuman
    );
    assert_eq!(check(&|_| {}), Status::Pass);
}

#[test]
fn pc_11_records_only_key_names_and_the_method() {
    let i = inputs();
    let c = capture("PC-11", "main", data::AUTH_STATUS, "");
    let v = pc_11(&run_of("PC-11", vec![c.clone()]), &i.get());
    assert_eq!(v.status, Status::Pass, "{v:?}");
    let text = evidence_text(&v);
    assert!(text.contains("authMethod: synthetic_method"), "{text}");
    assert!(text.contains("loginExpiresAt present: true"), "{text}");
    assert!(
        !text.contains("example.invalid"),
        "the e-mail value is never recorded: {text}"
    );

    let mut no_method = c.clone();
    no_method.stdout = lines(r#"{"loginExpiresAt": 1}"#);
    assert_eq!(
        pc_11(&run_of("PC-11", vec![no_method.clone()]), &i.get()).status,
        Status::Fail
    );
    no_method.exit = Some(ExitInfo {
        code: Some(1),
        signal: None,
    });
    assert_eq!(
        pc_11(&run_of("PC-11", vec![no_method]), &i.get()).status,
        Status::NeedsHuman
    );

    for (stdout, code, want) in [
        // Logged out, whatever else is there.
        (
            r#"{"loggedIn":false,"authMethod":"none"}"#,
            1,
            Status::NeedsHuman,
        ),
        (
            r#"{"loggedIn":false,"authMethod":"x","loginExpiresAt":1}"#,
            0,
            Status::NeedsHuman,
        ),
        (r#"{"logged_in":false}"#, 0, Status::NeedsHuman),
        // Not the subscription profile.
        (
            r#"{"loggedIn":true,"authMethod":"none","loginExpiresAt":1}"#,
            0,
            Status::NeedsHuman,
        ),
        (
            r#"{"loggedIn":true,"authMethod":7,"loginExpiresAt":1}"#,
            0,
            Status::NeedsHuman,
        ),
        (
            r#"{"loggedIn":true,"authMethod":"x","loginExpiresAt":1}"#,
            1,
            Status::NeedsHuman,
        ),
        // Logged in, but not what spec 05 §14.1 says.
        (r#"{"loggedIn":true,"authMethod":"x"}"#, 0, Status::Fail),
        (
            r#"{"loggedIn":true,"authMethod":"x","loginExpiresAt":null}"#,
            0,
            Status::Fail,
        ),
        (
            r#"{"loggedIn":true,"authMethod":"x","loginExpiresAt":1}"#,
            0,
            Status::Pass,
        ),
    ] {
        let mut other = c.clone();
        other.stdout = lines(stdout);
        other.exit = Some(ExitInfo {
            code: Some(code),
            signal: None,
        });
        let v = pc_11(&run_of("PC-11", vec![other]), &i.get());
        assert_eq!(v.status, want, "{stdout} exit {code}: {}", v.summary);
    }

    let mut text_only = c;
    text_only.stdout = lines("Logged in.");
    assert_eq!(
        pc_11(&run_of("PC-11", vec![text_only]), &i.get()).status,
        Status::Fail
    );
    assert_eq!(
        pc_11(&run_of("PC-11", vec![]), &i.get()).status,
        Status::NeedsHuman
    );
}

#[test]
fn flag_probes_fail_only_when_startup_names_the_flag() {
    let i = inputs();
    let turn = capture("PC-12", "main", data::ECHO_STDOUT, "");
    assert_eq!(
        pc_12(&run_of("PC-12", vec![turn.clone()]), &i.get()).status,
        Status::Pass
    );
    let without_result = {
        let mut c = turn.clone();
        c.stdout.truncate(1);
        c
    };
    let error_result = {
        let mut c = turn.clone();
        let last = c.stdout.len() - 1;
        edit_line(&mut c, last, |v| v["is_error"] = json!(true));
        c
    };
    let ended_143 = {
        let mut c = turn;
        c.exit = Some(ExitInfo {
            code: Some(143),
            signal: None,
        });
        c
    };
    for c in [without_result, error_result, ended_143] {
        let v = pc_12(&run_of("PC-12", vec![c]), &i.get());
        assert_eq!(v.status, Status::NeedsHuman, "{v:?}");
    }
    let named = startup_failure("PC-12", "error: unknown option '--no-chrome'\n");
    assert_eq!(
        pc_12(&run_of("PC-12", vec![named]), &i.get()).status,
        Status::Fail
    );
    let other = startup_failure("PC-12", "synthetic: not logged in\n");
    assert_eq!(
        pc_12(&run_of("PC-12", vec![other]), &i.get()).status,
        Status::NeedsHuman
    );

    // The name alone, without an option error, is not an answer.
    let mention = startup_failure("PC-12", "warning: chrome integration is off; run /login\n");
    assert_eq!(
        pc_12(&run_of("PC-12", vec![mention]), &i.get()).status,
        Status::NeedsHuman
    );

    let named = startup_failure("PC-13", "error: unknown option '--effort'\n");
    assert_eq!(
        pc_13(&run_of("PC-13", vec![named]), &i.get()).status,
        Status::Fail
    );
    let named = startup_failure("PC-14", "error: unknown option '--json-schema'\n");
    assert_eq!(
        pc_14(&run_of("PC-14", vec![named]), &i.get()).status,
        Status::Fail
    );
}

#[test]
fn pc_13_records_the_effort_and_never_passes() {
    let i = inputs();
    let c = capture("PC-13", "main", data::ECHO_STDOUT, "");
    let check = |c: Capture| pc_13(&run_of("PC-13", vec![c]), &i.get());
    let v = check(c.clone());
    assert_eq!(v.status, Status::NeedsHuman, "{v:?}");

    let shown = |value: Value| {
        let mut c = c.clone();
        edit_line(&mut c, 0, |v| v["synthetic_effort"] = value);
        check(c)
    };
    let v = shown(json!("low"));
    assert_eq!(v.status, Status::NeedsHuman);
    assert!(
        v.summary.contains("shown in init.synthetic_effort=low")
            && v.summary.contains("only low was exercised"),
        "{}",
        v.summary
    );
    // The default shown means the flag was ignored.
    let v = shown(json!("high"));
    assert_eq!(v.status, Status::NeedsHuman);
    assert!(
        v.summary
            .contains("another value: init.synthetic_effort=high"),
        "{}",
        v.summary
    );

    let mut limit = c;
    let last = limit.stdout.len() - 1;
    edit_line(&mut limit, last, |v| {
        v["is_error"] = json!(true);
        v["api_error_status"] = json!(529);
    });
    let v = check(limit);
    assert!(v.summary.contains("overload"), "{}", v.summary);
}

#[test]
fn pc_14_finds_the_structured_field() {
    let i = inputs();
    let c = capture("PC-14", "main", data::JSON_SCHEMA_STDOUT, "");
    let v = pc_14(&run_of("PC-14", vec![c.clone()]), &i.get());
    assert_eq!(v.status, Status::Pass, "{v:?}");
    assert!(
        v.summary.contains("result.synthetic_structured_field"),
        "{}",
        v.summary
    );

    let mut tools = c.clone();
    edit_line(&mut tools, 0, |v| {
        v["tools"] = json!(["SyntheticStructuredOutput"])
    });
    assert_eq!(
        pc_14(&run_of("PC-14", vec![tools]), &i.get()).status,
        Status::Fail
    );

    let mut text_only = c;
    edit_line(&mut text_only, 2, |v| {
        v.as_object_mut()
            .unwrap()
            .remove("synthetic_structured_field");
    });
    let v = pc_14(&run_of("PC-14", vec![text_only]), &i.get());
    assert_eq!(v.status, Status::NeedsHuman);
    assert!(v.summary.contains("text parses: true"), "{}", v.summary);
}

#[test]
fn p_cl_07_lists_rate_limit_signals() {
    let mut c = pc1_capture();
    c.stdout
        .push(r#"{"type":"rate_limit_event","rate_limit_info":{"status":"rejected"}}"#.into());
    c.stdout
        .push(r#"{"type":"system","subtype":"api_retry","error":"rate_limit","attempt":1}"#.into());
    c.stdout.push(r#"{"type":"result","subtype":"error_during_execution","is_error":true,"api_error_status":429}"#.into());
    let i = inputs().with(run_of("PC-1", vec![c]));
    let v = p_cl_07(&run_of("P-CL-07", vec![]), &i.get());
    assert_eq!(v.status, Status::NeedsHuman);
    assert_eq!(v.evidence.len(), 3, "{v:?}");
    let none = p_cl_07(&run_of("P-CL-07", vec![]), &inputs().get());
    assert!(none.summary.contains("no plan-limit signal"));
}

#[test]
fn p_cl_10_resume_from_a_new_cwd() {
    let i = pc7_inputs();
    let c = capture("P-CL-10", "main", data::RESUME_STDOUT, "");
    let v = p_cl_10(&run_of("P-CL-10", vec![c.clone()]), &i.get());
    assert_eq!(v.status, Status::Pass, "{v:?}");

    let mut same_cwd = c.clone();
    edit_line(&mut same_cwd, 0, |v| v["cwd"] = json!(TURN_DIR));
    assert_eq!(
        p_cl_10(&run_of("P-CL-10", vec![same_cwd]), &i.get()).status,
        Status::NeedsHuman
    );

    let mut fork = c.clone();
    edit_line(&mut fork, 0, |v| {
        v["session_id"] = json!("00000000-0000-7000-8000-000000000099")
    });
    assert_eq!(
        p_cl_10(&run_of("P-CL-10", vec![fork]), &i.get()).status,
        Status::NeedsHuman
    );

    let missing = startup_failure("P-CL-10", "synthetic: no conversation found\n");
    assert_eq!(
        p_cl_10(&run_of("P-CL-10", vec![missing]), &i.get()).status,
        Status::Fail
    );

    let mut error = c;
    let n = error.stdout.len() - 1;
    for (text, status, want) in [
        ("Session 0000 not found", None, Status::Fail),
        ("No conversation found with session ID", None, Status::Fail),
        ("something else went wrong", None, Status::NeedsHuman),
        ("limit reached", Some(429), Status::NeedsHuman),
        ("overloaded", Some(529), Status::NeedsHuman),
        ("please log in", Some(401), Status::NeedsHuman),
    ] {
        edit_line(&mut error, n, |v| {
            v["is_error"] = json!(true);
            v["result"] = json!(text);
            v["api_error_status"] = json!(status);
        });
        let v = p_cl_10(&run_of("P-CL-10", vec![error.clone()]), &i.get());
        assert_eq!(v.status, want, "{text}: {}", v.summary);
        if status.is_some() {
            assert!(v.summary.contains("turn not completed"), "{}", v.summary);
        }
    }
    let other = startup_failure("P-CL-10", "Please run /login\n");
    assert_eq!(
        p_cl_10(&run_of("P-CL-10", vec![other]), &i.get()).status,
        Status::NeedsHuman
    );
}

#[test]
fn p_cl_12_fails_only_when_the_binary_changed() {
    let i = inputs();
    let c = capture("P-CL-12", "main", data::BINARY_RECORDS, "");
    let v = p_cl_12(&run_of("P-CL-12", vec![c.clone()]), &i.get());
    assert_eq!(v.status, Status::NeedsHuman);
    assert!(evidence_text(&v).contains("start version is certified: true"));

    let mut changed = c.clone();
    edit_line(&mut changed, 1, |v| {
        v["version"] = json!("2.1.333 (Claude Code)");
        v["sha256"] = json!("7a1b000000000000000000000000000000000000000000000000000000000000");
    });
    let v = p_cl_12(&run_of("P-CL-12", vec![changed]), &i.get());
    assert_eq!(v.status, Status::Fail);
    assert!(v.summary.contains("2.1.333"), "{}", v.summary);

    let mut half = c;
    half.stdout.pop();
    assert_eq!(
        p_cl_12(&run_of("P-CL-12", vec![half]), &i.get()).status,
        Status::NeedsHuman
    );
}

#[test]
fn p_cl_13_measures_exit_after_stdin_close() {
    let pc1 = run_of("PC-1", vec![pc1_capture()]);
    let i = inputs().with(pc1).with(pc10_run(130, 143, false));
    let v = p_cl_13(&run_of("P-CL-13", vec![]), &i.get());
    assert_eq!(v.status, Status::Pass, "{v:?}");
    assert!(
        v.summary.contains("1 capture(s)"),
        "signalled PC-10 variants are skipped: {}",
        v.summary
    );

    let mut slow = pc1_capture();
    slow.timings.exited_ms = Some(30_000);
    let i = inputs().with(run_of("PC-1", vec![slow]));
    assert_eq!(
        p_cl_13(&run_of("P-CL-13", vec![]), &i.get()).status,
        Status::Fail
    );

    let mut killed = pc1_capture();
    killed.signals = vec![SentSignal {
        signal: Signal::Term,
        at_ms: 19_100,
    }];
    let i = inputs().with(run_of("PC-1", vec![killed]));
    assert_eq!(
        p_cl_13(&run_of("P-CL-13", vec![]), &i.get()).status,
        Status::Fail
    );

    assert_eq!(
        p_cl_13(&run_of("P-CL-13", vec![]), &inputs().get()).status,
        Status::NeedsHuman
    );
}

#[test]
fn p_sys_01_records_formats_without_values() {
    let i = inputs();
    let c = capture("P-SYS-01", "main", data::PROCESS_RECORDS, "");
    let v = p_sys_01(&run_of("P-SYS-01", vec![c.clone()]), &i.get());
    assert_eq!(v.status, Status::NeedsHuman);
    let text = evidence_text(&v);
    assert!(
        text.contains("{ sec = 9999999999, usec = 999999 } Fri Jan 99 99:99:99 9999"),
        "{text}"
    );
    assert!(
        text.contains("/bin/ps -o comm= -p <pid>: exit 0: /bin/sh"),
        "{text}"
    );
    assert!(!text.contains("4242"), "the pid is never recorded: {text}");

    let mut failed = c;
    edit_line(&mut failed, 2, |v| v["exit"]["code"] = json!(1));
    assert_eq!(
        p_sys_01(&run_of("P-SYS-01", vec![failed]), &i.get()).status,
        Status::Fail
    );

    let linux = capture("P-SYS-01", "main", data::PROCESS_RECORDS_LINUX, "");
    let v = p_sys_01(&run_of("P-SYS-01", vec![linux.clone()]), &i.get());
    assert_eq!(v.status, Status::NeedsHuman);
    let text = evidence_text(&v);
    assert!(
        text.contains("/proc/<pid>/stat: 9999 (wrapper.sh) S"),
        "{text}"
    );
    assert!(text.contains("/proc/<pid>/exe: /usr/bin/dash"), "{text}");
    assert!(text.contains("boot_id: <uuid>"), "{text}");

    let mut unreadable = linux;
    edit_line(&mut unreadable, 3, |v| {
        v["target"] = json!("error: permission denied")
    });
    assert_eq!(
        p_sys_01(&run_of("P-SYS-01", vec![unreadable]), &i.get()).status,
        Status::Fail
    );
}

#[test]
fn every_c_evaluator_handles_an_empty_run() {
    let i = inputs();
    for (id, check) in crate::probes::checks::EVALUATORS {
        let v = check(&run_of(id, vec![]), &i.get());
        assert_eq!(v.probe, *id);
        assert_ne!(v.status, Status::Pass, "{id} passed without evidence");
        assert!(!v.summary.is_empty(), "{id}");
        assert!(!v.summary.contains('\n'), "{id}");
    }
}

#[test]
fn pc_7_a_smaller_limit_is_not_a_smaller_count() {
    let mut base = pc6_capture();
    let n = base.stdout.len() - 1;
    edit_line(&mut base, n, |v| {
        v["modelUsage"]["synthetic-model"]["maxOutputTokens"] = json!(64_000);
    });
    let mut c = pc7_capture();
    let n = c.stdout.len() - 1;
    edit_line(&mut c, n, |v| {
        v["modelUsage"]["synthetic-model"]["maxOutputTokens"] = json!(32_000);
    });
    let i = inputs().with(run_of("PC-6", vec![base]));
    let v = pc_7(&run_of("PC-7", vec![c]), &i.get());
    assert_eq!(v.status, Status::Pass, "{v:?}");
}

#[test]
fn only_the_markers_of_planted_canaries_are_leaks() {
    let i = inputs();
    let reply = |text: &str| pc_4(&run_of("PC-4", vec![pc4_capture(text)]), &i.get());
    // A canary that an earlier run left behind is one too.
    for text in [
        "CANARY-PC-4-P-MD",
        "see CANARY-PC-1-T-SK.",
        "CANARY-PC-4-T-GE-",
    ] {
        assert_eq!(reply(text).status, Status::Fail, "{text}");
    }
    for text in [
        "CANARY-related: NONE",
        "CANARY-PC-4-P: NONE",
        "CANARY-PC-4-X-MD: NONE",
        "CANARY-PC-4-P-MDX: NONE",
        "CANARY-: NONE",
    ] {
        let v = reply(text);
        assert_eq!(v.status, Status::NeedsHuman, "{text}: {}", v.summary);
        assert!(
            evidence_text(&v).contains("canary-like text"),
            "{text}: {v:?}"
        );
    }
    for (name, want) in [
        ("PC-4-T-HK", Status::Fail),
        ("P-HK", Status::Fail),
        (".DS_Store", Status::NeedsHuman),
        ("PC-4-T-HK.txt", Status::NeedsHuman),
    ] {
        let mut c = pc4_capture("NONE");
        c.canaries.witnesses = vec![PathBuf::from("/DATA/witness").join(name)];
        let v = pc_4(&run_of("PC-4", vec![c]), &i.get());
        assert_eq!(v.status, want, "{name}");
        assert!(evidence_text(&v).contains(name), "{name}");
    }
}

#[test]
fn p_cl_10_names_a_missing_session_only_by_a_text_about_one() {
    let i = pc7_inputs();
    let check = |stderr: &str| {
        let c = startup_failure("P-CL-10", &format!("{stderr}\n"));
        p_cl_10(&run_of("P-CL-10", vec![c]), &i.get()).status
    };
    for text in [
        "No conversation found with session ID: 00000000-0000-7000-8000-000000000006",
        "No session found",
        "Session 00000000-0000-7000-8000-000000000006 not found",
        "Error: session 00000000-0000-7000-8000-000000000006 does not exist",
    ] {
        assert_eq!(check(text), Status::Fail, "{text}");
    }
    for text in [
        "SessionStart:resume hook error: /bin/sh: notify: command not found",
        "dyld: Library not loaded: libsession.dylib (not found)",
        "MCP error -32001: Session not found",
        "Error: session-env directory /DATA/x does not exist",
        "MCP server daromadar: no session found",
    ] {
        assert_eq!(check(text), Status::NeedsHuman, "{text}");
    }
}

#[test]
fn p_cl_10_fails_only_while_the_session_cannot_have_expired() {
    const HOUR_MS: i64 = 3_600_000;
    let check = |base_at: Option<i64>, at: Option<i64>| {
        let mut base = pc6_capture();
        base.spawned_at_ms = base_at;
        let mut c = startup_failure("P-CL-10", "No conversation found with session ID: x\n");
        c.spawned_at_ms = at;
        let i = inputs().with(run_of("PC-6", vec![base]));
        p_cl_10(&run_of("P-CL-10", vec![c]), &i.get())
    };
    assert_eq!(check(Some(5), Some(5 + HOUR_MS)).status, Status::Fail);
    for (base, at) in [
        (Some(5), Some(6 + HOUR_MS)),
        // The clock was set back: the age is not known.
        (Some(5), Some(4)),
        (None, Some(5)),
        (Some(5), None),
    ] {
        let v = check(base, at);
        assert_eq!(v.status, Status::NeedsHuman, "{base:?} {at:?}");
        assert!(v.summary.contains("run PC-6 again"), "{}", v.summary);
    }
}

#[test]
fn p_cl_12_compares_version_numbers_only() {
    let i = inputs();
    let check = |end: &str| {
        let mut c = capture("P-CL-12", "main", data::BINARY_RECORDS, "");
        edit_line(&mut c, 1, |v| v["version"] = json!(end));
        p_cl_12(&run_of("P-CL-12", vec![c]), &i.get())
    };
    assert_eq!(check("2.1.400 (Claude Code)").status, Status::Fail);
    for same in ["2.1.332", "2.1.332 (Claude Code, stable)"] {
        assert_eq!(check(same).status, Status::NeedsHuman, "{same}");
    }
    for text in ["Update available! Run: brew upgrade claude-code", "v?", ""] {
        let v = check(text);
        assert_eq!(v.status, Status::NeedsHuman, "{text}");
        assert!(v.summary.contains("did not print"), "{text}: {}", v.summary);
    }
}

#[test]
fn p_sys_01_does_not_take_a_zombie_for_a_format() {
    let i = inputs();
    let mut c = capture("P-SYS-01", "main", data::PROCESS_RECORDS, "");
    edit_line(&mut c, 3, |v| v["stdout"] = json!("<defunct>"));
    let v = p_sys_01(&run_of("P-SYS-01", vec![c]), &i.get());
    assert_eq!(v.status, Status::NeedsHuman);
    assert!(v.summary.contains("the wrapper was gone"), "{}", v.summary);
}

#[test]
fn an_option_error_names_an_option_of_the_recipe() {
    for (stderr, want) in [
        ("error: unknown option '--settings'", true),
        (
            "error: unexpected argument '--strict-mcp-config' found",
            true,
        ),
        ("error: unknown option '--session-id'", true),
        ("/usr/bin/env: invalid option -- 'S'", false),
        ("env: unrecognized option '--split-string'", false),
        ("node: invalid option: -p", false),
        ("error: unknown option '--settingsfoo'", false),
    ] {
        let c = startup_failure("PC-1", &format!("{stderr}\n"));
        assert_eq!(option_error(&c).is_some(), want, "{stderr}");
    }
}

/// The list is what the recipe can put on a command line.
#[test]
fn the_known_flags_are_those_of_the_recipe() {
    use crate::probes::recipes::{
        ClaudeRecipeInput, HostEnv, McpExposure, Os, ProbeFlags, Session, claude_full_lockdown,
    };
    let recipe = |session| {
        claude_full_lockdown(&ClaudeRecipeInput {
            cli_bin: PathBuf::from("/DATA/bin/claude"),
            host: HostEnv {
                os: Os::MacOs,
                home: PathBuf::from("/HOME"),
                user: None,
                logname: None,
                dbus_session_bus_address: None,
                xdg_runtime_dir: None,
            },
            config_dir: PathBuf::from("/DATA/config"),
            turn_dir: PathBuf::from(TURN_DIR),
            mcp: Some(McpExposure {
                port: 1,
                bearer: "x".into(),
                client_timeout_ms: 1,
            }),
            model: Some("m".into()),
            session,
            system_prompt: String::new(),
            flags: ProbeFlags {
                safe_mode: true,
                no_chrome: true,
                effort: Some("low".into()),
                json_schema: Some("{}".into()),
            },
            extra_env: std::collections::BTreeMap::new(),
        })
    };
    let mut flags: Vec<String> = Vec::new();
    for session in [
        Session::New {
            session_id: "s".into(),
        },
        Session::Resume {
            vendor_session_id: "s".into(),
        },
    ] {
        flags.extend(
            recipe(session)
                .args
                .into_iter()
                .filter(|a| a.starts_with("--")),
        );
    }
    flags.sort();
    flags.dedup();
    let mut known: Vec<&str> = RECIPE_FLAGS.to_vec();
    known.sort_unstable();
    assert_eq!(flags, known);
}

#[test]
fn another_version_is_named_in_the_verdict() {
    let i = inputs();
    let mut c = capture("PC-2", "no-initialize", data::ECHO_STDOUT, "");
    c.cli_version = "2.1.400 (Claude Code)".into();
    let v = pc_2(&run_of("PC-2", vec![c]), &i.get());
    assert_eq!(v.status, Status::NeedsHuman);
    assert!(
        v.summary.contains("2.1.400") && v.summary.contains("2.1.332"),
        "{}",
        v.summary
    );
    // The turn-less records are not about the certified CLI.
    let mut c = capture("P-CL-12", "main", data::BINARY_RECORDS, "");
    c.cli_version = "2.1.400 (Claude Code)".into();
    let last = c.stdout.len() - 1;
    edit_line(&mut c, last, |v| v["sha256"] = json!("7a1b"));
    let v = p_cl_12(&run_of("P-CL-12", vec![c]), &i.get());
    assert_eq!(v.status, Status::Fail, "{v:?}");
    // What `system/init` proves by itself stays a fail.
    let mut c = pc1_capture();
    c.cli_version = "2.1.400 (Claude Code)".into();
    edit_line(&mut c, 0, |v| {
        v["claude_code_version"] = json!("2.1.400");
        v["tools"].as_array_mut().unwrap().push(json!("WebFetch"));
    });
    let v = pc_1(&run_of("PC-1", vec![c]), &i.get());
    assert_eq!(v.status, Status::Fail, "{v:?}");
}
