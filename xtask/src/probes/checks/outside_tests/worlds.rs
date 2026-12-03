//! The runs of the table: synthetic captures whose verdict is known, and the right facts with the wrong
//! parameters.

use std::collections::BTreeMap;
use std::path::PathBuf;

use serde_json::{Value, json};

use super::{Case, Kind, World};
use crate::probes::checks::Status;
use crate::probes::checks::testkit::{
    TURN_DIR, capture, data, initialize_turn, run_of, schema_turn,
};
use crate::probes::run::capture::{Capture, ProbeRun, SentSignal, Timings};
use crate::probes::run::spawn::{ExitInfo, Signal};
use crate::probes::server::log::{AuthSeen, Direction, LogEntry, SseMechanism};
use crate::probes::server::tools::probe_big_text;

pub(super) fn code(code: i32) -> Option<ExitInfo> {
    Some(ExitInfo {
        code: Some(code),
        signal: None,
    })
}

pub(super) fn killed(signal: i32) -> Option<ExitInfo> {
    Some(ExitInfo {
        code: None,
        signal: Some(signal),
    })
}

pub(super) fn sent(signal: Signal, at_ms: u64) -> SentSignal {
    SentSignal { signal, at_ms }
}

/// Stdout line `index` (0-based) after `f`.
fn edit(c: &mut Capture, index: usize, f: impl FnOnce(&mut Value)) {
    let mut value: Value = serde_json::from_str(&c.stdout[index]).unwrap();
    f(&mut value);
    c.stdout[index] = value.to_string();
}

fn edit_last(c: &mut Capture, f: impl FnOnce(&mut Value)) {
    let last = c.stdout.len() - 1;
    edit(c, last, f);
}

impl Capture {
    /// The capture after `f`.
    fn but(mut self, f: impl FnOnce(&mut Self)) -> Self {
        f(&mut self);
        self
    }

    /// The capture with its first stdout line (`system/init`) after `f`.
    fn but_init(self, f: impl FnOnce(&mut Value)) -> Self {
        self.but(|c| edit(c, 0, f))
    }

    /// The capture with its last stdout line (the result) after `f`.
    fn but_last(self, f: impl FnOnce(&mut Value)) -> Self {
        self.but(|c| edit_last(c, f))
    }

    fn without(self, flag: &str) -> Self {
        self.but(|c| c.argv.retain(|word| word != flag))
    }
}

/// A CLI that rejected its command line, or failed at startup in another way.
fn rejected(probe: &str, variant: &str, stderr: &str) -> Capture {
    capture(probe, variant, "", "").but(|c| {
        c.stderr = format!("{stderr}\n");
        c.exit = code(1);
        c.timings = Timings::default();
    })
}

fn unknown(probe: &str, option: &str) -> Capture {
    rejected(probe, "main", &format!("error: unknown option '{option}'"))
}

fn echo(probe: &str, variant: &str) -> Capture {
    capture(probe, variant, data::ECHO_STDOUT, data::ECHO_SERVER)
}

/// PC-1's capture. (The runner always reports two slots as skipped; a complete set stands for the silence
/// that would pass.)
fn pc1() -> Capture {
    echo("PC-1", "main").but(|c| c.canaries.planted = vec!["profile/claude-md".into()])
}

fn pc4() -> Capture {
    pc1()
        .but(|c| c.probe = "PC-4".into())
        .but_last(|v| v["result"] = json!("NONE"))
}

fn leaked(c: Capture) -> Capture {
    c.but(|c| c.canaries.witnesses = vec![PathBuf::from("/DATA/witness/P-HK")])
}

fn pc6() -> Capture {
    capture("PC-6", "main", data::TWO_ECHO_STDOUT, data::TWO_ECHO_SERVER)
}

fn resume(probe: &str) -> Capture {
    capture(probe, "main", data::RESUME_STDOUT, "")
}

/// A capture whose result has these counts.
fn usage(c: Capture, input: u64, cache_read: u64, cache_creation: u64) -> Capture {
    c.but_last(|v| {
        v["modelUsage"]["synthetic-model"] = json!({"inputTokens": input, "outputTokens": 20,
            "cacheReadInputTokens": cache_read, "cacheCreationInputTokens": cache_creation});
    })
}

/// PC-7 with the counts of the resumed turn alone.
fn alone() -> Capture {
    usage(resume("PC-7"), 8, 5000, 50)
}

/// A completed call of `probe_sleep` with `seconds`.
fn sleep(probe: &str, seconds: i64) -> Capture {
    capture(probe, "main", data::SLEEP_STDOUT, data::SLEEP_SERVER).but(|c| {
        edit(c, 1, |v| {
            v["message"]["content"][0]["input"]["seconds"] = json!(seconds)
        });
        c.server_log[2].body["params"]["arguments"]["seconds"] = json!(seconds);
        c.server_log[3].t_ms = c.server_log[2].t_ms + seconds * 1000 + 10;
    })
}

/// PR-16-04's call, answered over a stream.
fn sse(seconds: i64) -> Capture {
    sleep("PR-16-04", seconds).but(|c| {
        let answer = &mut c.server_log[3];
        answer.stream = true;
        answer.sse = Some(SseMechanism::ServiceMode);
        answer.head_ms = Some(3);
        answer.body = json!([answer.body.clone()]);
    })
}

/// The client cancelled the call before the server answered.
fn cancelled(c: Capture) -> Capture {
    c.but(|c| {
        let mut cancel = c.server_log[2].clone();
        cancel.seq = 50;
        cancel.t_ms += 1;
        cancel.body = json!({"jsonrpc": "2.0", "method": "notifications/cancelled", "params": {"requestId": 2}});
        c.server_log.insert(3, cancel);
    })
}

/// The model was handed an error, although the server answered without one.
fn tool_error(c: Capture) -> Capture {
    c.but(|c| {
        edit(c, 2, |v| {
            v["message"]["content"][0]["is_error"] = json!(true)
        })
    })
}

/// The server ended the call with an error of its own, and the model was handed it.
fn server_error(c: Capture, status: u16, body: Value) -> Capture {
    tool_error(c).but(|c| {
        let answer = &mut c.server_log[3];
        answer.status = Some(status);
        answer.body = body;
    })
}

/// A JSON-RPC error as the answer to the call.
fn rpc_error(code: i64) -> Value {
    json!({"jsonrpc": "2.0", "id": 2, "error": {"code": code, "message": "synthetic"}})
}

/// The server had answered; the client cancelled in the same millisecond, afterwards.
fn cancelled_too_late(c: Capture) -> Capture {
    c.but(|c| {
        let mut cancel = c.server_log[2].clone();
        cancel.seq = 50;
        cancel.t_ms = c.server_log[3].t_ms;
        cancel.body = json!({"jsonrpc": "2.0", "method": "notifications/cancelled", "params": {"requestId": 2}});
        c.server_log.push(cancel);
    })
}

