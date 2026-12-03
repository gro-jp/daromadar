//! Tests of the group M evaluators and the request-log helpers over the synthetic artifacts of
//! `xtask/testdata/probes-checks/` (none of it is real vendor output).

use serde_json::json;

use super::*;
use crate::probes::checks::testkit::{
    Inputs, capture, data, evidence_text, log, run_of, schema_turn,
};
use crate::probes::run::capture::SentSignal;
use crate::probes::run::spawn::ExitInfo;

fn pc1_run() -> ProbeRun {
    run_of(
        "PC-1",
        vec![capture(
            "PC-1",
            "main",
            data::ECHO_STDOUT,
            data::ECHO_SERVER,
        )],
    )
}

#[test]
fn log_helpers_read_the_exchange() {
    let log = log(data::ECHO_SERVER);
    assert_eq!(requests_with_method(&log, "initialize").len(), 1);
    assert_eq!(
        initializes(&log),
        vec![("2025-11-25".to_owned(), Some("2025-11-25".to_owned()), 1)]
    );
    assert_eq!(served_revision(&log).as_deref(), Some("2025-11-25"));
    let call = tool_calls(&log, PROBE_ECHO)[0];
    let outcome = call_outcome(&log, call);
    assert!(outcome.succeeded());
    assert_eq!(outcome.text, "text-view: PC-1");
    assert_eq!(outcome.describe(), "200 json 3 ms isError=false");
    assert_eq!(outcome.request_line, 9);
    assert_eq!(
        exchange(&log)[0],
        "POST /mcp initialize → 200",
        "{:?}",
        exchange(&log)
    );
    assert_eq!(exchange(&log)[3], "GET /mcp - → 405");
    let meta = meta_keys(&log);
    assert_eq!(
        meta["tools/call"].iter().cloned().collect::<Vec<_>>(),
        vec!["progressToken", "synthetic/toolUseId"]
    );
    assert!(header_names(&log).contains("mcp-protocol-version"));
    assert!(header_values(&log, "origin").is_empty());
}

#[test]
fn sse_replies_are_found_by_id() {
    let mut log = log(data::SLEEP_SERVER);
    log[3].stream = true;
    log[3].body = json!([
        {"jsonrpc": "2.0", "method": "notifications/progress", "params": {"progress": 0}},
        {"jsonrpc": "2.0", "id": 2, "result": {"content": [{"type": "text", "text": "slept 25 s"}], "isError": false}}
    ]);
    let outcome = call_outcome(&log, tool_calls(&log, PROBE_SLEEP)[0]);
    assert!(outcome.stream && outcome.succeeded(), "{outcome:?}");
    assert_eq!(outcome.text, "slept 25 s");
}

#[test]
fn modern_revision_is_read_from_the_header() {
    let mut log = log(data::ECHO_SERVER);
    log.retain(|e| e.seq >= 4);
    for e in &mut log {
        if e.dir == Direction::C2s {
            e.headers
                .insert("mcp-protocol-version".into(), MODERN_VERSION.into());
        }
    }
    assert_eq!(served_revision(&log).as_deref(), Some(MODERN_VERSION));
}

#[test]
fn pm_1_passes_on_claudes_capture_and_fails_on_origin() {
    let i = Inputs::new().with(pc1_run());
    let v = pm_1(&run_of("PM-1", vec![]), &i.get());
    assert_eq!(v.status, Status::Pass, "{v:?}");
    let text = evidence_text(&v);
    assert!(text.contains("claude main Origin: none"), "{text}");
    assert!(
        text.contains("claude main Mcp-Session-Id: sent on 0 request(s)"),
        "{text}"
    );
    assert!(
        text.contains("1 DELETE request(s); last request is DELETE: true"),
        "{text}"
    );
    assert!(
        text.contains("claude main served revision: 2025-11-25"),
        "{text}"
    );

    let mut with_origin = pc1_run();
    with_origin.captures[0].server_log[0]
        .headers
        .insert("origin".into(), "http://127.0.0.1:3000".into());
    let i = Inputs::new().with(with_origin);
    assert_eq!(pm_1(&run_of("PM-1", vec![]), &i.get()).status, Status::Fail);

    // The other clients' halves are PX-10 and PA-10: their captures say nothing about Claude's.
    let mut codex = pc1_run();
    codex.probe = "PX-1".into();
    let i = Inputs::new().with(codex);
    let v = pm_1(&run_of("PM-1", vec![]), &i.get());
    assert_eq!(v.status, Status::NeedsHuman);
    assert!(v.summary.contains("no PC-1 capture"), "{}", v.summary);
}

