//! Tests of the group M evaluators and the request-log helpers over the synthetic artifacts of
//! `xtask/testdata/probes-checks/` (none of it is real vendor output).

use serde_json::json;

use super::*;
use crate::probes::checks::testkit::{Inputs, capture, data, evidence_text, log, run_of};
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
fn pm_1_needs_human_until_every_client_exists_and_fails_on_origin() {
    let i = Inputs::new().with(pc1_run());
    let v = pm_1(&run_of("PM-1", vec![]), &i.get());
    assert_eq!(v.status, Status::NeedsHuman);
    assert!(
        v.summary.contains("no codex capture (PX-1)"),
        "{}",
        v.summary
    );
    assert!(v.summary.contains("no agy capture (PA-3)"), "{}", v.summary);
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

    let codex = {
        let mut r = pc1_run();
        r.probe = "PX-1".into();
        r
    };
    let agy = {
        let mut r = pc1_run();
        r.probe = "PA-3".into();
        r
    };
    let i = Inputs::new().with(pc1_run()).with(codex).with(agy);
    assert_eq!(pm_1(&run_of("PM-1", vec![]), &i.get()).status, Status::Pass);
}

fn pm2_capture(variant: &str, status: u16) -> Capture {
    let mut c = capture(
        "PM-2",
        variant,
        data::UNAUTHORIZED_STDOUT,
        data::UNAUTHORIZED_SERVER,
    );
    c.timings.prompt_written_ms = None;
    c.timings.result_ms = None;
    c.exit = Some(ExitInfo {
        code: None,
        signal: Some(15),
    });
    c.server_log[1].status = Some(status);
    c
}

#[test]
fn pm_2_records_a_clean_failure_but_waits_for_the_other_clients() {
    let i = Inputs::new();
    let run = run_of(
        "PM-2",
        vec![
            pm2_capture("wrong-token", 401),
            pm2_capture("forbidden", 403),
        ],
    );
    let v = pm_2(&run, &i.get());
    assert_eq!(v.status, Status::NeedsHuman, "{v:?}");
    assert!(
        v.summary.contains("claude fails cleanly") && v.summary.contains("no codex or agy capture"),
        "{}",
        v.summary
    );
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

    let mut prompted = pm2_capture("forbidden", 403);
    prompted.timings.prompt_written_ms = Some(10);
    let run = run_of("PM-2", vec![pm2_capture("wrong-token", 401), prompted]);
    assert_eq!(pm_2(&run, &i.get()).status, Status::NeedsHuman);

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
    // Startup that ended by itself is a clean end; one the runner stopped is not.
    let mut ended = pm2_capture("forbidden", 403);
    ended.stdout.clear();
    ended.exit = Some(ExitInfo {
        code: Some(1),
        signal: None,
    });
    let clean = run_of("PM-2", vec![pm2_capture("wrong-token", 401), ended.clone()]);
    assert!(pm_2(&clean, &i.get()).summary.contains("fails cleanly"));
    ended.signals = vec![SentSignal {
        signal: Signal::Term,
        at_ms: 60_000,
    }];
    let stopped = run_of("PM-2", vec![pm2_capture("wrong-token", 401), ended]);
    assert!(pm_2(&stopped, &i.get()).summary.contains("not decidable"));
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
        "the question is about every client: {v:?}"
    );
    assert!(
        v.summary.contains("the text view; no codex or agy capture"),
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

#[test]
fn pr_16_08_is_always_a_recording() {
    let i = Inputs::new().with(pc1_run());
    let v = pr_16_08(&run_of("PR-16-08", vec![]), &i.get());
    assert_eq!(v.status, Status::NeedsHuman);
    assert!(v.summary.contains("all four probe tools"), "{}", v.summary);
    let text = evidence_text(&v);
    for keyword in [
        "additionalProperties",
        "pattern",
        "maxLength",
        "minimum",
        "maximum",
    ] {
        assert!(text.contains(keyword), "{keyword}: {text}");
    }
    let mut missing = pc1_run();
    missing.captures[0].stdout[0] =
        missing.captures[0].stdout[0].replace(r#""mcp__daromadar__probe_effect","#, "");
    let i = Inputs::new().with(missing);
    let v = pr_16_08(&run_of("PR-16-08", vec![]), &i.get());
    assert!(
        v.summary.contains("does not list probe_effect"),
        "{}",
        v.summary
    );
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
        "sigint: cancelled sent (names call: true); sigterm: no notifications/cancelled"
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