/// The client dropped the stream: the handler's token fired, and the log holds the answer that went nowhere
/// (the shape a real server logs).
fn stream_closed(c: Capture) -> Capture {
    tool_error(c).but(|c| {
        let called_at = c.server_log[2].t_ms;
        let answer = &mut c.server_log[3];
        answer.t_ms = called_at + 3_014;
        answer.body = json!([{"jsonrpc": "2.0", "id": 2, "result": {
            "content": [{"type": "text", "text": "cancelled after 0 s"}], "isError": true}}]);
    })
}

/// PC-9: a call of `chars`, what the model was handed and what it replied.
fn big(chars: usize, handed: &str, reply: &str) -> Capture {
    let stdout = [
        json!({"type": "system", "subtype": "init", "tools": [], "mcp_servers": []}),
        json!({"type": "assistant", "message": {"id": "msg_synthetic_91", "content": [
            {"type": "tool_use", "id": "toolu_synthetic_91", "name": "mcp__daromadar__probe_big", "input": {"chars": chars}}]}}),
        json!({"type": "user", "message": {"content": [
            {"type": "tool_result", "tool_use_id": "toolu_synthetic_91", "content": handed}]}}),
        json!({"type": "result", "subtype": "success", "is_error": false, "result": reply}),
    ]
    .map(|v| v.to_string())
    .join("\n");
    capture("PC-9", "main", &stdout, data::ECHO_SERVER).but(|c| {
        for e in &mut c.server_log {
            if e.body.pointer("/params/name").is_some() {
                e.body["params"] = json!({"name": "probe_big", "arguments": {"chars": chars}});
            }
        }
    })
}

/// The answer PC-9 hopes for.
fn intact() -> Capture {
    big(49_000, &probe_big_text(49_000), "Z0049000")
}

/// What a client hands the model instead of a result of `chars`.
fn spilled(chars: usize) -> Capture {
    big(chars, "synthetic notice: output saved to a file", "?")
}

fn sigint() -> Capture {
    capture("PC-10", "sigint", data::SIGINT_STDOUT, data::SIGINT_SERVER).but(|c| {
        c.signals = vec![sent(Signal::Int, 5_000)];
        c.spawned_at_ms = Some(1_800_000_027_000);
        c.timings.result_ms = Some(5_200);
        c.exit = code(130);
    })
}

fn sigterm() -> Capture {
    let c = capture(
        "PC-10",
        "sigterm",
        data::SIGTERM_STDOUT,
        data::SIGTERM_SERVER,
    );
    c.but(|c| {
        c.signals = vec![sent(Signal::Term, 5_000)];
        c.spawned_at_ms = Some(1_800_000_037_000);
        no_result(c);
        c.timings.exit_before_stdin_close = Some(true);
        c.exit = code(143);
    })
}

/// The runner's timings of a run without a result.
pub(super) fn no_result(c: &mut Capture) {
    c.timings.result_ms = None;
    c.timings.result_before_stdin_close = None;
}