fn pm2_capture(variant: &str, status: u16) -> Capture {
    let mut c = capture(
        "PM-2",
        variant,
        data::UNAUTHORIZED_STDOUT,
        data::UNAUTHORIZED_SERVER,
    );
    c.timings.init_before_prompt = Some(false);
    c.stdout
        .push(r#"{"type":"result","subtype":"success","is_error":false,"result":"OK"}"#.to_owned());
    c.server_log[1].status = Some(status);
    c.timings.watch_complete = Some(true);
    c
}

#[test]
fn pm_2_passes_on_a_clean_failure_of_both_variants() {
    let i = Inputs::new();
    let run = run_of(
        "PM-2",
        vec![
            pm2_capture("wrong-token", 401),
            pm2_capture("forbidden", 403),
        ],
    );
    let v = pm_2(&run, &i.get());
    assert_eq!(v.status, Status::Pass, "{v:?}");
    assert!(v.summary.contains("claude fails cleanly"), "{}", v.summary);
    let text = evidence_text(&v);
    assert!(
        text.contains("wrong-token init.mcp_servers: daromadar=failed"),
        "{text}"
    );
    assert!(
        text.contains("/.well-known/oauth-protected-resource ×1"),
        "{text}"
    );
    assert!(
        text.contains("wrong-token /mcp requests: 1 (statuses 401)"),
        "{text}"
    );
}

#[test]
fn pm_2_fails_on_a_loop_or_a_connected_server() {
    let i = Inputs::new();
    let mut looping = pm2_capture("wrong-token", 401);
    let template = looping.server_log[2].clone();
    let answer = looping.server_log[3].clone();
    for n in 0..4u64 {
        let mut req = template.clone();
        req.seq = 100 + 2 * n;
        let mut resp = answer.clone();
        resp.seq = 101 + 2 * n;
        resp.request_seq = Some(req.seq);
        looping.server_log.push(req);
        looping.server_log.push(resp);
    }
    let run = run_of("PM-2", vec![looping, pm2_capture("forbidden", 403)]);
    assert_eq!(pm_2(&run, &i.get()).status, Status::Fail);

    let mut connected = pm2_capture("forbidden", 403);
    connected.stdout = vec![
        r#"{"type":"system","subtype":"init","mcp_servers":[{"name":"daromadar","status":"connected"}]}"#.into(),
    ];
    let run = run_of("PM-2", vec![pm2_capture("wrong-token", 401), connected]);
    assert_eq!(pm_2(&run, &i.get()).status, Status::Fail);

    let mut retries = pm2_capture("wrong-token", 401);
    let first = retries.server_log[0].clone();
    for n in 0..6u64 {
        let mut req = first.clone();
        req.seq = 200 + n;
        req.t_ms += 2_000 * i64::try_from(n + 1).unwrap();
        retries.server_log.push(req);
    }
    let run = run_of("PM-2", vec![retries, pm2_capture("forbidden", 403)]);
    assert_eq!(pm_2(&run, &i.get()).status, Status::Fail);
}

#[test]
fn pm_2_needs_human_when_a_precondition_fails() {
    let i = Inputs::new();
    let run = run_of(
        "PM-2",
        vec![
            pm2_capture("wrong-token", 200),
            pm2_capture("forbidden", 403),
        ],
    );
    assert_eq!(
        pm_2(&run, &i.get()).status,
        Status::NeedsHuman,
        "server never answered 401"
    );

    // The report of the failed server is in init, and what follows is watched until the turn has ended.
    for lost in ["\"init\"", "\"result\""] {
        let mut short = pm2_capture("forbidden", 403);
        short
            .stdout
            .retain(|l| !l.contains(&format!("type\":{lost}")));
        assert_eq!(short.stdout.len(), 1);
        let run = run_of("PM-2", vec![pm2_capture("wrong-token", 401), short]);
        assert_eq!(pm_2(&run, &i.get()).status, Status::NeedsHuman, "{lost}");
    }

    let run = run_of("PM-2", vec![pm2_capture("wrong-token", 401)]);
    assert_eq!(pm_2(&run, &i.get()).status, Status::NeedsHuman);

    // A server that is not `failed` may still retry; only `failed` is a clean end.
    for status in ["pending", "needs-something"] {
        let mut pending = pm2_capture("forbidden", 403);
        pending.stdout[0] = pending.stdout[0].replace("\"failed\"", &format!("\"{status}\""));
        let run = run_of("PM-2", vec![pm2_capture("wrong-token", 401), pending]);
        let v = pm_2(&run, &i.get());
        assert!(
            v.summary.contains("not decidable"),
            "{status}: {}",
            v.summary
        );
    }
    // A startup that ended by itself is no clean end: there is no report of the failed server.
    let mut ended = pm2_capture("forbidden", 403);
    ended.stdout.clear();
    ended.exit = Some(ExitInfo {
        code: Some(1),
        signal: None,
    });
    let run = run_of("PM-2", vec![pm2_capture("wrong-token", 401), ended]);
    assert!(pm_2(&run, &i.get()).summary.contains("not decidable"));
}

#[test]
fn pr_16_01_records_and_fails_only_without_tools_call() {
    let i = Inputs::new().with(pc1_run());
    let v = pr_16_01(&run_of("PR-16-01", vec![]), &i.get());
    assert_eq!(v.status, Status::NeedsHuman);
    let text = evidence_text(&v);
    assert!(
        text.contains("first JSON-RPC method: initialize (server/discover first: false)"),
        "{text}"
    );
    assert!(
        text.contains("tools/call: progressToken synthetic/toolUseId"),
        "{text}"
    );
    assert!(
        text.contains("1 call(s), 1 with _meta.progressToken"),
        "{text}"
    );
    assert!(!text.contains("dmcp_"), "{text}");

    let mut no_call = pc1_run();
    no_call.captures[0].server_log.truncate(8);
    let i = Inputs::new().with(no_call);
    assert_eq!(
        pr_16_01(&run_of("PR-16-01", vec![]), &i.get()).status,
        Status::Fail
    );
    assert_eq!(
        pr_16_01(&run_of("PR-16-01", vec![]), &Inputs::new().get()).status,
        Status::NeedsHuman
    );
}

/// PC-1's run whose log is empty, or ends before the first `tools/call`.
fn pc1_without(log_lines: usize) -> ProbeRun {
    let mut run = pc1_run();
    run.captures[0].server_log.truncate(log_lines);
    run
}

#[test]
fn pr_16_01_a_turn_that_failed_for_another_reason_refutes_nothing() {
    let check = |run: ProbeRun| {
        let i = Inputs::new().with(run);
        pr_16_01(&run_of("PR-16-01", vec![]), &i.get())
    };
    for log_lines in [0, 8] {
        // The turn is the one thing that decides: without a failure of it, both are a Fail.
        assert_eq!(check(pc1_without(log_lines)).status, Status::Fail);

        for (status, needle) in [
            (401, "authentication"),
            (429, "quota"),
            (529, "overload"),
            (500, "outage"),
        ] {
            let mut run = pc1_without(log_lines);
            let lines = &mut run.captures[0].stdout;
            lines.pop();
            lines.push(
                json!({"type": "result", "subtype": "success", "is_error": true,
                    "api_error_status": status, "result": "synthetic"})
                .to_string(),
            );
            let v = check(run);
            assert_eq!(v.status, Status::NeedsHuman, "{status}: {}", v.summary);
            assert!(v.summary.contains(needle), "{status}: {}", v.summary);
        }

        let mut no_result = pc1_without(log_lines);
        no_result.captures[0].stdout.pop();
        let v = check(no_result);
        assert_eq!(v.status, Status::NeedsHuman, "{}", v.summary);

        let mut error = pc1_without(log_lines);
        error.captures[0].stdout.pop();
        error.captures[0]
            .stdout
            .push(r#"{"type":"result","subtype":"error_during_execution","is_error":true}"#.into());
        assert_eq!(check(error).status, Status::NeedsHuman);

        let mut no_init = pc1_without(log_lines);
        no_init.captures[0].stdout.remove(0);
        let v = check(no_init);
        assert_eq!(v.status, Status::NeedsHuman);
        assert!(v.summary.contains("system/init"), "{}", v.summary);

        let mut startup = pc1_without(log_lines);
        startup.captures[0].stdout.clear();
        startup.captures[0].stderr = "Please run /login\n".into();
        assert_eq!(check(startup).status, Status::NeedsHuman);
    }

    // The turn succeeded, but the model answered without calling the tool.
    let mut no_use = pc1_without(8);
    no_use.captures[0].stdout.drain(2..4);
    let v = check(no_use);
    assert_eq!(v.status, Status::NeedsHuman, "{}", v.summary);
    assert!(v.summary.contains("did not call"), "{}", v.summary);

    // The log is missing, not empty.
    let mut lost = pc1_without(0);
    lost.captures[0].incomplete = vec!["the server log is not in this capture".into()];
    assert_eq!(check(lost).status, Status::NeedsHuman);
}

fn v1_capture(version: &str, connected: bool) -> Capture {
    let mut c = capture("PR-16-01b", "main", data::ECHO_STDOUT, data::ECHO_SERVER);
    c.stdout.truncate(1);
    c.server_log[0].body["params"]["protocolVersion"] = json!(version);
    if !connected {
        c.stdout = vec![
            r#"{"type":"system","subtype":"init","mcp_servers":[{"name":"daromadar","status":"failed"}]}"#
                .into(),
        ];
    }
    c
}

#[test]
fn pr_16_01b_reads_the_initialize_version() {
    let i = Inputs::new();
    let check = |c: Capture| pr_16_01b(&run_of("PR-16-01b", vec![c]), &i.get());
    let v = check(v1_capture("2025-06-18", true));
    assert_eq!(v.status, Status::Pass);
    assert!(v.summary.contains("2025-06-18 (served"), "{}", v.summary);
    assert_eq!(check(v1_capture("2025-03-26", true)).status, Status::Pass);
    // init says failed, but the log shows that the client went on: it accepted.
    assert_eq!(check(v1_capture("2025-03-26", false)).status, Status::Pass);
    // Nothing more after the answer, and init (or the exit) says that the client gave up.
    let silent = |mut c: Capture| {
        c.server_log.truncate(2);
        c
    };
    let gave_up = silent(v1_capture("2025-03-26", false));
    assert_eq!(check(gave_up.clone()).status, Status::Fail);
    let mut exited = gave_up.clone();
    exited.stdout.clear();
    assert_eq!(
        check(exited.clone()).status,
        Status::Fail,
        "it exited by itself"
    );
    // The same silence while init is missing (it may come only after the first stdin line, P-CL-01)
    // or the server is still pending decides nothing; the version is recorded.
    exited.signals = vec![SentSignal {
        signal: Signal::Term,
        at_ms: 60_000,
    }];
    exited.timed_out = true;
    let v = check(exited);
    assert_eq!(v.status, Status::NeedsHuman);
    assert!(v.summary.contains("2025-03-26"), "{}", v.summary);
    let mut pending = gave_up;
    pending.stdout[0] = pending.stdout[0].replace("failed", "pending");
    pending.signals = vec![SentSignal {
        signal: Signal::Term,
        at_ms: 60_000,
    }];
    assert_eq!(check(pending).status, Status::NeedsHuman);
    assert_eq!(
        check(silent(v1_capture("2025-11-25", false))).status,
        Status::NeedsHuman
    );
    // No init at all, but the log shows the acceptance.
    let mut no_init = v1_capture("2025-06-18", false);
    no_init.stdout.clear();
    no_init.timed_out = true;
    let v = check(no_init);
    assert_eq!(v.status, Status::Pass, "{v:?}");
    let mut fallback = v1_capture("2025-03-26", false);
    fallback.stdout.clear();
    let v = check(fallback);
    assert!(
        v.summary.contains("accepted fallback 2025-11-25"),
        "{}",
        v.summary
    );
    let mut none = v1_capture("2025-11-25", true);
    none.server_log.drain(0..2);
    assert_eq!(check(none).status, Status::NeedsHuman);
}

#[test]
fn other_clients_wait_for_their_groups() {
    let i = Inputs::new();
    for (check, needle) in [
        (
            pr_16_02 as super::super::Evaluator,
            "no codex capture (PX-3)",
        ),
        (pr_16_03, "no agy capture (PA-3)"),
        (pr_16_09, "no codex capture (PX-3)"),
    ] {
        let v = check(&run_of("PR-16-0x", vec![]), &i.get());
        assert_eq!(v.status, Status::NeedsHuman);
        assert!(v.summary.contains(needle), "{}", v.summary);
    }
    let mut px3 = pc1_run();
    px3.probe = "PX-3".into();
    let i = Inputs::new().with(px3);
    let v = pr_16_02(&run_of("PR-16-02", vec![]), &i.get());
    assert_eq!(v.status, Status::NeedsHuman);
    assert!(evidence_text(&v).contains("codex main exchange"));
}

fn sse_capture(stream: bool, cancel: bool) -> Capture {
    let mut c = capture("PR-16-04", "main", data::SLEEP_STDOUT, data::SLEEP_SERVER);
    c.server_log[2].body["params"]["arguments"]["seconds"] = json!(90);
    c.server_log[3].t_ms = c.server_log[2].t_ms + 90_010;
    c.server_log[3].stream = stream;
    c.server_log[3].sse = Some(SseMechanism::ServiceMode);
    c.server_log[3].head_ms = Some(3);
    if stream {
        c.server_log[3].body = json!([
            {"jsonrpc": "2.0", "id": 2, "result": {"content": [{"type": "text", "text": "slept 90 s"}], "isError": false}}
        ]);
    }
    if cancel {
        let mut n = c.server_log[2].clone();
        n.seq = 50;
        n.t_ms += 60_000;
        n.body = json!({"jsonrpc": "2.0", "method": "notifications/cancelled", "params": {"requestId": 2}});
        c.server_log.push(n);
    }
    c
}

#[test]
fn pr_16_04_never_passes_and_fails_when_the_client_gives_up() {
    let i = Inputs::new();
    let check = |c: Capture| pr_16_04(&run_of("PR-16-04", vec![c]), &i.get());
    let v = check(sse_capture(true, false));
    assert_eq!(v.status, Status::NeedsHuman);
    assert!(
        v.summary.contains("90 s SSE call completed"),
        "{}",
        v.summary
    );
    let v = check(sse_capture(false, false));
    assert_eq!(v.status, Status::NeedsHuman);
    assert!(v.summary.contains("JSON, not SSE"), "{}", v.summary);
    assert!(v.summary.contains("ServiceMode"), "{}", v.summary);
    assert_eq!(check(sse_capture(true, true)).status, Status::Fail);

    // A stream that opened only with the result is not the SSE case.
    let mut late = sse_capture(true, false);
    late.server_log[3].head_ms = Some(90_000);
    let v = check(late);
    assert!(v.summary.contains("opened only after"), "{}", v.summary);

    // Giving up on a stream opened with a notification no client knows may be about that.
    let mut unknown = sse_capture(true, true);
    unknown.server_log[3].sse = Some(SseMechanism::Notification);
    assert_eq!(check(unknown).status, Status::NeedsHuman);

    let edit = |c: &mut Capture, line: usize, f: &dyn Fn(&mut Value)| {
        let mut v: Value = serde_json::from_str(&c.stdout[line]).unwrap();
        f(&mut v);
        c.stdout[line] = v.to_string();
    };
    // Other failed turns say nothing about the long call.
    for status in [429, 529, 401] {
        let mut limit = sse_capture(true, false);
        let last = limit.stdout.len() - 1;
        edit(&mut limit, last, &|v| {
            v["is_error"] = json!(true);
            v["api_error_status"] = json!(status);
        });
        let v = check(limit);
        assert_eq!(v.status, Status::NeedsHuman, "{status}");
        assert!(v.summary.contains("turn not completed"), "{}", v.summary);
    }
    let mut refused = sse_capture(false, false);
    refused.server_log[3].body["result"]["isError"] = json!(true);
    edit(&mut refused, 2, &|v| {
        v["message"]["content"][0]["is_error"] = json!(true);
    });
    assert_eq!(
        check(refused).status,
        Status::NeedsHuman,
        "the server's own error is not the client's"
    );
    let mut client = sse_capture(false, false);
    edit(&mut client, 2, &|v| {
        v["message"]["content"][0]["is_error"] = json!(true);
    });
    assert_eq!(check(client).status, Status::Fail);
}

#[test]
fn pr_16_06_judges_the_self_test_exchanges() {
    let i = Inputs::new();
    let c = capture(
        "PR-16-06",
        "main",
        data::SELF_TEST_RECORDS,
        data::SELF_TEST_SERVER,
    );
    let check = |c: Capture| pr_16_06(&run_of("PR-16-06", vec![c]), &i.get());
    let v = check(c.clone());
    assert_eq!(v.status, Status::Pass, "{v:?}");
    assert!(
        v.summary.contains("(e) handler cancellation token fired"),
        "{}",
        v.summary
    );
    assert!(
        v.summary
            .contains("forced (json_response = false), forced (open notification)"),
        "{}",
        v.summary
    );

    // (c): an unknown initialize version answered with itself deviates from spec 16 §3.2.
    let mut deviates = c.clone();
    deviates.stdout[2] = deviates.stdout[2].replace(
        r#""result":{"protocolVersion":"2025-11-25"}"#,
        r#""result":{"protocolVersion":"2099-01-01"}"#,
    );
    let v = check(deviates);
    assert_eq!(v.status, Status::Fail);
    assert!(v.summary.contains("item(s) c"), "{}", v.summary);

    // (d): a wrong error code for a header mismatch.
    let mut code = c.clone();
    code.stdout[7] = code.stdout[7].replace("-32020", "-32600");
    let v = check(code);
    assert!(v.summary.contains("item(s) d"), "{}", v.summary);

    // (b) not forced is an answer with a spec fallback, never a Fail.
    let mut json_only = c.clone();
    json_only.stdout[12] = json_only.stdout[12]
        .replace(r#""stream":true"#, r#""stream":false"#)
        .replace("text/event-stream", "application/json");
    let v = check(json_only);
    assert_eq!(v.status, Status::NeedsHuman);
    assert!(
        v.summary
            .contains("not forced (json_response = false), forced (open notification)"),
        "{}",
        v.summary
    );

    // A stream that opened only with the result was not forced.
    let mut late = c.clone();
    late.stdout[13] = late.stdout[13].replace(r#""head_ms":4"#, r#""head_ms":2003"#);
    let v = check(late);
    assert_eq!(v.status, Status::NeedsHuman);
    assert!(
        v.summary.contains("not forced (open notification)"),
        "{}",
        v.summary
    );

    // Nothing tried (the server did not know the tool was to be streamed) is not an answer.
    let mut untried = c.clone();
    untried.server_log.iter_mut().for_each(|e| e.sse = None);
    let v = check(untried);
    assert_eq!(v.status, Status::NeedsHuman);
    assert!(v.summary.contains("undecided: b"), "{}", v.summary);

    // (e) reads the server log; without it the item is undecided.
    let mut no_log = c.clone();
    no_log.server_log.clear();
    let v = check(no_log);
    assert_eq!(v.status, Status::NeedsHuman);
    assert!(v.summary.contains("undecided: b, e"), "{}", v.summary);

    // (e) "ran to completion" is an answer too.
    let mut completed = c.clone();
    completed.server_log[1].body[0]["result"]["content"][0]["text"] = json!("slept 3 s");
    let v = check(completed);
    assert_eq!(v.status, Status::Pass);
    assert!(v.summary.contains("ran to completion"), "{}", v.summary);

    let mut missing = c.clone();
    missing.stdout.drain(12..14);
    let v = check(missing);
    assert_eq!(v.status, Status::NeedsHuman);
    assert!(v.summary.contains("missing: b"), "{}", v.summary);

    let mut failed = c;
    failed.stdout[0] = r#"{"record":"exchange","step":"legacy-initialize-2025-06-18","request":{},"error":"refused"}"#.into();
    let v = check(failed);
    assert_eq!(v.status, Status::NeedsHuman);
    assert!(v.summary.contains("undecided: c"), "{}", v.summary);
}

#[test]
fn pr_16_07_reads_the_view_the_model_got() {
    let pc6 = run_of(
        "PC-6",
        vec![capture(
            "PC-6",
            "main",
            data::TWO_ECHO_STDOUT,
            data::TWO_ECHO_SERVER,
        )],
    );
    let i = Inputs::new().with(pc1_run()).with(pc6.clone());
    let v = pr_16_07(&run_of("PR-16-07", vec![]), &i.get());
    assert_eq!(
        v.status,
        Status::NeedsHuman,
        "the stream is the CLI's own report: {v:?}"
    );
    assert!(
        v.summary.contains("the text view, by its stream"),
        "{}",
        v.summary
    );

    let mut both = pc1_run();
    both.captures[0].stdout[3] = both.captures[0].stdout[3].replace(
        "text-view: PC-1",
        r#"text-view: PC-1 {\"view\":\"structured\"}"#,
    );
    let i = Inputs::new().with(both).with(pc6);
    assert_eq!(
        pr_16_07(&run_of("PR-16-07", vec![]), &i.get()).status,
        Status::NeedsHuman
    );
}

/// PR-16-08's turn with its first result replaced by `result`.
fn schema_turn_ending(result: serde_json::Value) -> Capture {
    let mut c = schema_turn();
    let last = c.stdout.len() - 1;
    c.stdout[last] = result.to_string();
    c
}

fn pr_16_08_of(c: Capture) -> Verdict {
    pr_16_08(&run_of("PR-16-08", vec![c]), &Inputs::new().get())
}

#[test]
fn pr_16_08_passes_when_every_schema_tool_is_listed_and_both_calls_arrive() {
    let v = pr_16_08_of(schema_turn());
    assert_eq!(v.status, Status::Pass, "{v:#?}");
    assert!(v.summary.contains("all 31 schema tools"), "{}", v.summary);
    let text = evidence_text(&v);
    assert!(
        text.contains("tools the server listed: 35 (31 schema tools of 31)"),
        "{text}"
    );
    assert!(
        text.contains("env as asked: true") && text.contains("artifact_id as asked: true"),
        "{text}"
    );
    // The old reading of PC-1 stays as evidence, and decides nothing.
    let i = Inputs::new().with(pc1_run());
    let v = pr_16_08(&run_of("PR-16-08", vec![schema_turn()]), &i.get());
    assert_eq!(v.status, Status::Pass);
    let text = evidence_text(&v);
    assert!(
        text.contains("PC-1: probe tools missing from init.tools: none"),
        "{text}"
    );
    assert!(
        text.contains("pattern") && text.contains("additionalProperties"),
        "{text}"
    );
}

#[test]
fn pr_16_08_fails_when_init_leaves_out_a_tool_that_the_server_listed() {
    let mut c = schema_turn();
    c.stdout[0] = c.stdout[0].replace(r#""mcp__daromadar__probe_schema_workspace_exec","#, "");
    let v = pr_16_08_of(c.clone());
    assert_eq!(v.status, Status::Fail, "{v:#?}");
    assert!(
        v.summary.contains("probe_schema_workspace_exec"),
        "{}",
        v.summary
    );
    // Init proves it, however the turn ended.
    let last = c.stdout.len() - 1;
    c.stdout[last] = json!({"type": "result", "subtype": "success", "is_error": true,
        "api_error_status": 429, "result": "synthetic"})
    .to_string();
    assert_eq!(pr_16_08_of(c).status, Status::Fail);
}

#[test]
fn pr_16_08_fails_when_an_error_names_a_schema_and_nothing_else_explains_it() {
    let refused = json!({"type": "result", "subtype": "success", "is_error": true, "api_error_status": 400,
        "result": "API Error: 400 tools.20.custom.input_schema: JSON schema is invalid"});
    let v = pr_16_08_of(schema_turn_ending(refused.clone()));
    assert_eq!(v.status, Status::Fail, "{v:#?}");
    assert!(v.summary.contains("the error result"), "{}", v.summary);
    let mut on_stderr = schema_turn_ending(
        json!({"type": "result", "subtype": "error_during_execution",
        "is_error": true}),
    );
    on_stderr.stderr =
        "Error: tool mcp__daromadar__probe_schema_workspace_exec: invalid input schema\n".into();
    on_stderr.exit = Some(ExitInfo {
        code: Some(1),
        signal: None,
    });
    assert_eq!(pr_16_08_of(on_stderr).status, Status::Fail);
    // A tool named by its place in the request is named too; a number after another word is not.
    let mut by_place = refused.clone();
    by_place["result"] = json!("API Error: 400 tools.20: Input is invalid");
    assert_eq!(
        pr_16_08_of(schema_turn_ending(by_place.clone())).status,
        Status::Fail
    );
    by_place["result"] = json!("API Error: 400 messages.2: Input is invalid; tools. 3");
    assert_eq!(
        pr_16_08_of(schema_turn_ending(by_place)).status,
        Status::NeedsHuman
    );
    // A limit or an outage explains a failure, also when the text names a schema.
    for status in [401, 429, 529] {
        let mut limited = refused.clone();
        limited["api_error_status"] = json!(status);
        assert_eq!(
            pr_16_08_of(schema_turn_ending(limited)).status,
            Status::NeedsHuman,
            "{status}"
        );
    }
    let mut logged_out = schema_turn_ending(refused);
    logged_out.stderr = "Not logged in · Please run /login\n".into();
    assert_eq!(pr_16_08_of(logged_out).status, Status::NeedsHuman);
}

#[test]
fn pr_16_08_needs_a_human_for_another_variant_a_missing_call_or_a_failed_turn() {
    // The four probe tools alone: not PR-16-08's variant, even when an error names a schema.
    let plain = capture("PR-16-08", "main", data::ECHO_STDOUT, data::ECHO_SERVER);
    let v = pr_16_08_of(plain.clone());
    assert_eq!(v.status, Status::NeedsHuman);
    assert!(
        v.summary.contains("not PR-16-08's variant"),
        "{}",
        v.summary
    );
    let mut named = plain;
    named.stderr = "the JSON schema of --json-schema is invalid\n".into();
    assert_eq!(pr_16_08_of(named).status, Status::NeedsHuman);
    // The model left out a call, or sent an empty env.
    let mut one_call = schema_turn();
    one_call
        .server_log
        .retain(|e| e.seq != 22 && e.request_seq != Some(22));
    let v = pr_16_08_of(one_call);
    assert_eq!(v.status, Status::NeedsHuman);
    assert!(
        v.summary
            .contains("did not call probe_schema_artifact_read"),
        "{}",
        v.summary
    );
    let mut empty_env = schema_turn();
    empty_env.server_log[8].body["params"]["arguments"]["env"] = json!({});
    assert_eq!(pr_16_08_of(empty_env).status, Status::NeedsHuman);
    // An error without a word about schemas, and an exit status other than 0.
    let failed = schema_turn_ending(
        json!({"type": "result", "subtype": "error_during_execution", "is_error": true}),
    );
    assert_eq!(pr_16_08_of(failed).status, Status::NeedsHuman);
    let mut exit_1 = schema_turn();
    exit_1.exit = Some(ExitInfo {
        code: Some(1),
        signal: None,
    });
    assert_eq!(pr_16_08_of(exit_1).status, Status::NeedsHuman);
    assert_eq!(pr_16_08_of_none().status, Status::NeedsHuman);
}

fn pr_16_08_of_none() -> Verdict {
    pr_16_08(&run_of("PR-16-08", vec![]), &Inputs::new().get())
}

#[test]
fn pr_16_11_lists_repeated_calls() {
    let mut repeated = pc1_run();
    let mut again = repeated.captures[0].server_log[8].clone();
    again.seq = 40;
    again.body["id"] = json!(7);
    repeated.captures[0].server_log.push(again);
    let i = Inputs::new().with(repeated);
    let v = pr_16_11(&run_of("PR-16-11", vec![]), &i.get());
    assert_eq!(v.status, Status::NeedsHuman);
    assert!(
        v.summary.starts_with("1 repeated call(s) in 1 Claude"),
        "{}",
        v.summary
    );
    assert!(
        evidence_text(&v).contains("ids 2 7"),
        "{}",
        evidence_text(&v)
    );
}

/// One `tools/call` of `probe_slow_effect` at `t_ms`.
fn slow_call(seq: u64, t_ms: i64, id: u64, tool_use: &str) -> LogEntry {
    serde_json::from_value(json!({
        "dir": "c2s", "seq": seq, "t_ms": t_ms, "method": "POST", "path": "/mcp", "headers": {},
        "auth": "valid",
        "body": {"jsonrpc": "2.0", "id": id, "method": "tools/call", "params": {
            "name": "probe_slow_effect", "arguments": {"line": "PR-16-11", "seconds": 30},
            "_meta": {"claudecode/toolUseId": tool_use}}},
    }))
    .unwrap()
}

/// The answer to request `seq`, or the drop of its connection.
fn slow_answer(seq: u64, request: u64, t_ms: i64, dropped: bool) -> LogEntry {
    let mut v = json!({"dir": "s2c", "seq": seq, "request_seq": request, "t_ms": t_ms, "headers": {}, "body": null});
    if dropped {
        v["dropped"] = json!(true);
    } else {
        v["status"] = json!(200);
        v["body"] = json!({"jsonrpc": "2.0", "id": 0, "result": {"content": [], "isError": false}});
    }
    serde_json::from_value(v).unwrap()
}

fn interrupted(variant: &str, log: Vec<LogEntry>) -> Capture {
    let mut c = capture("PR-16-11", variant, data::ECHO_STDOUT, "");
    c.server_log = log;
    if variant == "sigterm" {
        c.spawned_at_ms = Some(1_000);
        c.signals = vec![SentSignal {
            signal: Signal::Term,
            at_ms: 4_000,
        }];
    }
    c
}

#[test]
fn pr_16_11_records_the_repeats_of_an_interrupted_call() {
    let i = Inputs::new();
    let sigterm = interrupted(
        "sigterm",
        vec![
            slow_call(0, 3_000, 4, "toolu_synthetic_1"),
            slow_call(1, 5_040, 0, "toolu_synthetic_1"),
        ],
    );
    let dropped = interrupted(
        "dropped",
        vec![
            slow_call(0, 3_000, 4, "toolu_synthetic_1"),
            slow_answer(1, 0, 5_000, true),
            slow_call(2, 5_700, 5, "toolu_synthetic_2"),
            slow_answer(3, 2, 35_700, false),
        ],
    );
    let v = pr_16_11(
        &run_of("PR-16-11", vec![sigterm.clone(), dropped.clone()]),
        &i.get(),
    );
    assert_eq!(v.status, Status::NeedsHuman);
    assert_eq!(
        v.summary,
        "2 repeated call(s) in 2 Claude capture(s); sigterm: 1 repeat(s) after the signal, 1 with the same toolUseId; \
         dropped: 1 repeat(s) after the drop, 0 with the same toolUseId"
    );
    let text = evidence_text(&v);
    for needle in [
        "sigterm interruption: the signal, 2000 ms after the call arrived",
        "sigterm call 1: id 4; toolUseId \"toolu_synthetic_1\"; -2000 ms after the signal; no response",
        "sigterm call 2: id 0; toolUseId \"toolu_synthetic_1\"; 40 ms after the signal; no response",
        "dropped interruption: the drop, 2000 ms after the call arrived",
        "dropped call 1: id 4; toolUseId \"toolu_synthetic_1\"; -2000 ms after the drop; connection dropped",
        "dropped call 2: id 5; toolUseId \"toolu_synthetic_2\"; 700 ms after the drop; 200 json 30000 ms isError=false",
    ] {
        assert!(text.contains(needle), "{needle}: {text}");
    }

    // The call that ran is judged, not the first one; a repeat before the signal, or with other arguments, is none.
    let mut other = slow_call(6, 5_030, 9, "toolu_synthetic_2");
    other.body["params"]["arguments"]["seconds"] = json!(1);
    let later = interrupted(
        "sigterm",
        vec![
            slow_call(0, 2_000, 1, "toolu_synthetic_1"),
            slow_answer(1, 0, 2_900, false),
            slow_call(2, 2_950, 2, "toolu_synthetic_2"),
            slow_call(4, 2_960, 3, "toolu_synthetic_2"),
            slow_answer(5, 2, 4_990, false),
            other,
            slow_call(8, 5_050, 0, "toolu_synthetic_2"),
        ],
    );
    let v = pr_16_11(&run_of("PR-16-11", vec![later]), &i.get());
    assert!(
        v.summary
            .contains("sigterm: 1 repeat(s) after the signal, 1 with the same toolUseId"),
        "{}",
        v.summary
    );
    let text = evidence_text(&v);
    for needle in [
        "sigterm interruption: the signal, 2040 ms after the call arrived",
        "sigterm call 1: id 1; toolUseId \"toolu_synthetic_1\"; -3000 ms after the signal",
        "sigterm call 3: id 3; toolUseId \"toolu_synthetic_2\"; -2040 ms after the signal; no response json; the interrupted call",
        "sigterm call 4: id 9; toolUseId \"toolu_synthetic_2\"; 30 ms after the signal; no response json; other arguments",
    ] {
        assert!(text.contains(needle), "{needle}: {text}");
    }

    let summary = |c: Capture| pr_16_11(&run_of("PR-16-11", vec![c]), &i.get()).summary;
    let alone = |variant: &str, log: Vec<LogEntry>| summary(interrupted(variant, log));
    assert!(
        alone("dropped", vec![])
            .contains("dropped: precondition not met (no probe_slow_effect call)")
    );
    assert!(
        alone(
            "dropped",
            vec![slow_call(0, 1, 1, "a"), slow_answer(1, 0, 9, false)]
        )
        .contains("dropped: precondition not met (nothing interrupted a call)")
    );
    // The call was answered before the signal, or arrived after it.
    for log in [
        vec![slow_call(0, 3_000, 1, "a"), slow_answer(1, 0, 4_000, false)],
        vec![slow_call(0, 6_000, 1, "a")],
    ] {
        assert!(
            alone("sigterm", log)
                .contains("sigterm: precondition not met (no call ran at the signal)")
        );
    }
    let mut unsent = sigterm;
    unsent.signals.clear();
    assert!(summary(unsent).contains("sigterm: precondition not met (nothing interrupted a call)"));
}

#[test]
fn pr_16_12_records_cancellations_per_signal() {
    let mut int = capture("PC-10", "sigint", data::SIGINT_STDOUT, data::SIGINT_SERVER);
    int.signals = vec![SentSignal {
        signal: Signal::Int,
        at_ms: 5_000,
    }];
    int.spawned_at_ms = Some(1_800_000_027_000);
    let term = capture(
        "PC-10",
        "sigterm",
        data::SIGTERM_STDOUT,
        data::SIGTERM_SERVER,
    );
    let i = Inputs::new().with(run_of("PC-10", vec![int, term]));
    let v = pr_16_12(&run_of("PR-16-12", vec![]), &i.get());
    assert_eq!(v.status, Status::NeedsHuman);
    assert_eq!(
        v.summary,
        "sigint: cancelled sent (names call: true); sigterm: not interrupted"
    );
    let text = evidence_text(&v);
    assert!(
        text.contains("2050 ms after the call arrived, 50 ms after the signal, reason synthetic"),
        "{text}"
    );
    assert!(text.contains("sigterm signal: not sent"), "{text}");

    // Without a spawn time the two clocks cannot be related; only the call's age is recorded.
    let mut old = i.runs["PC-10"].clone();
    old.captures[0].spawned_at_ms = None;
    let i = Inputs::new().with(old);
    let text = evidence_text(&pr_16_12(&run_of("PR-16-12", vec![]), &i.get()));
    assert!(
        text.contains("2050 ms after the call arrived, reason"),
        "{text}"
    );
}

#[test]
fn pm_2_an_expired_login_is_no_clean_failure() {
    let i = Inputs::new();
    let of = |variant, status| {
        let mut c = pm2_capture(variant, status);
        c.stdout.clear();
        c.stderr = "OAuth token has expired. Please run /login\n".into();
        c.exit = Some(ExitInfo {
            code: Some(1),
            signal: None,
        });
        c
    };
    let run = run_of("PM-2", vec![of("wrong-token", 401), of("forbidden", 403)]);
    let v = pm_2(&run, &i.get());
    assert_eq!(v.status, Status::NeedsHuman);
    assert!(v.summary.contains("not decidable"), "{}", v.summary);
    assert!(evidence_text(&v).contains("login"), "{v:?}");
}

#[test]
fn pm_2_a_record_with_a_gap_says_so_in_its_summary() {
    let i = Inputs::new();
    let mut gap = pm2_capture("forbidden", 403);
    gap.incomplete = vec!["the server log is not in this capture".into()];
    let run = run_of("PM-2", vec![pm2_capture("wrong-token", 401), gap]);
    let v = pm_2(&run, &i.get());
    assert_eq!(v.status, Status::NeedsHuman);
    assert!(
        v.summary.starts_with("the record has a gap"),
        "{}",
        v.summary
    );
}

/// `count` more requests of the client, `every_ms` apart.
fn pm2_retries(count: u64, every_ms: i64) -> Capture {
    let mut c = pm2_capture("wrong-token", 401);
    let first = c.server_log[0].clone();
    for n in 0..count {
        let mut req = first.clone();
        req.seq = 200 + n;
        req.t_ms += every_ms * i64::try_from(n + 1).unwrap();
        c.server_log.push(req);
    }
    c
}

#[test]
fn pm_2_a_loop_is_one_that_goes_on_and_a_burst_is_counted() {
    let i = Inputs::new();
    let check = |c: Capture| {
        pm_2(
            &run_of("PM-2", vec![c, pm2_capture("forbidden", 403)]),
            &i.get(),
        )
    };
    let burst = check(pm2_retries(5, 10));
    assert_eq!(burst.status, Status::NeedsHuman, "{burst:?}");
    assert!(burst.summary.contains("not decidable"), "{}", burst.summary);
    let text = evidence_text(&burst);
    assert!(
        text.contains("wrong-token /mcp requests: 6 (statuses"),
        "{text}"
    );
    assert_eq!(check(pm2_retries(5, 2_500)).status, Status::Fail);
    // A client that never says `failed` has not stopped, however short the burst was.
    let mut pending = pm2_retries(5, 10);
    pending.stdout[0] = pending.stdout[0].replace("\"failed\"", "\"pending\"");
    assert_eq!(check(pending).status, Status::Fail);
}

/// The evaluator's answer to this `wrong-token` capture beside a clean `forbidden` one.
fn pm2_with(c: Capture) -> Verdict {
    let run = run_of("PM-2", vec![c, pm2_capture("forbidden", 403)]);
    pm_2(&run, &Inputs::new().get())
}

#[test]
fn pm_2_passes_only_if_the_watch_was_whole_and_the_cli_ended_well() {
    assert_eq!(
        pm2_with(pm2_capture("wrong-token", 401)).status,
        Status::Pass
    );
    let changes: [fn(&mut Capture); 6] = [
        |c| c.timings.watch_complete = Some(false),
        |c| c.timings.watch_complete = None,
        |c| c.timings.exit_before_stdin_close = Some(true),
        |c| {
            c.exit = Some(ExitInfo {
                code: Some(1),
                signal: None,
            })
        },
        |c| {
            c.exit = Some(ExitInfo {
                code: None,
                signal: Some(9),
            })
        },
        |c| c.exit = None,
    ];
    for (n, change) in changes.into_iter().enumerate() {
        let mut c = pm2_capture("wrong-token", 401);
        change(&mut c);
        assert_eq!(pm2_with(c).status, Status::NeedsHuman, "change {n}");
    }
}

#[test]
fn pm_2_a_loop_goes_on_in_one_phase() {
    // `before` requests a minute ahead of the prompt, the rest after it, `every_ms` apart.
    let with = |before: u64, after: u64, every_ms: i64, prompt: bool| {
        let mut c = pm2_capture("wrong-token", 401);
        let first = c.server_log[0].clone();
        c.spawned_at_ms = Some(first.t_ms - 1_000);
        c.timings.prompt_written_ms = prompt.then_some(61_000);
        let mut add = |start: i64, n: u64, seq: u64| {
            let mut req = first.clone();
            req.seq = seq + n;
            req.t_ms = first.t_ms + start + every_ms * i64::try_from(n).unwrap();
            c.server_log.push(req);
        };
        (1..before).for_each(|n| add(0, n, 200));
        (0..after).for_each(|n| add(60_500, n, 300));
        c
    };
    // Three tries in each phase, over a minute in all: many, and no loop.
    assert_eq!(pm2_with(with(3, 3, 10, true)).status, Status::NeedsHuman);
    let v = pm2_with(with(3, 3, 10, true));
    assert!(
        evidence_text(&v).contains("per phase: 3 over 20 ms, 3 over 20 ms"),
        "{}",
        evidence_text(&v)
    );
    // Bursts of six in a phase are none either.
    assert_eq!(pm2_with(with(6, 6, 10, true)).status, Status::NeedsHuman);
    // A loop in either phase.
    assert_eq!(pm2_with(with(6, 0, 2_000, true)).status, Status::Fail);
    assert_eq!(pm2_with(with(1, 6, 2_000, true)).status, Status::Fail);
    // Without a prompt the minute counts.
    assert_eq!(pm2_with(with(3, 3, 10, false)).status, Status::Fail);
    // A client that does not say `failed` has not stopped: also per phase.
    let pending = |mut c: Capture| {
        c.stdout[0] = c.stdout[0].replace("\"failed\"", "\"pending\"");
        c
    };
    assert_eq!(
        pm2_with(pending(with(3, 3, 10, true))).status,
        Status::NeedsHuman
    );
    assert_eq!(pm2_with(pending(with(1, 6, 10, true))).status, Status::Fail);
    // Two clocks that cannot be related: what went on is not known.
    let mut unrelated = with(6, 6, 2_000, true);
    unrelated.spawned_at_ms = None;
    assert_eq!(pm2_with(unrelated).status, Status::NeedsHuman);
    // A loop that the log proves is one also without an init.
    let mut no_init = with(1, 6, 2_000, true);
    no_init.stdout.remove(0);
    assert_eq!(pm2_with(no_init).status, Status::Fail);
}

#[test]
fn pm_2_counts_the_requests_of_the_client_under_test() {
    let i = Inputs::new();
    let with = |agent: Option<&str>| {
        let mut c = pm2_capture("wrong-token", 401);
        for e in &mut c.server_log {
            e.headers
                .insert("user-agent".into(), "claude-code/2".into());
        }
        for n in 0..8u64 {
            let mut req = c.server_log[0].clone();
            req.seq = 300 + n;
            req.t_ms += 2_000 * i64::try_from(n).unwrap();
            req.auth = Some(crate::probes::server::log::AuthSeen::Missing);
            req.headers.remove("user-agent");
            if let Some(agent) = agent {
                req.headers.insert("user-agent".into(), agent.into());
            }
            c.server_log.push(req);
        }
        pm_2(
            &run_of("PM-2", vec![c, pm2_capture("forbidden", 403)]),
            &i.get(),
        )
    };
    // The client itself, without its bearer.
    assert_eq!(with(Some("claude-code/2")).status, Status::Fail);
    for other in [None, Some("Mozilla/5.0")] {
        let v = with(other);
        assert_eq!(v.status, Status::NeedsHuman, "{other:?}");
        assert!(v.summary.contains("not decidable"), "{}", v.summary);
        assert!(
            evidence_text(&v).contains("8 request(s) with neither its bearer nor its user agent"),
            "{v:?}"
        );
    }
}

#[test]
fn pm_1_an_origin_of_another_program_is_not_the_clients() {
    let mut run = pc1_run();
    let mut scan = run.captures[0].server_log[0].clone();
    scan.seq = 80;
    scan.method = Some("GET".into());
    scan.path = Some("/".into());
    scan.auth = Some(crate::probes::server::log::AuthSeen::Missing);
    scan.headers
        .insert("origin".into(), "http://example.invalid".into());
    run.captures[0].server_log.push(scan);
    let i = Inputs::new().with(run);
    let v = pm_1(&run_of("PM-1", vec![]), &i.get());
    assert_eq!(v.status, Status::NeedsHuman, "{v:?}");
    assert!(
        evidence_text(&v).contains("http://example.invalid"),
        "{v:?}"
    );
}

#[test]
fn pr_16_06_names_the_steps_that_are_missing() {
    let mut c = capture(
        "PR-16-06",
        "main",
        data::SELF_TEST_RECORDS,
        data::SELF_TEST_SERVER,
    );
    c.stdout.remove(13);
    let v = pr_16_06(&run_of("PR-16-06", vec![c]), &Inputs::new().get());
    assert_eq!(v.status, Status::NeedsHuman, "{v:?}");
    assert!(v.summary.contains("sse-forced-modern"), "{}", v.summary);
}

#[test]
fn pr_16_07_a_failed_call_shows_no_view() {
    let failed = |id: &str, stdout: &str, server: &str| {
        let mut c = capture(id, "main", stdout, server);
        for line in &mut c.stdout {
            let mut v: Value = serde_json::from_str(line).unwrap_or(Value::Null);
            let blocks = v.pointer_mut("/message/content");
            for block in blocks.and_then(Value::as_array_mut).into_iter().flatten() {
                if block["type"] == "tool_result" {
                    block["is_error"] = json!(true);
                    block["content"] = json!(
                        "MCP error -32602: structuredContent does not match the output schema"
                    );
                }
            }
            if v["type"] == "result" {
                v["result"] = json!("The tool reported a structured output error.");
            }
            if !v.is_null() {
                *line = v.to_string();
            }
        }
        run_of(id, vec![c])
    };
    let pc1 = failed("PC-1", data::ECHO_STDOUT, data::ECHO_SERVER);
    let pc6 = failed("PC-6", data::TWO_ECHO_STDOUT, data::TWO_ECHO_SERVER);
    for i in [
        Inputs::new().with(pc1.clone()),
        Inputs::new().with(pc1).with(pc6),
    ] {
        let v = pr_16_07(&run_of("PR-16-07", vec![]), &i.get());
        assert!(v.summary.contains("not unambiguous"), "{}", v.summary);
    }
    // A word in an answer is no view either: only the payload is.
    let mut word = pc1_run();
    word.captures[0].stdout[3] =
        word.captures[0].stdout[3].replace("text-view: PC-1", "structured data");
    word.captures[0].stdout[8] =
        word.captures[0].stdout[8].replace("text-view: PC-1", "structured data");
    let i = Inputs::new().with(word);
    let v = pr_16_07(&run_of("PR-16-07", vec![]), &i.get());
    assert!(v.summary.contains("not unambiguous"), "{}", v.summary);
}

#[test]
fn pr_16_12_a_turn_that_was_not_interrupted_is_no_answer() {
    let of = |variant: &str| {
        let mut c = capture("PC-10", variant, "", "");
        c.exit = Some(ExitInfo {
            code: Some(1),
            signal: None,
        });
        c
    };
    let i = Inputs::new().with(run_of("PC-10", vec![of("sigint"), of("sigterm")]));
    let v = pr_16_12(&run_of("PR-16-12", vec![]), &i.get());
    assert_eq!(v.status, Status::NeedsHuman);
    assert_eq!(
        v.summary,
        "sigint: not interrupted; sigterm: not interrupted"
    );
    // The signal was sent, but no call was running.
    let mut idle = of("sigint");
    idle.signals = vec![SentSignal {
        signal: Signal::Int,
        at_ms: 5_000,
    }];
    let i = Inputs::new().with(run_of("PC-10", vec![idle]));
    let v = pr_16_12(&run_of("PR-16-12", vec![]), &i.get());
    assert!(
        v.summary.contains("sigint: not interrupted"),
        "{}",
        v.summary
    );
}

/// The record of a real server whose client closed the stream after 3 s, with and without a notification.
#[test]
fn pr_16_04_a_client_that_closes_the_stream_gave_up() {
    let i = Inputs::new();
    let mut c = sse_capture(true, false);
    c.server_log[3].t_ms = c.server_log[2].t_ms + 3_014;
    c.server_log[3].body = json!([{"jsonrpc": "2.0", "id": 2, "result": {
        "content": [{"type": "text", "text": "cancelled after 0 s"}], "isError": true}}]);
    let mut v: Value = serde_json::from_str(&c.stdout[2]).unwrap();
    v["message"]["content"][0]["is_error"] = json!(true);
    c.stdout[2] = v.to_string();
    let check = |c: &Capture| pr_16_04(&run_of("PR-16-04", vec![c.clone()]), &i.get());
    let verdict = check(&c);
    assert_eq!(verdict.status, Status::Fail, "{verdict:?}");
    let mut cancelled = c.clone();
    let mut cancel = cancelled.server_log[2].clone();
    cancel.seq = 4;
    cancel.t_ms = cancelled.server_log[3].t_ms - 1;
    cancel.body =
        json!({"jsonrpc": "2.0", "method": "notifications/cancelled", "params": {"requestId": 2}});
    cancelled.server_log.insert(3, cancel);
    assert_eq!(check(&cancelled).status, Status::Fail);
    // The runner stopped the CLI, so the stream closed because of that.
    c.signals = vec![SentSignal {
        signal: Signal::Term,
        at_ms: 3_000,
    }];
    assert_eq!(check(&c).status, Status::NeedsHuman);
}