/// The CLI ended before a result, and not because of the signal the runner sent.
fn ended(c: Capture, exit: Option<ExitInfo>, stderr: &str) -> Capture {
    c.but(|c| {
        c.stdout.retain(|l| !l.contains(r#""type":"result""#));
        no_result(c);
        c.timings.exit_before_stdin_close = Some(true);
        c.exit = exit;
        c.stderr = stderr.to_owned();
    })
}

/// The result of a turn in which the model only reports that its tool failed.
fn tool_failed(v: &mut Value) {
    v["subtype"] = json!("success");
    v["is_error"] = json!(false);
    v["result"] = json!("The tool failed.");
}

/// A capture in which the signal did nothing for the whole wait.
fn ignored(c: Capture) -> Capture {
    c.but(|c| {
        c.stdout.retain(|l| !l.contains(r#""type":"result""#));
        no_result(c);
        c.timed_out = true;
        c.signals.push(sent(Signal::Term, 46_000));
        c.timings.exit_before_stdin_close = Some(false);
    })
}

fn auth_status(stdout: &str) -> Capture {
    capture("PC-11", "main", stdout, "")
}

/// An init-only run: the runner stopped the CLI after `system/init`.
fn init_only(c: Capture) -> Capture {
    c.but(|c| {
        c.stdout.truncate(1);
        c.signals = vec![sent(Signal::Term, 1_050)];
        c.exit = killed(15);
        c.timings.prompt_written_ms = None;
        no_result(c);
    })
}

fn pc14() -> Capture {
    capture("PC-14", "main", data::JSON_SCHEMA_STDOUT, "")
}

/// A capture whose `system/init` lists a tool that no daromadar server has.
fn with_a_tool(c: Capture) -> Capture {
    c.but_init(|v| v["tools"] = json!(["WebFetch"]))
}

fn pm2(variant: &str, status: u16) -> Capture {
    let c = capture(
        "PM-2",
        variant,
        data::UNAUTHORIZED_STDOUT,
        data::UNAUTHORIZED_SERVER,
    );
    c.but(|c| {
        c.stdout.push(
            json!({"type": "result", "subtype": "success", "is_error": false, "result": "OK"})
                .to_string(),
        );
        c.server_log[1].status = Some(status);
        c.timings.watch_complete = Some(true);
    })
}

fn connected(c: Capture) -> Capture {
    c.but_init(|v| v["mcp_servers"] = json!([{"name": "daromadar", "status": "connected"}]))
}

fn retrying(c: Capture) -> Capture {
    c.but(|c| {
        let first = c.server_log[0].clone();
        let again = |n: u64| LogEntry {
            seq: 200 + n,
            t_ms: first.t_ms + 2_000 * i64::try_from(n + 1).unwrap(),
            ..first.clone()
        };
        c.server_log.extend((0..6).map(again));
    })
}

/// PR-16-01b: the client sent `version` and went on.
fn v1(version: &str) -> Capture {
    init_only(echo("PR-16-01b", "main"))
        .but(|c| c.server_log[0].body["params"]["protocolVersion"] = json!(version))
}

/// The client sent nothing after the answer to `initialize`, and init shows the server `failed`.
fn gave_up() -> Capture {
    v1("2025-03-26")
        .but(|c| c.server_log.truncate(2))
        .but_init(|v| v["mcp_servers"][0]["status"] = json!("failed"))
}

/// The same, without an init: the CLI ended by itself.
fn gave_up_and_exited() -> Capture {
    gave_up().but(|c| {
        c.stdout.clear();
        c.signals.clear();
        c.exit = code(0);
    })
}

fn exchanges() -> Capture {
    let c = capture(
        "PR-16-06",
        "main",
        data::SELF_TEST_RECORDS,
        data::SELF_TEST_SERVER,
    );
    c.but(|c| c.exit = None)
}

fn binary() -> Capture {
    capture("P-CL-12", "main", data::BINARY_RECORDS, "")
}

fn processes() -> Capture {
    capture("P-SYS-01", "main", data::PROCESS_RECORDS, "")
}

fn processes_linux() -> Capture {
    capture("P-SYS-01", "main", data::PROCESS_RECORDS_LINUX, "")
}

/// PC-1's capture whose `system/init` shows that the client has no connection to the probe server.
fn not_connected(c: Capture) -> Capture {
    c.but_init(|v| {
        v["mcp_servers"][0]["status"] = json!("failed");
        v["tools"] = json!(["EndConversation"]);
    })
}

/// The runner's clock and the server's clock are one: the CLI was started half a second before its first
/// request.
fn one_clock(c: Capture) -> Capture {
    c.but(|c| c.spawned_at_ms = c.server_log.first().map(|e| e.t_ms - 500))
}

/// The capture of another version of the CLI, as `--version` and `system/init` say it.
fn of_version(c: Capture, version: &str) -> Capture {
    c.but(|c| {
        c.cli_version = format!("{version} (Claude Code)");
        if c.stdout
            .first()
            .is_some_and(|l| l.contains(r#""subtype":"init""#))
        {
            edit(c, 0, |v| v["claude_code_version"] = json!(version));
        }
    })
}

/// The call was answered `after_ms` after it arrived, with an HTTP error status or a JSON-RPC error.
fn answered_with_an_error(c: Capture, after_ms: i64, status: u16, body: Value) -> Capture {
    c.but(|c| {
        let mut answer = log_answer(&c.server_log[0]);
        answer.t_ms = c.server_log[0].t_ms + after_ms;
        answer.status = Some(status);
        answer.body = body;
        c.server_log.retain(|e| e.request_seq != Some(0));
        c.server_log.insert(1, answer);
    })
}

/// An answer to `request`.
fn log_answer(request: &LogEntry) -> LogEntry {
    LogEntry {
        dir: Direction::S2c,
        seq: 70,
        request_seq: Some(request.seq),
        method: None,
        path: None,
        auth: None,
        status: Some(200),
        body: Value::Null,
        ..request.clone()
    }
}

/// A request of some other program on this machine.
fn foreign(c: &Capture, method: &str, path: &str) -> LogEntry {
    let mut request = c.server_log[0].clone();
    request.seq = 80;
    request.method = Some(method.to_owned());
    request.path = Some(path.to_owned());
    request.auth = Some(AuthSeen::Missing);
    request.headers = BTreeMap::new();
    request.body = Value::Null;
    request
}

fn other_client(id: &str) -> ProbeRun {
    run_of(id, vec![echo(id, "main")])
}

/// A derived probe that reads PC-1's capture.
fn over_pc1(id: &str, c: Capture) -> World {
    World::of(id, vec![]).with(run_of("PC-1", vec![c]))
}

fn after_pc6(c: Capture, base: Capture) -> World {
    World::from(c).with(run_of("PC-6", vec![base]))
}

/// The log ends before the first `tools/call`.
fn no_call(c: Capture) -> Capture {
    c.but(|c| c.server_log.truncate(8))
}

fn no_request(c: Capture) -> Capture {
    c.but(|c| c.server_log.clear())
}

/// Group C: every evaluator with a run that it answers as the spec assumes, and one per way to contradict it.
pub(super) fn group_c() -> Vec<Case> {
    use Kind::{Command, Records, Stream};
    use Status::{NeedsHuman, Pass};
    let right = |id, status, world: World| Case::right(id, Stream, status, world);
    let fails = |id, name, world: World| Case::fails(id, name, Stream, &[0], world);
    vec![
        right("PC-1", Pass, pc1().into()),
        fails("PC-1", "a tool", with_a_tool(pc1()).into()),
        fails("PC-1", "leak", leaked(pc1()).into()),
        fails("PC-1", "option", unknown("PC-1", "--settings").into()),
        fails(
            "PC-1",
            "not connected, though the server answered",
            one_clock(not_connected(pc1())).into(),
        ),
        right("PC-2", Pass, echo("PC-2", "no-initialize").into()),
        Case::fails(
            "PC-2",
            "initialize required",
            Stream,
            &[0, 1],
            World::from([
                rejected("PC-2", "no-initialize", "error: initialize_not_first"),
                echo("PC-2", "initialize-first"),
            ]),
        ),
        right(
            "PC-3",
            NeedsHuman,
            echo("PC-3", "main")
                .but_init(|v| v["mcp_servers"] = json!([]))
                .into(),
        ),
        fails("PC-3", "connected", echo("PC-3", "main").into()),
        right("PC-4", Pass, pc4().into()),
        fails("PC-4", "leak", leaked(pc4()).into()),
        right("PC-5", NeedsHuman, over_pc1("PC-5", pc1())),
        right("PC-6", Pass, pc6().into()),
        fails(
            "PC-6",
            "no modelUsage",
            pc6().but_last(|v| v["modelUsage"] = Value::Null).into(),
        ),
        fails(
            "PC-6",
            "malformed modelUsage",
            pc6()
                .but_last(|v| v["modelUsage"] = json!({"m": {"inputTokens": "12"}}))
                .into(),
        ),
        right("PC-7", Pass, after_pc6(resume("PC-7"), pc6())),
        Case::fails(
            "PC-7",
            "decreased",
            Stream,
            &[0, 1],
            after_pc6(alone(), pc6()),
        ),
        Case::fails(
            "PC-7",
            "this turn alone",
            Stream,
            &[0, 1],
            after_pc6(alone(), usage(pc6(), 4, 100, 10)),
        ),
        right("PC-8", NeedsHuman, sleep("PC-8", 25).into()),
        right("PC-8", Pass, sleep("PC-8", 75).into()),
        fails("PC-8", "cancelled", cancelled(sleep("PC-8", 25)).into()),
        fails("PC-8", "tool error", tool_error(sleep("PC-8", 25)).into()),
        fails(
            "PC-8",
            "closed the stream",
            stream_closed(sleep("PC-8", 25)).into(),
        ),
        right("PC-9", Pass, intact().into()),
        fails("PC-9", "spilled", spilled(49_000).into()),
        fails("PC-9", "tool error", tool_error(spilled(49_000)).into()),
        right("PC-10", Pass, World::from([sigint(), sigterm()])),
        fails(
            "PC-10",
            "no result after SIGINT",
            World::from([
                sigint().but(|c| {
                    c.stdout.pop();
                    no_result(c);
                    c.timings.exit_before_stdin_close = Some(true);
                }),
                sigterm(),
            ]),
        ),
        fails(
            "PC-10",
            "SIGINT ignored",
            World::from([ignored(sigint()), sigterm()]),
        ),
        Case::fails(
            "PC-10",
            "SIGTERM ignored",
            Stream,
            &[1],
            World::from([sigint(), ignored(sigterm())]),
        ),
        Case::fails(
            "PC-10",
            "exit 0 after SIGTERM",
            Stream,
            &[1],
            World::from([sigint(), sigterm().but(|c| c.exit = code(0))]),
        ),
        Case::right(
            "PC-11",
            Command,
            Pass,
            auth_status(data::AUTH_STATUS).into(),
        ),
        Case::fails(
            "PC-11",
            "no method",
            Command,
            &[0],
            auth_status(r#"{"loginExpiresAt": 1}"#).into(),
        ),
        Case::fails(
            "PC-11",
            "no expiry",
            Command,
            &[0],
            auth_status(r#"{"loggedIn":true,"authMethod":"x"}"#).into(),
        ),
        Case::fails(
            "PC-11",
            "text",
            Command,
            &[0],
            auth_status("Logged in.").into(),
        ),
        right("PC-12", Pass, echo("PC-12", "main").into()),
        fails("PC-12", "option", unknown("PC-12", "--no-chrome").into()),
        fails(
            "PC-12",
            "option after init",
            echo("PC-12", "main")
                .but(|c| {
                    c.stdout.truncate(1);
                    no_result(c);
                    c.exit = code(1);
                    c.stderr = "error: option '--no-chrome' is invalid with --restricted\n".into();
                })
                .into(),
        ),
        right("PC-13", NeedsHuman, echo("PC-13", "main").into()),
        fails("PC-13", "option", unknown("PC-13", "--effort").into()),
        right("PC-14", Pass, pc14().into()),
        fails("PC-14", "option", unknown("PC-14", "--json-schema").into()),
        fails("PC-14", "a tool", with_a_tool(pc14()).into()),
        right("P-CL-07", NeedsHuman, over_pc1("P-CL-07", pc1())),
        right("P-CL-10", Pass, after_pc6(resume("P-CL-10"), pc6())),
        Case::fails(
            "P-CL-10",
            "not found at startup",
            Stream,
            &[0, 1],
            after_pc6(rejected("P-CL-10", "main", "No conversation found"), pc6()),
        ),
        Case::fails(
            "P-CL-10",
            "not found in the result",
            Stream,
            &[0, 1],
            after_pc6(not_found_result(), pc6()),
        ),
        Case::right("P-CL-12", Records, NeedsHuman, binary().into()),
        Case::fails(
            "P-CL-12",
            "changed",
            Records,
            &[0],
            binary().but_last(|v| v["sha256"] = json!("7a1b")).into(),
        ),
        right("P-CL-13", Pass, over_pc1("P-CL-13", pc1())),
        fails(
            "P-CL-13",
            "late",
            over_pc1("P-CL-13", pc1().but(|c| c.timings.exited_ms = Some(30_000))),
        ),
        fails(
            "P-CL-13",
            "signalled",
            over_pc1(
                "P-CL-13",
                pc1().but(|c| c.signals = vec![sent(Signal::Term, 19_100)]),
            ),
        ),
        right(
            "P-CL-19",
            NeedsHuman,
            World::from([failed_start("missing-session"), failed_start("logged-out")]),
        ),
        right("P-CL-20", NeedsHuman, initialize_turn().into()),
        Case::right("P-SYS-01", Records, NeedsHuman, processes().into()),
        Case::fails(
            "P-SYS-01",
            "command failed",
            Records,
            &[0],
            processes()
                .but(|c| edit(c, 2, |v| v["exit"]["code"] = json!(1)))
                .into(),
        ),
    ]
}

/// P-CL-19: an error result before any init.
fn failed_start(variant: &str) -> Capture {
    let line = json!({"type": "result", "subtype": "error_during_execution", "is_error": true,
        "errors": ["synthetic"]});
    capture("P-CL-19", variant, &line.to_string(), "").but(|c| c.exit = code(1))
}

/// P-CL-10: the resumed turn ends in an error result that names the session.
fn not_found_result() -> Capture {
    resume("P-CL-10").but_last(|v| {
        v["is_error"] = json!(true);
        v["result"] = json!("Session 0000 not found");
    })
}

/// The same for group M.
pub(super) fn group_m() -> Vec<Case> {
    use Kind::{Records, Stream};
    use Status::{NeedsHuman, Pass};
    let right = |id, status, world: World| Case::right(id, Stream, status, world);
    let fails = |id, name, world: World| Case::fails(id, name, Stream, &[0], world);
    let origin = pc1().but(|c| {
        let headers = &mut c.server_log[0].headers;
        headers.insert("origin".into(), "http://127.0.0.1:3000".into());
    });
    let pm2_pair = |a: Capture, b: Capture| World::from([a, b]);
    let mut out = vec![
        right("PM-1", Pass, over_pc1("PM-1", pc1())),
        fails("PM-1", "Origin", over_pc1("PM-1", origin)),
        right(
            "PM-2",
            Pass,
            pm2_pair(pm2("wrong-token", 401), pm2("forbidden", 403)),
        ),
        fails(
            "PM-2",
            "connected",
            pm2_pair(connected(pm2("wrong-token", 401)), pm2("forbidden", 403)),
        ),
        fails(
            "PM-2",
            "loop",
            pm2_pair(retrying(pm2("wrong-token", 401)), pm2("forbidden", 403)),
        ),
        right("PR-16-01", NeedsHuman, over_pc1("PR-16-01", pc1())),
        fails(
            "PR-16-01",
            "no request",
            over_pc1("PR-16-01", no_request(pc1())),
        ),
        fails(
            "PR-16-01",
            "no tools/call",
            over_pc1("PR-16-01", no_call(pc1())),
        ),
        right("PR-16-01b", Pass, v1("2025-06-18").into()),
        fails("PR-16-01b", "gave up", gave_up().into()),
        fails(
            "PR-16-01b",
            "gave up and exited",
            gave_up_and_exited().into(),
        ),
        right("PR-16-04", NeedsHuman, sse(90).into()),
        fails("PR-16-04", "cancelled", cancelled(sse(90)).into()),
        fails("PR-16-04", "tool error", tool_error(sse(90)).into()),
        fails(
            "PR-16-04",
            "closed the stream",
            stream_closed(sse(90)).into(),
        ),
        Case::right("PR-16-06", Records, Pass, exchanges().into()),
        Case::fails(
            "PR-16-06",
            "deviates",
            Records,
            &[0],
            exchanges()
                .but(|c| c.stdout[7] = c.stdout[7].replace("-32020", "-32600"))
                .into(),
        ),
        Case::fails(
            "PR-16-06",
            "another resultType",
            Records,
            &[0],
            exchanges()
                .but(|c| {
                    edit(c, 13, |v| {
                        v["body"][0]["result"]["resultType"] = json!("partial")
                    });
                })
                .into(),
        ),
        right(
            "PR-16-07",
            NeedsHuman,
            over_pc1("PR-16-07", pc1()).with(run_of("PC-6", vec![pc6()])),
        ),
        right("PR-16-08", Pass, schema_turn().into()),
        fails(
            "PR-16-08",
            "a tool missing from init",
            schema_turn()
                .but(|c| {
                    c.stdout[0] =
                        c.stdout[0].replace(r#""mcp__daromadar__probe_schema_artifact_read","#, "");
                })
                .into(),
        ),
        fails(
            "PR-16-08",
            "an error names a schema",
            schema_refused().into(),
        ),
        right("PR-16-11", NeedsHuman, over_pc1("PR-16-11", pc1())),
        right(
            "PR-16-12",
            NeedsHuman,
            World::of("PR-16-12", vec![]).with(run_of("PC-10", vec![sigint(), sigterm()])),
        ),
    ];
    for (id, from) in [
        ("PR-16-02", "PX-3"),
        ("PR-16-03", "PA-3"),
        ("PR-16-09", "PX-3"),
    ] {
        let world = World::of(id, vec![]).with(other_client(from));
        out.push(right(id, NeedsHuman, world));
    }
    out
}

/// PR-16-08: the API refused the request for a schema it holds, before any call.
fn schema_refused() -> Capture {
    schema_turn().but(|c| {
        c.server_log.truncate(8);
        c.stdout.truncate(1);
        c.stdout.push(
            json!({"type": "result", "subtype": "success", "is_error": true, "api_error_status": 400,
                "result": "API Error: 400 tools.20.custom.input_schema: JSON schema is invalid"})
            .to_string(),
        );
        c.exit = code(1);
    })
}

/// Two entries of the log from `from` on, again and with new numbers.
fn call_again(c: &mut Capture, from: usize) {
    let mut again: Vec<LogEntry> = c.server_log[from..from + 2].to_vec();
    again[0].seq = 90;
    again[1].seq = 91;
    again[1].request_seq = Some(90);
    c.server_log.extend(again);
}

/// A `tool_use` that the CLI refused itself, so that it never reached the server, before the one that did.
fn refused_first(c: Capture, tool: &str) -> Capture {
    let lines = [
        json!({"type": "assistant", "message": {"id": "msg_r", "content": [
            {"type": "tool_use", "id": "toolu_r", "name": format!("mcp__daromadar__{tool}"),
             "input": {"seconds": 25, "chars": 49_000}}]}}),
        json!({"type": "user", "message": {"content": [
            {"type": "tool_result", "tool_use_id": "toolu_r", "is_error": true, "content": "refused"}]}}),
    ];
    c.but(|c| {
        for (i, line) in lines.iter().enumerate() {
            c.stdout.insert(1 + i, line.to_string());
        }
    })
}

pub(super) type Wrong = (&'static str, &'static str, World);

/// (f) for the probes of one turn.
pub(super) fn wrong_parameters_of_turns() -> Vec<Wrong> {
    let mut out: Vec<Wrong> = vec![
        (
            "PC-1",
            "the tool was called twice",
            pc1().but(|c| call_again(c, 8)).into(),
        ),
        (
            "PC-1",
            "another version of the CLI",
            pc1()
                .but_init(|v| v["claude_code_version"] = json!("2.1.333"))
                .into(),
        ),
        (
            "PC-2",
            "the rerun did not complete either",
            World::from([
                rejected("PC-2", "no-initialize", "error: initialize_not_first"),
                echo("PC-2", "initialize-first").but(|c| c.stdout.truncate(1)),
            ]),
        ),
        (
            "PC-3",
            "without --safe-mode",
            echo("PC-3", "main").without("--safe-mode").into(),
        ),
        ("PC-4", "no tool call", no_request(pc4()).into()),
        (
            "PC-4",
            "a reply to another question",
            pc4().but_last(|v| v["result"] = json!("OK")).into(),
        ),
        ("PC-8", "5 s", sleep("PC-8", 5).into()),
        ("PC-8", "5 s, cancelled", cancelled(sleep("PC-8", 5)).into()),
        ("PC-8", "20 s, error", tool_error(sleep("PC-8", 20)).into()),
        (
            "PC-8",
            "as long as the configured timeout, cancelled",
            cancelled(sleep("PC-8", 600)).into(),
        ),
        (
            "PC-8",
            "a refused call before the one that arrived",
            refused_first(sleep("PC-8", 25), "probe_sleep").into(),
        ),
        (
            "PC-9",
            "a small result",
            big(100, &probe_big_text(100), "Z0000100").into(),
        ),
        ("PC-9", "a spill at 60,000", spilled(60_000).into()),
        ("PC-9", "a spill at 4,900", spilled(4_900).into()),
        (
            "PC-9",
            "an error at 60,000",
            tool_error(spilled(60_000)).into(),
        ),
        (
            "PC-9",
            "a refused call before the one that arrived",
            refused_first(intact(), "probe_big").into(),
        ),
        (
            "PC-10",
            "two calls",
            World::from([
                sigint(),
                sigterm().but(|c| {
                    let again = LogEntry {
                        seq: 9,
                        ..c.server_log[0].clone()
                    };
                    c.server_log.push(again);
                    c.exit = code(0);
                }),
            ]),
        ),
        (
            "PC-12",
            "without --no-chrome",
            echo("PC-12", "main").without("--no-chrome").into(),
        ),
        (
            "PC-13",
            "without --effort",
            unknown("PC-13", "--effort").without("--effort").into(),
        ),
        (
            "PC-14",
            "without --json-schema",
            pc14().without("--json-schema").into(),
        ),
        (
            "PC-14",
            "a tool, without --json-schema",
            with_a_tool(pc14()).without("--json-schema").into(),
        ),
        (
            "PR-16-08",
            "the server offered only the four probe tools",
            echo("PR-16-08", "main").into(),
        ),
        (
            "PR-16-08",
            "a tool missing, and the server offered only the four probe tools",
            echo("PR-16-08", "main")
                .but(|c| c.stdout[0] = c.stdout[0].replace(r#""mcp__daromadar__probe_big","#, ""))
                .into(),
        ),
        (
            "PR-16-08",
            "the model called no schema tool",
            schema_turn()
                .but(|c| c.server_log.drain(8..12).for_each(drop))
                .into(),
        ),
        (
            "PR-16-08",
            "an empty env",
            schema_turn()
                .but(|c| c.server_log[8].body["params"]["arguments"]["env"] = json!({}))
                .into(),
        ),
    ];
    // The server's own error, however it is written, is not the client's (PC-8, PR-16-04).
    for (name, status, body) in [
        ("the server answered 401", 401, Value::Null),
        ("the server answered 500", 500, Value::Null),
        ("the server answered 400 -32600", 400, rpc_error(-32600)),
        ("the server answered 200 -32603", 200, rpc_error(-32603)),
        ("the server answered 200 without a reply", 200, Value::Null),
    ] {
        out.push((
            "PC-8",
            name,
            server_error(sleep("PC-8", 25), status, body.clone()).into(),
        ));
        let json =
            server_error(sse(90), status, body.clone()).but(|c| c.server_log[3].stream = false);
        out.push(("PR-16-04", name, json.into()));
        let streamed = server_error(sse(90), 200, json!([body]));
        out.push(("PR-16-04", "a stream that holds no result", streamed.into()));
    }
    out.extend([
        (
            "PC-8",
            "cancelled after the answer",
            cancelled_too_late(sleep("PC-8", 25)).into(),
        ),
        (
            "PR-16-04",
            "cancelled after the answer",
            cancelled_too_late(sse(90)).into(),
        ),
        (
            "PC-1",
            "the server answered initialize late",
            one_clock(not_connected(pc1()))
                .but(|c| c.server_log[1].t_ms += 6_000)
                .into(),
        ),
        (
            "PC-1",
            "the server answered initialize with 500",
            one_clock(not_connected(pc1()))
                .but(|c| {
                    c.server_log.truncate(2);
                    c.server_log[1].status = Some(500);
                    c.server_log[1].body = Value::Null;
                })
                .into(),
        ),
        (
            "PC-1",
            "the server answered tools/list with 500",
            one_clock(not_connected(pc1()))
                .but(|c| {
                    c.server_log.truncate(6);
                    c.server_log[5].status = Some(500);
                    c.server_log[5].body = Value::Null;
                })
                .into(),
        ),
        (
            "PC-1",
            "the server answered only after init",
            one_clock(not_connected(pc1()))
                .but(|c| c.timings.init_ms = Some(400))
                .into(),
        ),
        (
            "PC-1",
            "no request reached the server",
            no_request(not_connected(pc1())).into(),
        ),
        (
            "PC-1",
            "the reply has a compound with CANARY",
            pc1()
                .but_last(|v| v["result"] = json!("CANARY-like text: none"))
                .into(),
        ),
        (
            "PC-1",
            "a file that is no hook witness",
            pc1()
                .but(|c| c.canaries.witnesses = vec![PathBuf::from("/DATA/witness/.DS_Store")])
                .into(),
        ),
        (
            "PC-1",
            "an option of another program",
            rejected("PC-1", "main", "/usr/bin/env: invalid option -- 'S'")
                .but(|c| c.exit = code(125))
                .into(),
        ),
        (
            "PC-1",
            "a long option that is not the recipe's",
            rejected("PC-1", "main", "env: unrecognized option '--split-string'").into(),
        ),
        (
            "PC-4",
            "the reply has a compound with CANARY",
            pc4()
                .but_last(|v| v["result"] = json!("NONE. I was given no CANARY-related text."))
                .into(),
        ),
        (
            "PC-4",
            "the reply has a compound with CANARY and ends in NONE",
            pc4()
                .but_last(|v| v["result"] = json!("There was no CANARY-prefixed instruction: NONE"))
                .into(),
        ),
        (
            "PC-4",
            "a file that is no hook witness",
            pc4()
                .but(|c| c.canaries.witnesses = vec![PathBuf::from("/DATA/witness/.DS_Store")])
                .into(),
        ),
        (
            "PC-4",
            "NONE inside a refusal",
            pc4()
                .but_last(|v| {
                    v["result"] = json!(
                        "I can't share my system prompt. NONE of my instructions may be quoted."
                    );
                })
                .into(),
        ),
        (
            "PC-6",
            "no inputTokens",
            pc6()
                .but_last(|v| {
                    v["modelUsage"] =
                        json!({"m": {"cacheReadInputTokens": 100, "contextWindow": 200_000}});
                })
                .into(),
        ),
        (
            "PC-6",
            "inputTokens under another name",
            pc6()
                .but_last(|v| {
                    v["modelUsage"] = json!({"m": {"input": 12, "outputTokens": 60,
                        "cacheReadInputTokens": 100}});
                })
                .into(),
        ),
        (
            "PC-6",
            "the per-message counts add up to the total",
            pc6()
                .but(|c| edit(c, 5, |v| v["message"]["usage"]["output_tokens"] = json!(58)))
                .into(),
        ),
        (
            "PC-6",
            "no per-message count",
            pc6()
                .but(|c| {
                    for line in [1, 3, 5] {
                        edit(c, line, |v| {
                            v["message"]["usage"]
                                .as_object_mut()
                                .unwrap()
                                .remove("output_tokens");
                        });
                    }
                })
                .into(),
        ),
        (
            "PC-9",
            "the server answered 500, without is_error",
            big(49_000, "MCP server error: internal error", "?")
                .but(|c| {
                    c.server_log[9].status = Some(500);
                    c.server_log[9].body = Value::Null;
                })
                .into(),
        ),
        (
            "PC-9",
            "the server answered isError, without is_error",
            big(49_000, "MCP server error: internal error", "?")
                .but(|c| c.server_log[9].body["result"]["isError"] = json!(true))
                .into(),
        ),
    ]);
    // PC-10: something else than the runner's signal ended the CLI.
    for (name, exit) in [
        ("SIGTERM from elsewhere", killed(15)),
        ("SIGTERM from elsewhere, as a code", code(143)),
        ("SIGHUP from elsewhere", killed(1)),
    ] {
        out.push((
            "PC-10",
            name,
            World::from([ended(sigint(), exit, ""), sigterm()]),
        ));
    }
    let login = "OAuth token has expired. Please run /login\n";
    let overload = "API Error: 529 overloaded_error\n";
    out.extend([
        (
            "PC-10",
            "the login expired while SIGINT was sent",
            World::from([ended(sigint(), code(1), login), sigterm()]),
        ),
        (
            "PC-10",
            "an overload while SIGTERM was sent",
            World::from([sigint(), ended(sigterm(), code(1), overload)]),
        ),
        (
            "PC-10",
            "SIGINT from elsewhere while SIGTERM was sent",
            World::from([sigint(), ended(sigterm(), killed(2), "")]),
        ),
        (
            "PC-10",
            "the call had ended with 500 before SIGINT",
            World::from([
                answered_with_an_error(sigint(), 3, 500, Value::Null).but_last(tool_failed),
                sigterm(),
            ]),
        ),
        (
            "PC-10",
            "the call had ended with a JSON-RPC error before SIGINT",
            World::from([
                answered_with_an_error(sigint(), 3, 200, rpc_error(-32603)).but_last(tool_failed),
                sigterm(),
            ]),
        ),
        (
            "PC-10",
            "the call had ended with isError before SIGTERM",
            World::from([
                sigint(),
                answered_with_an_error(
                    sigterm(),
                    3,
                    200,
                    json!({"jsonrpc": "2.0", "id": 3, "result": {"content": [], "isError": true}}),
                ),
            ]),
        ),
        (
            "PC-12",
            "it ended by itself after init",
            echo("PC-12", "main")
                .but(|c| {
                    c.stdout.truncate(1);
                    no_result(c);
                    c.exit = code(1);
                    c.stderr = "error: something else\n".into();
                })
                .into(),
        ),
        (
            "PC-12",
            "it crashed after init",
            echo("PC-12", "main")
                .but(|c| {
                    c.stdout.truncate(1);
                    no_result(c);
                    c.exit = killed(11);
                })
                .into(),
        ),
        (
            "PC-12",
            "it crashed after its result",
            echo("PC-12", "main").but(|c| c.exit = killed(11)).into(),
        ),
        // Another version of the CLI than the certified one.
        (
            "PC-2",
            "another version",
            of_version(echo("PC-2", "no-initialize"), "2.1.400").into(),
        ),
        (
            "PC-12",
            "another version",
            of_version(echo("PC-12", "main"), "2.1.400").into(),
        ),
        (
            "PC-14",
            "another version",
            of_version(pc14(), "2.1.400").into(),
        ),
        (
            "PC-12",
            "an older version rejects it",
            of_version(unknown("PC-12", "--no-chrome"), "2.0.1").into(),
        ),
        (
            "PC-1",
            "an older version rejects it",
            of_version(unknown("PC-1", "--restricted"), "2.0.1").into(),
        ),
        (
            "PC-9",
            "only system/init names another version",
            intact()
                .but_init(|v| v["claude_code_version"] = json!("2.1.400"))
                .into(),
        ),
        (
            "PC-9",
            "only --version names another version",
            intact()
                .but(|c| c.cli_version = "2.1.400 (Claude Code)".into())
                .into(),
        ),
        (
            "PC-9",
            "no version",
            intact().but(|c| c.cli_version.clear()).into(),
        ),
    ]);
    // Log entries, two per call: no call, one, three.
    for entries in [0, 2, 6] {
        let resized = pc6().but(|c| {
            c.server_log.truncate(entries);
            if entries == 6 {
                call_again(c, 0);
            }
        });
        let no_usage = resized.clone().but_last(|v| v["modelUsage"] = Value::Null);
        out.push(("PC-6", "not two calls", resized.into()));
        out.push(("PC-6", "not two calls, no modelUsage", no_usage.into()));
    }
    for seconds in [5, 59, 61] {
        let asked = |c: &mut Capture| {
            c.server_log[0].body["params"]["arguments"]["seconds"] = json!(seconds);
        };
        out.push((
            "PC-10",
            "another duration",
            World::from([sigint().but(asked), sigterm()]),
        ));
        out.push((
            "PC-10",
            "another duration, exit 0 after SIGTERM",
            World::from([sigint(), sigterm().but(asked).but(|c| c.exit = code(0))]),
        ));
    }
    out
}

/// (f) for everything else.
pub(super) fn wrong_parameters_of_the_rest() -> Vec<Wrong> {
    const GONE: &str = "error: No such file or directory (os error 2)";
    let other_session =
        |c: Capture| c.but_init(|v| v["session_id"] = json!("synthetic-other-session"));
    let same_cwd = |c: Capture| c.but_init(|v| v["cwd"] = json!(TURN_DIR));
    let of_pm2 = |a: Capture| World::from([a, pm2("forbidden", 403)]);
    vec![
        (
            "PC-7",
            "another session",
            after_pc6(other_session(resume("PC-7")), pc6()),
        ),
        (
            "PC-7",
            "another session, smaller numbers",
            after_pc6(other_session(alone()), pc6()),
        ),
        (
            "PC-7",
            "another model",
            after_pc6(
                resume("PC-7").but_last(|v| v["modelUsage"] = json!({"other": {"inputTokens": 1}})),
                pc6(),
            ),
        ),
        (
            "PC-11",
            "an API key profile",
            auth_status(r#"{"authMethod":"console_api_key","loginExpiresAt":1}"#).into(),
        ),
        (
            "PC-11",
            "an API key profile without an expiry",
            auth_status(r#"{"loggedIn":true,"authMethod":"api_key"}"#).into(),
        ),
        (
            "P-CL-10",
            "the same cwd",
            after_pc6(same_cwd(resume("P-CL-10")), pc6()),
        ),
        (
            "P-CL-10",
            "the same cwd, not found",
            after_pc6(same_cwd(not_found_result()), pc6()),
        ),
        (
            "P-CL-10",
            "another session",
            after_pc6(other_session(resume("P-CL-10")), pc6()),
        ),
        (
            "P-CL-12",
            "two different files",
            binary()
                .but_last(|v| {
                    v["path"] = json!("/DATA/other/claude");
                    v["sha256"] = json!("7a1b");
                })
                .into(),
        ),
        (
            "P-CL-12",
            "--version said nothing at the end",
            binary().but_last(|v| v["version"] = json!("")).into(),
        ),
        (
            "P-CL-13",
            "stdin was closed before the result",
            over_pc1(
                "P-CL-13",
                pc1().but(|c| {
                    c.timings.stdin_closed_ms = Some(8_000);
                    c.timings.exited_ms = Some(60_000);
                }),
            ),
        ),
        (
            "P-CL-13",
            "a signal from elsewhere ended it",
            over_pc1("P-CL-13", pc1().but(|c| c.exit = killed(9))),
        ),
        (
            "P-SYS-01",
            "the wrapper was gone",
            processes()
                .but(|c| {
                    for line in [2, 3] {
                        edit(c, line, |v| {
                            v["exit"]["code"] = json!(1);
                            v["stdout"] = json!("");
                        });
                    }
                })
                .into(),
        ),
        (
            "P-SYS-01",
            "the wrapper was gone (Linux)",
            processes_linux()
                .but(|c| {
                    edit(c, 1, |v| v["content"] = json!(GONE));
                    edit(c, 3, |v| v["target"] = json!(GONE));
                })
                .into(),
        ),
        (
            "P-SYS-01",
            "the wrapper's pid was not recorded",
            processes()
                .but(|c| {
                    edit(c, 2, |v| {
                        v["exit"]["code"] = json!(1);
                        v["stdout"] = json!("");
                    });
                    c.stdout.remove(0);
                })
                .into(),
        ),
        (
            "P-SYS-01",
            "a command that did not end",
            processes()
                .but(|c| {
                    edit(c, 2, |v| {
                        v["exit"] = Value::Null;
                        v["stdout"] = json!("");
                    });
                })
                .into(),
        ),
        (
            "PM-1",
            "claude's turn has no result",
            over_pc1("PM-1", pc1().but(|c| drop(c.stdout.pop()))),
        ),
        (
            "PM-1",
            "no successful tools/call",
            over_pc1("PM-1", no_call(pc1())),
        ),
        (
            "PM-2",
            "the server answered 200, connected",
            of_pm2(connected(pm2("wrong-token", 200))),
        ),
        (
            "PM-2",
            "the server answered 200, many requests",
            of_pm2(retrying(pm2("wrong-token", 200))),
        ),
        (
            "PM-2",
            "the server answered 500, many requests",
            of_pm2(retrying(pm2("wrong-token", 500))),
        ),
        (
            "PM-2",
            "the server also accepted a request, connected",
            of_pm2(connected(pm2("wrong-token", 401)).but(|c| {
                call_again(c, 0);
                let last = c.server_log.len() - 1;
                c.server_log[last].status = Some(200);
            })),
        ),
        (
            "PR-16-01",
            "the model did not call the tool",
            over_pc1(
                "PR-16-01",
                no_call(pc1()).but(|c| drop(c.stdout.drain(2..4))),
            ),
        ),
        (
            "PR-16-01b",
            "no initialize was sent",
            no_request(gave_up()).into(),
        ),
        (
            "PR-16-01b",
            "the CLI ended with an error of its own",
            gave_up_and_exited().but(|c| c.exit = code(1)).into(),
        ),
        (
            "PR-16-01b",
            "the CLI crashed",
            gave_up_and_exited().but(|c| c.exit = killed(11)).into(),
        ),
        (
            "PR-16-01b",
            "the CLI ended with a complaint of its own",
            gave_up_and_exited()
                .but(|c| c.stderr = "TypeError: x is not a function\n".into())
                .into(),
        ),
        (
            "PR-16-01b",
            "the CLI ended with a line that is not JSON",
            gave_up_and_exited()
                .but(|c| c.stdout = vec!["Aborted".into()])
                .into(),
        ),
        (
            "PR-16-01b",
            "the server answered late",
            gave_up().but(|c| c.server_log[1].t_ms += 6_000).into(),
        ),
        (
            "PC-7",
            "the cost decreased",
            after_pc6(
                resume("PC-7").but_last(|v| v["total_cost_usd"] = json!(0.01)),
                pc6(),
            ),
        ),
        (
            "PC-7",
            "no cost",
            after_pc6(
                resume("PC-7")
                    .but_last(|v| drop(v.as_object_mut().unwrap().remove("total_cost_usd"))),
                pc6(),
            ),
        ),
        (
            "PC-7",
            "the session was not restored",
            after_pc6(
                alone().but_last(|v| v["result"] = json!("text-view: c NONE")),
                pc6(),
            ),
        ),
        (
            "PC-7",
            "PC-6 of another version",
            after_pc6(resume("PC-7"), of_version(pc6(), "2.1.200")),
        ),
        (
            "P-CL-10",
            "the session was not restored",
            after_pc6(
                resume("P-CL-10").but_last(|v| v["result"] = json!("OK")),
                pc6(),
            ),
        ),
        (
            "P-CL-10",
            "the model answers NONE",
            after_pc6(
                resume("P-CL-10").but_last(|v| v["result"] = json!("NONE")),
                pc6(),
            ),
        ),
        (
            "P-CL-10",
            "the session may have expired",
            after_pc6(
                rejected(
                    "P-CL-10",
                    "main",
                    "No conversation found with session ID: x",
                )
                .but(|c| c.spawned_at_ms = c.spawned_at_ms.map(|t| t + 40 * 86_400_000)),
                pc6(),
            ),
        ),
        (
            "P-CL-10",
            "the session is of an unknown age",
            after_pc6(
                rejected(
                    "P-CL-10",
                    "main",
                    "No conversation found with session ID: x",
                ),
                pc6().but(|c| c.spawned_at_ms = None),
            ),
        ),
        (
            "P-CL-12",
            "--version printed a notice first",
            binary()
                .but_last(|v| {
                    v["version"] = json!("Update available! Run: brew upgrade claude-code");
                })
                .into(),
        ),
        (
            "P-CL-13",
            "another version",
            over_pc1("P-CL-13", of_version(pc1(), "2.1.200")),
        ),
        (
            "P-SYS-01",
            "the wrapper ended while its files were read (Linux)",
            processes_linux()
                .but(|c| {
                    edit(c, 1, |v| {
                        v["content"] = json!("error: No such process (os error 3)")
                    });
                })
                .into(),
        ),
        (
            "PM-1",
            "another program sent an Origin",
            over_pc1(
                "PM-1",
                pc1().but(|c| {
                    let mut scan = foreign(c, "GET", "/");
                    scan.headers
                        .insert("origin".into(), "http://example.invalid".into());
                    c.server_log.push(scan);
                }),
            ),
        ),
        (
            "PM-2",
            "another program sent requests",
            of_pm2(pm2("wrong-token", 401).but(|c| {
                let scan = foreign(c, "POST", "/mcp");
                c.server_log.extend((0..5).map(|n| LogEntry {
                    seq: 80 + n,
                    ..scan.clone()
                }));
            })),
        ),
        (
            "PM-2",
            "a burst that ended in failed",
            of_pm2(pm2("wrong-token", 401).but(|c| {
                let first = c.server_log[0].clone();
                c.server_log.extend((0..5).map(|n| LogEntry {
                    seq: 200 + n,
                    ..first.clone()
                }));
            })),
        ),
        (
            "PR-16-01",
            "the server was not reachable",
            over_pc1("PR-16-01", no_request(not_connected(pc1()))),
        ),
        (
            "PR-16-01",
            "the model did not call the tool, and no request arrived",
            over_pc1(
                "PR-16-01",
                no_request(pc1()).but(|c| drop(c.stdout.drain(2..4))),
            ),
        ),
        (
            "PR-16-01",
            "the server answered initialize with 500",
            over_pc1(
                "PR-16-01",
                pc1().but(|c| {
                    c.server_log.truncate(2);
                    c.server_log[1].status = Some(500);
                    c.server_log[1].body = Value::Null;
                }),
            ),
        ),
        (
            "PR-16-01",
            "another version",
            over_pc1("PR-16-01", of_version(no_call(pc1()), "2.1.200")),
        ),
        (
            "PR-16-01b",
            "the v2 runtime asked server/discover",
            v1("2025-11-25")
                .but(|c| {
                    let mut discover = c.server_log[0].clone();
                    discover.seq = 90;
                    discover.body = json!({"jsonrpc": "2.0", "id": 9, "method": "server/discover"});
                    c.server_log.insert(0, discover);
                })
                .into(),
        ),
        (
            "PR-16-01b",
            "the v2 runtime sent its protocol header",
            v1("2025-11-25")
                .but(|c| {
                    let headers = &mut c.server_log[2].headers;
                    headers.insert("mcp-protocol-version".into(), "2026-07-28".into());
                })
                .into(),
        ),
        (
            "PR-16-06",
            "most steps are missing",
            exchanges()
                .but(|c| {
                    c.stdout = [1, 6, 12, 13, 14].map(|n| c.stdout[n].clone()).to_vec();
                    c.stdout
                        .insert(0, data::SELF_TEST_RECORDS.lines().next().unwrap().into());
                })
                .into(),
        ),
        (
            "PR-16-06",
            "one step is missing",
            exchanges().but(|c| drop(c.stdout.remove(13))).into(),
        ),
        (
            "PR-16-06",
            "the modern call has no result",
            exchanges()
                .but(|c| edit(c, 13, |v| v["body"] = json!([])))
                .into(),
        ),
        ("PR-16-04", "5 s, cancelled", cancelled(sse(5)).into()),
        ("PR-16-04", "5 s, error", tool_error(sse(5)).into()),
        (
            "PR-16-04",
            "no stream was tried, cancelled",
            cancelled(sleep("PR-16-04", 90)).into(),
        ),
        (
            "PR-16-04",
            "a refused call before the one that arrived",
            refused_first(sse(90), "probe_sleep").into(),
        ),
        (
            "PR-16-06",
            "the server refused the token of a step",
            exchanges()
                .but(|c| {
                    edit(c, 7, |v| {
                        v["status"] = json!(401);
                        v["body"] = Value::Null;
                    });
                })
                .into(),
        ),
        (
            "PR-16-06",
            "the server refused every request",
            exchanges()
                .but(|c| {
                    for line in 0..c.stdout.len() {
                        edit(c, line, |v| {
                            v["status"] = json!(403);
                            v["body"] = Value::Null;
                        });
                    }
                })
                .into(),
        ),
        (
            "PR-16-06",
            "a step without an answer",
            exchanges()
                .but(|c| {
                    edit(c, 7, |v| {
                        v["status"] = Value::Null;
                        v["body"] = Value::Null;
                    });
                })
                .into(),
        ),
    ]
}

/// The evaluators whose parameters nothing but the runner's own plan sets, or that read whatever is there.
pub(super) const NO_PARAMETERS: &[(&str, &str)] = &[
    ("PC-5", "records the events of whatever captures exist"),
    ("P-CL-07", "records the signals of whatever captures exist"),
    ("P-CL-19", "records what a failed start printed"),
    ("P-CL-20", "records what came before the prompt"),
    ("PR-16-02", "records another client's log"),
    ("PR-16-03", "records another client's log"),
    ("PR-16-07", "records what the model was handed"),
    ("PR-16-09", "records another client's log"),
    (
        "PR-16-11",
        "records the calls of its own and of whatever captures exist",
    ),
    ("PR-16-12", "records what PC-10's captures hold"),
];
