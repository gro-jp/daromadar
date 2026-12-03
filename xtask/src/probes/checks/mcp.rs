//! Evaluators of group M (MCP clients against the probe server: spec 11 PM-*, spec 16 PR-16-*
//! except PR-16-10) and the request-log helpers they share.
//!
//! Most M probes spawn nothing: they read the probe server log slices (`server.jsonl`) of the C
//! captures named in their plan's `depends_on`. They ask about Claude, except PR-16-02, PR-16-03 and
//! PR-16-09, which read a Codex or agy capture and are NeedsHuman with "no <client> capture" until it
//! exists (before M6). The Codex and agy halves of the other questions are PX-10 and PA-10 (spec 11
//! decision 54), which have no evaluator here.
//!
//! The log helpers read only the fields of [`LogEntry`] (spec 16 §13's fixture shape plus `seq`,
//! `request_seq`, `status`, `auth`, `stream`). Header values are recorded only for the protocol
//! headers (`MCP-Protocol-Version`, `Mcp-Method`, `Mcp-Name`, `Origin`); `Mcp-Session-Id` only as
//! present or absent; every other header by name. `Authorization` is `REDACTED` in the log already.
//!
//! Each evaluator's doc states the assumption Pass confirms; where the spec leaves the outcome open
//! (a recording) the evaluator never passes and returns NeedsHuman with what it saw. As in group C, an
//! outside reason (a login, plan-limit or API error, a CLI that did not start, a run that was cut short, a
//! parameter the model chose differently) is never the probed fact.

use std::collections::{BTreeMap, BTreeSet};

use serde_json::Value;

use super::claude::{GaveUp, gave_up, outside_reason, result_of_call, turn_succeeded};
use super::evidence::{Report, compact, enum_like};
use super::records::{Exchange, Record, records};
use super::stream::{self, Stream};
use super::{CheckInputs, Status, Verdict, combine};
use crate::probes::run::capture::{Capture, ProbeRun};
use crate::probes::run::selftest::{self, SSE_SLEEP_SECONDS};
use crate::probes::run::spawn::Signal;
use crate::probes::server::PROTOCOL_VERSIONS;
use crate::probes::server::log::{AuthSeen, Direction, LogEntry, SseMechanism};
use crate::probes::server::schemas;
use crate::probes::server::tools::{
    PROBE_ECHO, PROBE_SLEEP, PROBE_SLOW_EFFECT, SLEEP_CANCELLED, SLEEP_DONE, TOOLS,
};

/// An `initialize` that our server answered later than this (a loaded machine) may have met the client's
/// connect timeout, 5 s by default [research: claude Q6b]: then a client that gave up says nothing about the
/// version.
const MAX_INITIALIZE_MS: i64 = 1_000;

/// `probe_sleep.seconds` of PR-16-04's prompt.
const PR_16_04_SECONDS: u64 = 90;

/// The modern protocol revision (spec 16 §3.3).
pub const MODERN_VERSION: &str = "2026-07-28";

/// The most `/mcp` requests one PM-2 variant may send before it counts as a retry loop.
pub const PM2_MAX_MCP_REQUESTS: usize = 5;

/// Over how long more than [`PM2_MAX_MCP_REQUESTS`] requests of a client that shows the server as `failed` must be
/// spread to count as a loop that goes on: half of the time the runner watches it.
pub const PM2_LOOP_SPAN_MS: i64 = super::plan::PM2_OBSERVE_MS as i64 / 2;

/// The most requests to one `/.well-known/*` path before it counts as a discovery loop.
pub const PM2_MAX_WELL_KNOWN_REPEATS: usize = 3;

/// The client requests (`c2s`) whose JSON-RPC `method` is `method`.
pub fn requests_with_method<'a>(log: &'a [LogEntry], method: &str) -> Vec<&'a LogEntry> {
    log.iter()
        .filter(|e| e.dir == Direction::C2s)
        .filter(|e| e.body.get("method").and_then(serde_json::Value::as_str) == Some(method))
        .collect()
}

/// The response (`s2c`) to the request with sequence number `seq`.
pub fn response_to(log: &[LogEntry], seq: u64) -> Option<&LogEntry> {
    log.iter()
        .find(|e| e.dir == Direction::S2c && e.request_seq == Some(seq))
}

/// The JSON-RPC method of a request entry.
pub fn rpc_method(entry: &LogEntry) -> Option<&str> {
    entry.body.get("method").and_then(Value::as_str)
}

/// The 1-based line of `entry` in `log` (the slice is written as `server.jsonl` line for line).
pub fn line_of(log: &[LogEntry], entry: &LogEntry) -> usize {
    log.iter()
        .position(|e| e.seq == entry.seq && e.dir == entry.dir)
        .map_or(0, |i| i + 1)
}

/// The `tools/call` requests for the probe tool `tool` (bare name).
pub fn tool_calls<'a>(log: &'a [LogEntry], tool: &str) -> Vec<&'a LogEntry> {
    requests_with_method(log, "tools/call")
        .into_iter()
        .filter(|e| e.body.pointer("/params/name").and_then(Value::as_str) == Some(tool))
        .collect()
}

/// The JSON-RPC reply to request id `id` inside a response body: the body itself when it is an
/// object, or the matching `data:` payload of an SSE body (an array, [`LogEntry::body`]).
pub fn rpc_reply<'a>(response: &'a LogEntry, id: &Value) -> Option<&'a Value> {
    match &response.body {
        Value::Object(_) => Some(&response.body),
        Value::Array(items) => items.iter().find(|v| {
            v.get("id") == Some(id) && (v.get("result").is_some() || v.get("error").is_some())
        }),
        _ => None,
    }
}

/// What happened to one `tools/call`, read from the server log.
#[derive(Debug, Clone, PartialEq)]
pub struct CallOutcome {
    /// Line of the request.
    pub request_line: usize,
    /// Line of the response, if one was logged.
    pub response_line: Option<usize>,
    /// The JSON-RPC id of the request.
    pub id: Value,
    /// `params.arguments`.
    pub arguments: Value,
    /// HTTP status of the response.
    pub status: Option<u16>,
    /// Response `t_ms` minus request `t_ms`.
    pub duration_ms: Option<i64>,
    /// The response was `text/event-stream`.
    pub stream: bool,
    /// How the server tried to open a stream for it, when the variant asked for one.
    pub sse: Option<SseMechanism>,
    /// Milliseconds from the request to the response head (only with `sse`).
    pub head_ms: Option<u64>,
    /// `result.isError`, when a result was found.
    pub is_error: Option<bool>,
    /// `error.code`, when a JSON-RPC error was found.
    pub rpc_error: Option<i64>,
    /// The text content of the result.
    pub text: String,
}

impl CallOutcome {
    /// One-line description: `200 json 25010 ms isError=false`.
    pub fn describe(&self) -> String {
        let status = self
            .status
            .map_or_else(|| "no response".to_owned(), |s| s.to_string());
        let mode = if self.stream { "sse" } else { "json" };
        let duration = self
            .duration_ms
            .map_or_else(String::new, |d| format!(" {d} ms"));
        let outcome = match (self.is_error, self.rpc_error) {
            (Some(e), _) => format!(" isError={e}"),
            (None, Some(code)) => format!(" rpc error {code}"),
            (None, None) => String::new(),
        };
        format!("{status} {mode}{duration}{outcome}")
    }

    /// Answered 200 with a result that is not an error.
    pub fn succeeded(&self) -> bool {
        self.status == Some(200) && self.is_error == Some(false)
    }
}

/// The outcome of the `tools/call` request `request`.
pub fn call_outcome(log: &[LogEntry], request: &LogEntry) -> CallOutcome {
    let id = request.body.get("id").cloned().unwrap_or(Value::Null);
    let response = response_to(log, request.seq);
    let reply = response.and_then(|r| rpc_reply(r, &id));
    CallOutcome {
        request_line: line_of(log, request),
        response_line: response.map(|r| line_of(log, r)),
        arguments: request
            .body
            .pointer("/params/arguments")
            .cloned()
            .unwrap_or(Value::Null),
        status: response.and_then(|r| r.status),
        duration_ms: response.map(|r| r.t_ms - request.t_ms),
        stream: response.is_some_and(|r| r.stream),
        sse: response.and_then(|r| r.sse),
        head_ms: response.and_then(|r| r.head_ms),
        is_error: reply
            .and_then(|r| r.get("result"))
            .map(|r| r.get("isError").and_then(Value::as_bool) == Some(true)),
        rpc_error: reply
            .and_then(|r| r.pointer("/error/code"))
            .and_then(Value::as_i64),
        text: reply
            .and_then(|r| r.pointer("/result/content"))
            .map(stream::content_text)
            .unwrap_or_default(),
        id,
    }
}

/// `notifications/cancelled` requests naming `id` (`params.requestId`).
pub fn cancellations<'a>(log: &'a [LogEntry], id: &Value) -> Vec<&'a LogEntry> {
    requests_with_method(log, "notifications/cancelled")
        .into_iter()
        .filter(|e| e.body.pointer("/params/requestId") == Some(id))
        .collect()
}

/// Every `initialize`: the version sent, the version answered, and the request line.
pub fn initializes(log: &[LogEntry]) -> Vec<(String, Option<String>, usize)> {
    requests_with_method(log, "initialize")
        .into_iter()
        .map(|req| {
            let sent = req
                .body
                .pointer("/params/protocolVersion")
                .and_then(Value::as_str)
                .unwrap_or("?")
                .to_owned();
            let answered = response_to(log, req.seq)
                .and_then(|r| r.body.pointer("/result/protocolVersion"))
                .and_then(Value::as_str)
                .map(str::to_owned);
            (sent, answered, line_of(log, req))
        })
        .collect()
}

/// The revision the exchange ran under: the first answered `initialize` version, else `2026-07-28`
/// when a request with that `MCP-Protocol-Version` header got a 2xx response.
pub fn served_revision(log: &[LogEntry]) -> Option<String> {
    if let Some(answered) = initializes(log).into_iter().find_map(|(_, a, _)| a) {
        return Some(answered);
    }
    log.iter()
        .filter(|e| e.dir == Direction::C2s)
        .filter(|e| {
            e.headers.get("mcp-protocol-version").map(String::as_str) == Some(MODERN_VERSION)
        })
        .any(|e| {
            response_to(log, e.seq)
                .and_then(|r| r.status)
                .is_some_and(|s| (200..300).contains(&s))
        })
        .then(|| MODERN_VERSION.to_owned())
}

/// Whether the server answered `request` with an error: an HTTP error status, a JSON-RPC error, or nothing at
/// all. (A GET or DELETE is answered 405 by design, spec 16 §2.3, and is none of these.)
fn server_error_to(log: &[LogEntry], request: &LogEntry) -> bool {
    if request.method.as_deref() != Some("POST") {
        return false;
    }
    match response_to(log, request.seq) {
        None => true,
        Some(answer) => {
            answer.status.is_none_or(|status| status >= 400) || answer.body.get("error").is_some()
        }
    }
}

/// Whether the server's log shows that the server did its part of a connection: an `initialize` or
/// `server/discover` was answered with a result, within `MAX_INITIALIZE_MS` and (when the clocks can be
/// related) before the CLI printed `system/init`, and no request of the connection was answered with an error or
/// not at all. A client that is not connected then gave up by itself.
pub fn server_answered_well(c: &Capture) -> bool {
    let log = &c.server_log;
    let init_at = match (c.spawned_at_ms, c.timings.init_ms) {
        (Some(spawned), Some(ms)) => i64::try_from(ms).ok().map(|ms| spawned + ms),
        _ => None,
    };
    let in_time = |request: &LogEntry| {
        response_to(log, request.seq).is_some_and(|answer| {
            answer.t_ms - request.t_ms <= MAX_INITIALIZE_MS
                && answer.body.get("result").is_some()
                && init_at.is_none_or(|at| answer.t_ms <= at)
        })
    };
    let opened = ["initialize", "server/discover"]
        .into_iter()
        .flat_map(|method| requests_with_method(log, method))
        .any(in_time);
    let of_connection =
        |e: &LogEntry| e.dir == Direction::C2s && rpc_method(e) != Some("tools/call");
    opened
        && !log
            .iter()
            .any(|e| of_connection(e) && server_error_to(log, e))
}

/// The distinct values of request header `name` (lowercase).
pub fn header_values(log: &[LogEntry], name: &str) -> BTreeSet<String> {
    log.iter()
        .filter(|e| e.dir == Direction::C2s)
        .filter_map(|e| e.headers.get(name).cloned())
        .collect()
}

/// The request header names seen.
pub fn header_names(log: &[LogEntry]) -> BTreeSet<String> {
    log.iter()
        .filter(|e| e.dir == Direction::C2s)
        .flat_map(|e| e.headers.keys().cloned())
        .collect()
}

/// The request sequence: `POST /mcp initialize → 200` per request, in order.
pub fn exchange(log: &[LogEntry]) -> Vec<String> {
    log.iter()
        .filter(|e| e.dir == Direction::C2s)
        .map(|e| {
            let status = response_to(log, e.seq)
                .and_then(|r| r.status)
                .map_or_else(|| "none".to_owned(), |s| s.to_string());
            format!(
                "{} {} {} → {status}",
                e.method.as_deref().unwrap_or("?"),
                e.path.as_deref().unwrap_or("?"),
                rpc_method(e).unwrap_or("-"),
            )
        })
        .collect()
}

/// The `params._meta` key names per JSON-RPC method.
pub fn meta_keys(log: &[LogEntry]) -> BTreeMap<String, BTreeSet<String>> {
    let mut out: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    for e in log.iter().filter(|e| e.dir == Direction::C2s) {
        let (Some(method), Some(meta)) = (
            rpc_method(e),
            e.body.pointer("/params/_meta").and_then(Value::as_object),
        ) else {
            continue;
        };
        out.entry(method.to_owned())
            .or_default()
            .extend(meta.keys().cloned());
    }
    out
}

fn join(items: impl IntoIterator<Item = impl AsRef<str>>) -> String {
    let parts: Vec<String> = items.into_iter().map(|s| s.as_ref().to_owned()).collect();
    if parts.is_empty() {
        "none".to_owned()
    } else {
        parts.join(", ")
    }
}

fn main_capture(run: &ProbeRun) -> Option<&Capture> {
    run.variant("main").or_else(|| run.captures.first())
}

/// Records the protocol-relevant facts of one client's log (PM-1's five items plus the request
/// sequence) under `prefix`.
fn record_protocol(r: &mut Report, prefix: &str, c: &Capture) {
    let log = &c.server_log;
    let source = r.src(c, crate::probes::run::capture::files::SERVER, None);
    r.add(
        &format!("{prefix} exchange"),
        join(exchange(log)),
        source.clone(),
    );
    let inits: Vec<String> = initializes(log)
        .into_iter()
        .map(|(sent, answered, line)| {
            format!(
                "sent {sent}, answered {} (line {line})",
                answered.as_deref().unwrap_or("none")
            )
        })
        .collect();
    r.add(
        &format!("{prefix} initialize.protocolVersion"),
        join(inits),
        source.clone(),
    );
    r.add(
        &format!("{prefix} MCP-Protocol-Version header"),
        join(header_values(log, "mcp-protocol-version")),
        source.clone(),
    );
    let sessions = log
        .iter()
        .filter(|e| e.dir == Direction::C2s && e.headers.contains_key("mcp-session-id"))
        .count();
    r.add(
        &format!("{prefix} Mcp-Session-Id"),
        format!("sent on {sessions} request(s)"),
        source.clone(),
    );
    r.add(
        &format!("{prefix} Origin"),
        join(header_values(log, "origin")),
        source.clone(),
    );
    let requests: Vec<&LogEntry> = log.iter().filter(|e| e.dir == Direction::C2s).collect();
    let deletes = requests
        .iter()
        .filter(|e| e.method.as_deref() == Some("DELETE"))
        .count();
    let last_is_delete = requests
        .last()
        .is_some_and(|e| e.method.as_deref() == Some("DELETE"));
    r.add(
        &format!("{prefix} DELETE"),
        format!("{deletes} DELETE request(s); last request is DELETE: {last_is_delete}"),
        source,
    );
}

/// PM-1's check of one Claude capture: no `Origin`, a served revision, and a `tools/call` that succeeded
/// without any session id from the server (the server never mints one), in a turn that nothing cut short.
fn pm1_client(r: &mut Report, c: &Capture) -> Status {
    let prefix = format!("claude {}", c.variant);
    let log = &c.server_log;
    if log.is_empty() {
        let source = r.src(c, crate::probes::run::capture::files::SERVER, None);
        r.add(&prefix, "no request reached the probe server", source);
        return Status::NeedsHuman;
    }
    record_protocol(r, &prefix, c);
    // Only a request with the client's bearer is known to be the client's: another program on the machine (a
    // page that scans local ports) has an `Origin` too.
    let origins = |of_client: bool| {
        log.iter().any(|e| {
            e.dir == Direction::C2s
                && e.headers.contains_key("origin")
                && (e.auth == Some(AuthSeen::Valid)) == of_client
        })
    };
    let (origin, foreign_origin) = (origins(true), origins(false));
    let served = served_revision(log);
    let served_ok = served
        .as_deref()
        .is_some_and(|v| PROTOCOL_VERSIONS.contains(&v));
    let call_ok = requests_with_method(log, "tools/call")
        .into_iter()
        .any(|req| call_outcome(log, req).succeeded());
    let source = r.src(c, crate::probes::run::capture::files::SERVER, None);
    r.add(
        &format!("{prefix} served revision"),
        served.as_deref().unwrap_or("none"),
        source.clone(),
    );
    r.add(
        &format!("{prefix} tools/call without a session id"),
        if call_ok {
            "succeeded"
        } else {
            "no successful tools/call"
        },
        source,
    );
    let s = Stream::parse(&c.stdout);
    let cut_short = outside_reason(c, &s)
        .or_else(|| c.timed_out.then(|| "the runner's wait ran out".to_owned()))
        .or_else(|| (!turn_succeeded(&s)).then(|| "no successful result".to_owned()));
    if let Some(why) = &cut_short {
        let source = r.exit_src(c);
        r.add(&format!("{prefix} cut short"), why, source);
    }
    if foreign_origin {
        let source = r.src(c, crate::probes::run::capture::files::SERVER, None);
        r.add(
            &format!("{prefix} Origin without the client's bearer"),
            "seen: not known to be the client's",
            source,
        );
    }
    if origin {
        Status::Fail
    } else if served_ok && call_ok && cut_short.is_none() && !foreign_origin {
        Status::Pass
    } else {
        Status::NeedsHuman
    }
}

/// PM-1: protocol revision and headers Claude sends (Codex and agy: PX-10, PA-10): `initialize.protocolVersion`,
/// `MCP-Protocol-Version`, `Mcp-Session-Id`, `Origin` presence, DELETE at the end.
///
/// Assumption (spec 16 §2.1, §3): Claude sends no `Origin` (so perimeter check 4 passes), needs no
/// session id (the server is stateless and mints none; a `tools/call` succeeds), and the revision the exchange
/// runs under is one of [`PROTOCOL_VERSIONS`]. Fail when it sends `Origin` on a request with its
/// bearer (however its turn ended), NeedsHuman when only a request without it has one (any program on the
/// machine can have sent that), Pass when the other two hold and the turn was not cut short, NeedsHuman
/// otherwise, also without a PC-1 capture. Evidence: the five items and the request sequence.
pub fn pm_1(run: &ProbeRun, inputs: &CheckInputs<'_>) -> Verdict {
    let mut r = Report::of(run, inputs);
    let captures: Vec<&Capture> = inputs
        .runs
        .get("PC-1")
        .map(|run| run.captures.iter().collect())
        .unwrap_or_default();
    if captures.is_empty() {
        return r.finish(Status::NeedsHuman, "no PC-1 capture: run PC-1 first");
    }
    for c in &captures {
        r.rests_on(c);
    }
    match combine(captures.iter().map(|c| pm1_client(&mut r, c))) {
        Status::Pass => r.finish(
            Status::Pass,
            "Claude: no Origin, no session id needed, served revision",
        ),
        Status::Fail => r.refuted("Claude contradicts spec 16 §2.1/§3 (see evidence)"),
        Status::NeedsHuman => r.finish(
            Status::NeedsHuman,
            "recorded; Claude's exchange is incomplete",
        ),
    }
}

/// The requests of the client under test in a PM-2 log, and how many others there are: any program on this
/// machine can send one.
/// The client's are those that carry a bearer (its own or the wrong one), and those with the user agent of such
/// a request; a `/.well-known/*` request of a client without a user agent is its own when it has none either
/// (a discovery request never carries the bearer).
fn pm2_requests(log: &[LogEntry]) -> (Vec<&LogEntry>, usize) {
    let requests: Vec<&LogEntry> = log.iter().filter(|e| e.dir == Direction::C2s).collect();
    let bearer = |e: &LogEntry| matches!(e.auth, Some(AuthSeen::Wrong | AuthSeen::Valid));
    let agent = |e: &LogEntry| e.headers.get("user-agent").cloned();
    let agents: BTreeSet<Option<String>> = requests
        .iter()
        .filter(|e| bearer(e))
        .map(|e| agent(e))
        .collect();
    let well_known = |e: &LogEntry| {
        e.path
            .as_deref()
            .is_some_and(|p| p.starts_with("/.well-known/"))
    };
    let all = requests.len();
    let own: Vec<&LogEntry> = requests
        .into_iter()
        .filter(|e| {
            let named = agent(e);
            bearer(e) || (agents.contains(&named) && (named.is_some() || well_known(e)))
        })
        .collect();
    let foreign = all - own.len();
    (own, foreign)
}

/// The `/mcp` requests before and after the prompt was written: the client waits for its prompt in between (up to a
/// minute), and tries in both are no loop. Without a prompt there is one phase. When the clocks of the runner and
/// the server cannot be related, there is none: what went on is then not known.
fn pm2_phases<'a>(c: &Capture, mcp: &[&&'a LogEntry]) -> Vec<Vec<&'a LogEntry>> {
    let all = || mcp.iter().map(|e| **e);
    let Some(prompt_ms) = c.timings.prompt_written_ms else {
        return vec![all().collect()];
    };
    let Some(at) = c
        .spawned_at_ms
        .zip(i64::try_from(prompt_ms).ok())
        .map(|(spawned, ms)| spawned + ms)
    else {
        return Vec::new();
    };
    let (before, after) = all().partition(|e| e.t_ms < at);
    vec![before, after]
}

/// One PM-2 variant: `expected` is the status the server answers (401 or the forced 403).
fn pm2_variant(r: &mut Report, c: &Capture, expected: u16) -> Status {
    let log = &c.server_log;
    let name = c.variant.clone();
    let source = r.src(c, crate::probes::run::capture::files::SERVER, None);
    let (requests, foreign) = pm2_requests(log);
    r.add(
        &format!("{name} exchange"),
        join(exchange(log)),
        source.clone(),
    );
    if foreign > 0 {
        r.add(
            &format!("{name} not known to be the client's"),
            format!("{foreign} request(s) with neither its bearer nor its user agent"),
            source.clone(),
        );
    }
    let path_of = |e: &LogEntry| e.path.clone().unwrap_or_default();
    let mcp: Vec<&&LogEntry> = requests
        .iter()
        .filter(|e| {
            let p = path_of(e);
            p == "/mcp" || p.starts_with("/mcp?")
        })
        .collect();
    let mcp_statuses: BTreeSet<String> = mcp
        .iter()
        .map(|e| {
            response_to(log, e.seq)
                .and_then(|x| x.status)
                .map_or_else(|| "none".to_owned(), |s| s.to_string())
        })
        .collect();
    let got_expected = mcp_statuses.contains(&expected.to_string());
    let accepted_one = mcp.iter().any(|e| {
        response_to(log, e.seq)
            .and_then(|x| x.status)
            .is_some_and(|s| (200..300).contains(&s))
    });
    let times = || mcp.iter().map(|e| e.t_ms);
    let span_ms = times().max().unwrap_or(0) - times().min().unwrap_or(0);
    r.add(
        &format!("{name} /mcp requests"),
        format!(
            "{} (statuses {}), over {span_ms} ms",
            mcp.len(),
            join(&mcp_statuses)
        ),
        source.clone(),
    );
    let mut well_known: BTreeMap<String, usize> = BTreeMap::new();
    let mut well_known_not_404 = false;
    for e in &requests {
        let p = path_of(e);
        if p.starts_with("/.well-known/") {
            *well_known.entry(p).or_default() += 1;
            if response_to(log, e.seq).and_then(|x| x.status) != Some(404) {
                well_known_not_404 = true;
            }
        }
    }
    let discovery_loop = well_known.values().any(|n| *n > PM2_MAX_WELL_KNOWN_REPEATS);
    r.add(
        &format!("{name} /.well-known requests"),
        join(well_known.iter().map(|(p, n)| format!("{p} ×{n}"))),
        source,
    );
    let s = Stream::parse(&c.stdout);
    let init = s.init();
    let connected = init.is_some_and(|i| stream::daromadar_connected(&i.value));
    match init {
        Some(init) => {
            let src = r.stdout_src(c, init.line);
            r.add(
                &format!("{name} init.mcp_servers"),
                join(
                    stream::mcp_server_states(&init.value)
                        .into_iter()
                        .map(|(n, st)| format!("{n}={st}")),
                ),
                src.clone(),
            );
            if let Some(errors) = init.value.get("mcp_server_errors") {
                r.add(
                    &format!("{name} init.mcp_server_errors"),
                    compact(errors),
                    src,
                );
            }
        }
        None => {
            r.add_exit(c);
            r.add_stderr_head(c);
        }
    }
    if let Some(result) = s.first_result() {
        let src = r.stdout_src(c, result.line);
        r.add(
            &format!("{name} result"),
            stream::result_class(&result.value),
            src,
        );
    }
    // `failed` is the one status that says the client gave up; `pending` (or any other) may still
    // become a retry or an authorization flow.
    let failed = init.is_some_and(|i| {
        stream::mcp_server_states(&i.value)
            .iter()
            .any(|(name, status)| name == "daromadar" && status == "failed")
    });
    // A bounded number of tries that ends in `failed` is no loop, however many they were.
    let many = mcp.len() > PM2_MAX_MCP_REQUESTS;
    let phases = pm2_phases(c, &mcp);
    let span = |phase: &[&LogEntry]| {
        let times = || phase.iter().map(|e| e.t_ms);
        times().max().unwrap_or(0) - times().min().unwrap_or(0)
    };
    let goes_on = phases.iter().any(|phase| {
        phase.len() > PM2_MAX_MCP_REQUESTS && (!failed || span(phase) >= PM2_LOOP_SPAN_MS)
    });
    let counts = phases
        .iter()
        .map(|phase| format!("{} over {} ms", phase.len(), span(phase)));
    let src = r.src(c, crate::probes::run::capture::files::SERVER, None);
    r.add(
        &format!("{name} /mcp requests per phase"),
        join(counts),
        src,
    );
    let watched = c.timings.watch_complete;
    let src = r.exit_src(c);
    r.add(
        &format!("{name} watched to the end after init"),
        watched.map_or_else(|| "no".to_owned(), |w| w.to_string()),
        src,
    );
    let ended_well =
        c.exit.and_then(|e| e.code) == Some(0) && c.timings.exit_before_stdin_close == Some(false);
    let outside = outside_reason(c, &s);
    if let Some(why) = &outside {
        let src = r.exit_src(c);
        r.add(&format!("{name} outside reason"), why, src);
    }
    if requests.is_empty() || !got_expected || accepted_one {
        Status::NeedsHuman
    } else if connected || goes_on || discovery_loop {
        Status::Fail
    } else if well_known_not_404
        || init.is_none()
        || !turn_succeeded(&s)
        || watched != Some(true)
        || !ended_well
        || c.timed_out
        || many
        || foreign > 0
        || outside.is_some()
    {
        Status::NeedsHuman
    } else if failed {
        Status::Pass
    } else {
        Status::NeedsHuman
    }
}

/// PM-2 (PR-16-05): Claude's reaction to 401 and 403; no OAuth discovery loop.
///
/// Assumption (spec 16 §2.3 check 5, §2.1 "not offered: OAuth metadata"): the client fails
/// cleanly. Per variant (`wrong-token` → 401, `forbidden` → forced 403): Fail when `system/init`
/// shows `daromadar` connected, more than [`PM2_MAX_MCP_REQUESTS`] `/mcp` requests arrive in one phase (before the
/// prompt was written, or after it: `pm2_phases`) and go on (over [`PM2_LOOP_SPAN_MS`], or while init does not show
/// the server `failed`), or one `/.well-known/*` path is
/// requested more than [`PM2_MAX_WELL_KNOWN_REPEATS`] times (a loop), although the server answered the variant's
/// status and accepted nothing. Only the client's own requests count (`pm2_requests`). NeedsHuman when no
/// request arrived, the server never answered the variant's status or accepted a request (the variant then
/// asked something else), a `/.well-known/*` request did not get 404, another program sent requests, more requests than
/// that arrived and ended in `failed` (it is counted in the evidence), the CLI names an outside reason ([`outside_reason`]:
/// an expired login also ends a CLI before init), there is no init (the report of the failed server is in it, and it
/// follows the prompt: spec 11 decision 55) or no successful result (the turn was then cut short, and the watch with
/// it), the watch was cut short (the CLI exited or closed its stdout before its time was over: `watch_complete`), the
/// CLI did not end with status 0 after stdin was closed, or init shows another status than `failed` (a `pending`
/// server may still retry). A variant is clean when init shows the server `failed`, the turn succeeded, the watch ran
/// to its end and the CLI ended with status 0; the runner keeps stdin open and watches for
/// [`super::plan::PM2_OBSERVE_MS`] after init, so a loop that starts later is in the log. Two clean variants pass (Codex
/// and agy: PX-10, PA-10). Evidence: request paths and statuses, the init `mcp_servers` entry, `mcp_server_errors`.
pub fn pm_2(run: &ProbeRun, inputs: &CheckInputs<'_>) -> Verdict {
    let mut r = Report::of(run, inputs);
    let mut statuses = Vec::new();
    for (variant, expected) in [("wrong-token", 401), ("forbidden", 403)] {
        match run.variant(variant) {
            Some(c) => statuses.push(pm2_variant(&mut r, c, expected)),
            None => {
                r.add(variant, "variant did not run", "");
                statuses.push(Status::NeedsHuman);
            }
        }
    }
    match combine(statuses) {
        Status::Pass => r.finish(
            Status::Pass,
            "claude fails cleanly on 401 and 403 (no OAuth loop, server failed)",
        ),
        Status::Fail => r.refuted("claude connected or looped after 401/403 (see evidence)"),
        Status::NeedsHuman => r.finish(
            Status::NeedsHuman,
            "claude 401/403 behaviour recorded; not decidable automatically",
        ),
    }
}

/// Records PR-16-01's items for one capture's log; returns whether a `tools/call` arrived.
fn record_exchange_items(r: &mut Report, prefix: &str, c: &Capture) -> bool {
    let log = &c.server_log;
    record_protocol(r, prefix, c);
    let source = r.src(c, crate::probes::run::capture::files::SERVER, None);
    let first = log
        .iter()
        .find(|e| e.dir == Direction::C2s && rpc_method(e).is_some())
        .and_then(rpc_method)
        .unwrap_or("none");
    r.add(
        &format!("{prefix} first JSON-RPC method"),
        format!(
            "{first} (server/discover first: {})",
            first == "server/discover"
        ),
        source.clone(),
    );
    for header in ["mcp-method", "mcp-name"] {
        r.add(
            &format!("{prefix} {header} header"),
            join(header_values(log, header)),
            source.clone(),
        );
    }
    r.add(
        &format!("{prefix} request header names"),
        join(header_names(log)),
        source.clone(),
    );
    let meta = meta_keys(log);
    r.add(
        &format!("{prefix} _meta keys"),
        join(meta.iter().map(|(m, keys)| {
            format!(
                "{m}: {}",
                keys.iter().cloned().collect::<Vec<_>>().join(" ")
            )
        })),
        source.clone(),
    );
    let calls = requests_with_method(log, "tools/call");
    let progress = calls
        .iter()
        .filter(|e| e.body.pointer("/params/_meta/progressToken").is_some())
        .count();
    r.add(
        &format!("{prefix} tools/call"),
        format!(
            "{} call(s), {progress} with _meta.progressToken",
            calls.len()
        ),
        source,
    );
    !calls.is_empty()
}

/// PR-16-01: Claude 2.1.332's HTTP exchange from start to one `tools/call` (PC-1's log): does it
/// send `server/discover` first; negotiated revision; `MCP-Protocol-Version`, `Mcp-Method`,
/// `Mcp-Name` headers; `_meta` keys including any per-call tool-use id and `progressToken`.
///
/// NeedsHuman (a recording for spec 16 §3 and §7.4 step 5). Fail only when PC-1's turn started with `daromadar`
/// connected, called `probe_echo` and succeeded, the server answered no request with an error, and the exchange
/// in the server log never reached `tools/call` (or no request arrived at all). A turn that ended for an
/// outside reason (a login, plan-limit or API error), that has no `system/init` or no successful result, whose
/// client had no connection, or whose model did not call the tool says nothing about the exchange: NeedsHuman.
/// Evidence: the request sequence (methods, statuses), header names and the version values, `_meta` key names.
pub fn pr_16_01(run: &ProbeRun, inputs: &CheckInputs<'_>) -> Verdict {
    let mut r = Report::of(run, inputs);
    let Some(c) = inputs.runs.get("PC-1").and_then(main_capture) else {
        return r.finish(Status::NeedsHuman, "no PC-1 capture: run PC-1 first");
    };
    r.rests_on(c);
    let s = Stream::parse(&c.stdout);
    let connected = s
        .init()
        .is_some_and(|i| stream::daromadar_connected(&i.value));
    let server_error = c
        .server_log
        .iter()
        .filter(|e| e.dir == Direction::C2s)
        .any(|e| server_error_to(&c.server_log, e));
    let undecided = outside_reason(c, &s)
        .or_else(|| s.init().is_none().then(|| "no system/init".to_owned()))
        .or_else(|| (!turn_succeeded(&s)).then(|| "no successful result".to_owned()))
        .or_else(|| {
            (!connected).then(|| "system/init does not show the server connected".to_owned())
        })
        .or_else(|| {
            server_error.then(|| "the probe server answered a request with an error".to_owned())
        })
        .or_else(|| {
            s.daromadar_tool_uses(PROBE_ECHO)
                .is_empty()
                .then(|| "the model did not call probe_echo".to_owned())
        });
    let judge = |r: Report, what: &str| match undecided {
        Some(why) => r.finish(Status::NeedsHuman, format!("{what}, but {why}")),
        None => r.finish(Status::Fail, what),
    };
    if c.server_log.is_empty() {
        r.add_exit(c);
        return judge(r, "PC-1's client sent no request to the probe server");
    }
    if record_exchange_items(&mut r, "claude", c) {
        let revision = served_revision(&c.server_log).unwrap_or_else(|| "none".to_owned());
        return r.finish(
            Status::NeedsHuman,
            format!("claude exchange recorded (revision {revision}); owner reads the _meta keys and headers"),
        );
    }
    judge(r, "claude's exchange never reached tools/call")
}

/// PR-16-01b: Claude with `MCP_SDK_GENERATION=v1`: the `initialize` version sent.
///
/// Whether the client accepted the answer is read from the server log (`notifications/initialized` or
/// `tools/list` after the `initialize` was answered), because `system/init` may come only after the
/// first stdin line (P-CL-01 is open) and this run writes none; an init that shows `daromadar`
/// connected counts too. Pass when an `initialize` arrived, was answered, and the client accepted:
/// its `protocolVersion` is served (spec 16 §3.2), or it accepted the 2025-11-25 fallback. Fail when the
/// version is not served, the server answered within `MAX_INITIALIZE_MS`, the client sent nothing more, and
/// init shows the server `failed` within the wait, or the CLI ended by itself with status 0 and without a
/// word. NeedsHuman otherwise, with the version sent in the summary: in particular when the CLI names an
/// outside reason ([`outside_reason`]), crashed, or ended with an error of its own, and when a
/// `server/discover` request or a 2026-07-28 header shows that the v2 runtime was in force (only that one sends
/// them [research: mcp Q1b]), so that the variant did not ask its question.
/// Evidence: the version, the exchange, init `mcp_servers`.
pub fn pr_16_01b(run: &ProbeRun, inputs: &CheckInputs<'_>) -> Verdict {
    let mut r = Report::of(run, inputs);
    let Some(c) = main_capture(run) else {
        return r.finish(Status::NeedsHuman, "no capture: the probe did not run");
    };
    record_protocol(&mut r, "claude v1", c);
    let s = Stream::parse(&c.stdout);
    let connected = s
        .init()
        .is_some_and(|i| stream::daromadar_connected(&i.value));
    if let Some(init) = s.init() {
        let src = r.stdout_src(c, init.line);
        r.add(
            "init.mcp_servers",
            join(
                stream::mcp_server_states(&init.value)
                    .into_iter()
                    .map(|(n, st)| format!("{n}={st}")),
            ),
            src,
        );
    } else {
        r.add_exit(c);
        r.add_stderr_head(c);
    }
    let Some((sent, answered, _)) = initializes(&c.server_log).into_iter().next() else {
        return r.finish(
            Status::NeedsHuman,
            "no initialize arrived with MCP_SDK_GENERATION=v1 (see exchange)",
        );
    };
    let log = &c.server_log;
    let served = PROTOCOL_VERSIONS.contains(&sent.as_str());
    let answered_seq = requests_with_method(log, "initialize")
        .first()
        .and_then(|req| response_to(log, req.seq))
        .filter(|_| answered.is_some())
        .map(|resp| resp.seq);
    let later: Vec<&str> = log
        .iter()
        .filter(|e| e.dir == Direction::C2s && answered_seq.is_some_and(|seq| e.seq > seq))
        .map(|e| rpc_method(e).unwrap_or("-"))
        .collect();
    let accepted = connected
        || later
            .iter()
            .any(|m| *m == "notifications/initialized" || *m == "tools/list");
    let server_failed = s.init().is_some_and(|i| {
        stream::mcp_server_states(&i.value)
            .iter()
            .any(|(name, status)| name == "daromadar" && status == "failed")
    });
    let silent = c.stderr.trim().is_empty() && s.non_json_lines.is_empty();
    let ended_by_itself =
        c.exit.is_some_and(|e| e.code == Some(0)) && c.signals.is_empty() && silent;
    let in_time = requests_with_method(log, "initialize")
        .first()
        .and_then(|req| response_to(log, req.seq).map(|resp| resp.t_ms - req.t_ms))
        .is_some_and(|ms| ms <= MAX_INITIALIZE_MS);
    let src = r.src(c, crate::probes::run::capture::files::SERVER, None);
    r.add(
        "initialize answered in time",
        in_time.to_string(),
        src.clone(),
    );
    r.add("requests after the initialize answer", join(&later), src);
    let answer = answered.unwrap_or_else(|| "none".to_owned());
    let v2 = !requests_with_method(log, "server/discover").is_empty()
        || header_values(log, "mcp-protocol-version").contains(MODERN_VERSION);
    if v2 {
        r.finish(
            Status::NeedsHuman,
            format!(
                "the v2 runtime answered: MCP_SDK_GENERATION=v1 was not in force (initialize {sent}, answered {answer})"
            ),
        )
    } else if let Some(why) = outside_reason(c, &s) {
        r.finish(
            Status::NeedsHuman,
            format!("v1 sends initialize {sent} (served: {served}, answered {answer}); {why}"),
        )
    } else if accepted && answered_seq.is_some() {
        r.finish(
            Status::Pass,
            if served {
                format!("v1 sends initialize {sent} (served, answered {answer})")
            } else {
                format!("v1 sends initialize {sent} (not served; accepted fallback {answer})")
            },
        )
    } else if !served
        && answered_seq.is_some()
        && later.is_empty()
        && in_time
        && !c.timed_out
        && (server_failed || ended_by_itself)
    {
        r.finish(
            Status::Fail,
            format!("v1 sends initialize {sent} (not served, answered {answer}) and gave up"),
        )
    } else {
        r.finish(
            Status::NeedsHuman,
            format!(
                "v1 sends initialize {sent} (served: {served}, answered {answer}); acceptance not shown"
            ),
        )
    }
}

/// A recording of another client's exchange (PR-16-02, PR-16-03), or "no <client> capture".
fn other_client(run: &ProbeRun, inputs: &CheckInputs<'_>, client: &str, id: &str) -> Verdict {
    let mut r = Report::of(run, inputs);
    let captures: Vec<&Capture> = inputs
        .runs
        .get(id)
        .map(|x| x.captures.iter().collect())
        .unwrap_or_default();
    if captures.is_empty() {
        return r.finish(
            Status::NeedsHuman,
            format!("no {client} capture ({id}): group runs before M6"),
        );
    }
    for c in captures {
        let prefix = format!("{client} {}", c.variant);
        record_exchange_items(&mut r, &prefix, c);
    }
    r.finish(
        Status::NeedsHuman,
        format!("{client} exchange recorded from {id}; owner reads it"),
    )
}

/// PR-16-02: Codex 0.172.0 `exec` exchange (from PX-3's log). NeedsHuman "no codex capture" until
/// group X runs; then a NeedsHuman recording of the PR-16-01 items (the 401 and 90 s questions are
/// read by the owner, or by group X's own checks).
pub fn pr_16_02(run: &ProbeRun, inputs: &CheckInputs<'_>) -> Verdict {
    other_client(run, inputs, "codex", "PX-3")
}

/// PR-16-03: agy 1.5.18 exchange (from PA-3's log). NeedsHuman "no agy capture" until group A
/// runs; then a NeedsHuman recording of the PR-16-01 items.
pub fn pr_16_03(run: &ProbeRun, inputs: &CheckInputs<'_>) -> Verdict {
    other_client(run, inputs, "agy", "PA-3")
}

/// PR-16-04: a 90 s SSE `probe_sleep` call with the generated `timeout` succeeds; does a keep-alive
/// comment or SSE header count as the first byte or as idle activity.
///
/// Fail when the client gave up ([`gave_up`]) on the 90 s call over a stream that the server opened
/// ([`SseMechanism`]), and the turn then ended with a success: a `notifications/cancelled` for the call before
/// its response, or an error `tool_result` although the server's own answer was not an error. A failed turn
/// for another reason (plan limit, overload, login, the server's `INVALID_ARGUMENTS`) is NeedsHuman (such a
/// turn takes its running call with it), and so are a call of another duration, a call for which the log shows
/// no attempt at a stream (spec 11 decision 53: without an attempt there is no answer), and a give-up on a
/// stream that was opened with a notification no client knows ([`SseMechanism::Notification`]): the
/// notification itself may be the reason. Otherwise NeedsHuman: the
/// server may have answered in JSON, or have opened the stream only with the result, and even a
/// completed SSE call does not show whether a keep-alive counted as the first byte (the log drops
/// comments, and the 600 s timeout covers 90 s either way), so the second half of the question stays
/// open. Evidence: the mechanism and when the response head went out, duration, status, the model's
/// `tool_result`, the result subtype.
pub fn pr_16_04(run: &ProbeRun, inputs: &CheckInputs<'_>) -> Verdict {
    let mut r = Report::of(run, inputs);
    let Some(c) = main_capture(run) else {
        return r.finish(Status::NeedsHuman, "no capture: the probe did not run");
    };
    let log = &c.server_log;
    let calls = tool_calls(log, PROBE_SLEEP);
    let seconds_of = |e: &LogEntry| {
        e.body
            .pointer("/params/arguments/seconds")
            .and_then(Value::as_u64)
    };
    let index = calls
        .iter()
        .position(|e| seconds_of(e) == Some(PR_16_04_SECONDS))
        .unwrap_or(0);
    let Some(call) = calls.get(index) else {
        r.add_exit(c);
        return r.finish(Status::NeedsHuman, "no probe_sleep call reached the server");
    };
    let outcome = call_outcome(log, call);
    let src = r.server_src(c, outcome.request_line);
    r.add(
        "probe_sleep arguments",
        compact(&outcome.arguments),
        src.clone(),
    );
    r.add("probe_sleep response", outcome.describe(), src.clone());
    r.add(
        "stream mechanism",
        format!(
            "{:?}, response head after {:?} ms, streamed: {}",
            outcome.sse, outcome.head_ms, outcome.stream
        ),
        src.clone(),
    );
    let s = Stream::parse(&c.stdout);
    let tool_result = result_of_call(&s, PROBE_SLEEP, index, calls.len());
    if let Some(tr) = &tool_result {
        let src = r.stdout_src(c, tr.line);
        r.add(
            "tool_result",
            format!("is_error={} text={}", tr.is_error, tr.text),
            src,
        );
    }
    let result = s.first_result();
    if let Some(res) = result {
        let src = r.stdout_src(c, res.line);
        r.add("result", stream::result_class(&res.value), src);
    }
    let quit = gave_up(
        c,
        &outcome,
        tool_result.as_ref().is_some_and(|t| t.is_error),
    );
    r.add("gave up before the answer", format!("{quit:?}"), src);
    let completed = outcome.succeeded()
        && outcome.duration_ms.is_some_and(|d| d >= 89_000)
        && tool_result.as_ref().is_some_and(|t| !t.is_error)
        && result.is_some_and(|x| stream::result_success(&x.value));
    if let Some(why) = outside_reason(c, &s) {
        r.finish(Status::NeedsHuman, why)
    } else if seconds_of(call) != Some(PR_16_04_SECONDS) {
        r.finish(
            Status::NeedsHuman,
            format!(
                "the model asked for {}, not {PR_16_04_SECONDS} s",
                compact(&outcome.arguments)
            ),
        )
    } else if quit == GaveUp::Client && outcome.sse.is_none() {
        r.finish(
            Status::NeedsHuman,
            format!(
                "claude gave up, but the log shows no attempt to open a stream ({})",
                outcome.describe()
            ),
        )
    } else if quit == GaveUp::Client && outcome.sse == Some(SseMechanism::Notification) {
        r.finish(
            Status::NeedsHuman,
            format!(
                "claude gave up on a stream opened with an unknown notification ({})",
                outcome.describe()
            ),
        )
    } else if quit == GaveUp::Client && turn_succeeded(&s) {
        r.finish(
            Status::Fail,
            format!("claude gave up on the long call ({})", outcome.describe()),
        )
    } else if !outcome.stream && outcome.status.is_some() {
        r.finish(
            Status::NeedsHuman,
            format!(
                "server answered in JSON, not SSE (tried: {:?}; {}); see PR-16-06b",
                outcome.sse,
                outcome.describe()
            ),
        )
    } else if completed && outcome.head_ms.is_some_and(|ms| ms < 30_000) {
        r.finish(
            Status::NeedsHuman,
            "90 s SSE call completed; whether a keep-alive counts as first byte stays open",
        )
    } else if completed {
        r.finish(
            Status::NeedsHuman,
            format!(
                "90 s call completed over SSE, but the stream opened only after {:?} ms",
                outcome.head_ms
            ),
        )
    } else {
        r.finish(
            Status::NeedsHuman,
            format!("incomplete: {}", outcome.describe()),
        )
    }
}

/// The `discover` / modern `tools/list` cache fields of spec 16 §3.3.
const MODERN_TTL_MS: u64 = 3_600_000;

/// One judged self-test fact: the §2.5 item letter, whether it matches spec 16, what was seen.
type StepFact = (char, Option<bool>, String);

/// Whether a value (or any value nested in it) is an array holding every served revision.
fn lists_served_versions(value: &Value) -> bool {
    match value {
        Value::Array(items) => {
            PROTOCOL_VERSIONS
                .iter()
                .all(|v| items.iter().any(|i| i.as_str() == Some(v)))
                || items.iter().any(lists_served_versions)
        }
        Value::Object(map) => map.values().any(lists_served_versions),
        _ => false,
    }
}

/// `resultType`, `ttlMs` and `cacheScope` as spec 16 §3.3 states them.
fn modern_cache_fields_ok(result: &Value) -> bool {
    result.get("resultType").and_then(Value::as_str) == Some("complete")
        && result.get("ttlMs").and_then(Value::as_u64) == Some(MODERN_TTL_MS)
        && result.get("cacheScope").and_then(Value::as_str) == Some("private")
}

/// The tool names of a `tools/list` result in catalog order, without `nextCursor`.
fn catalog_ok(result: &Value) -> bool {
    let names: Vec<&str> = result
        .get("tools")
        .and_then(Value::as_array)
        .map(|t| {
            t.iter()
                .filter_map(|x| x.get("name").and_then(Value::as_str))
                .collect()
        })
        .unwrap_or_default();
    let expected: Vec<&str> = TOOLS.iter().map(|t| t.name).collect();
    names == expected && result.get("nextCursor").is_none()
}

/// The §2.5 item that a self-test step belongs to, when it has no answer.
fn item_of_step(step: &str) -> char {
    match step {
        s if s.starts_with("modern") => 'd',
        "sse-forced-sleep" | "sse-forced-modern" => 'b',
        "sse-closed-early" => 'e',
        "legacy-tools-list" | "legacy-tools-call-echo" => 'a',
        _ => 'c',
    }
}

/// Judges one self-test exchange against spec 16 §3 (and §2.5's items). `log` is the server's own
/// slice, needed for item (e).
fn judge_exchange(x: &Exchange, log: &[LogEntry]) -> Vec<StepFact> {
    let reply = x.reply();
    let result = reply.and_then(|r| r.get("result"));
    let code = reply
        .and_then(|r| r.pointer("/error/code"))
        .and_then(Value::as_i64);
    let version = result
        .and_then(|r| r.get("protocolVersion"))
        .and_then(Value::as_str)
        .unwrap_or("none")
        .to_owned();
    let json_200 = x.status == Some(200) && x.content_type().starts_with("application/json");
    let seen = format!(
        "{} {}{}",
        x.status
            .map_or_else(|| "none".to_owned(), |s| s.to_string()),
        if x.content_type().is_empty() {
            "-"
        } else {
            x.content_type()
        },
        code.map_or_else(String::new, |c| format!(" error {c}")),
    );
    let error_is = |status: u16, expected: i64| x.status == Some(status) && code == Some(expected);
    // 401 and 403 are the perimeter's answers: rmcp never saw the request.
    let refused = match x.status {
        None => Some("no status"),
        Some(401 | 403) => Some("the probe server's perimeter refused it"),
        Some(_) => None,
    };
    if let Some(error) = x.error.as_deref().or(refused) {
        let item = item_of_step(&x.step);
        if item != 'e' {
            return vec![(item, None, format!("exchange failed: {error}"))];
        }
    }
    match x.step.as_str() {
        "legacy-initialize-2025-06-18" => vec![
            ('a', Some(json_200), seen),
            (
                'c',
                Some(version == "2025-06-18"),
                format!("answered {version}"),
            ),
        ],
        "legacy-initialize-2025-11-25" => {
            vec![(
                'c',
                Some(version == "2025-11-25"),
                format!("answered {version}"),
            )]
        }
        "legacy-initialize-unknown" => vec![(
            'c',
            Some(version == crate::probes::server::LATEST_LEGACY_VERSION),
            format!("unknown version answered {version}"),
        )],
        "legacy-tools-list" => vec![(
            'a',
            Some(json_200 && result.is_some_and(catalog_ok)),
            format!("{seen}; catalog order: {}", result.is_some_and(catalog_ok)),
        )],
        "legacy-tools-call-echo" => vec![(
            'a',
            Some(json_200 && result.and_then(|r| r.get("isError")) == Some(&Value::Bool(false))),
            seen,
        )],
        "legacy-unsupported-header" => vec![('c', Some(error_is(400, -32600)), seen)],
        "modern-discover" => {
            let ok = x.status == Some(200)
                && result.is_some_and(modern_cache_fields_ok)
                && result.is_some_and(lists_served_versions);
            let keys = result
                .and_then(Value::as_object)
                .map(|m| m.keys().cloned().collect::<Vec<_>>().join(" "))
                .unwrap_or_default();
            vec![('d', Some(ok), format!("{seen}; result keys: {keys}"))]
        }
        "modern-header-mismatch" | "modern-method-mismatch" | "modern-name-mismatch" => {
            vec![('d', Some(error_is(400, -32020)), seen)]
        }
        "modern-unsupported-version" => vec![('d', Some(error_is(400, -32022)), seen)],
        "modern-tools-list" => vec![(
            'd',
            Some(
                x.status == Some(200)
                    && result.is_some_and(modern_cache_fields_ok)
                    && result.is_some_and(catalog_ok),
            ),
            seen,
        )],
        "sse-forced-sleep" | "sse-forced-modern" => {
            let done = result.and_then(|r| r.get("isError")) == Some(&Value::Bool(false));
            let streamed = x.stream && x.content_type().starts_with("text/event-stream");
            let id = x.request.pointer("/body/id").cloned();
            let tried = requests_with_method(log, "tools/call")
                .into_iter()
                .find(|e| e.body.get("id") == id.as_ref())
                .and_then(|req| call_outcome(log, req).sse);
            // Forced = the response started well before the tool had its result.
            let early = x
                .head_ms
                .map(|ms| ms + 500 <= SSE_SLEEP_SECONDS.saturating_mul(1000));
            let tried_text = match tried {
                Some(SseMechanism::Progress) => "progress notification",
                Some(SseMechanism::ServiceMode) => "json_response = false",
                Some(SseMechanism::Notification) => "open notification",
                None => "nothing",
            };
            let ok = match (tried, early) {
                (None, _) | (_, None) => None,
                (Some(_), Some(early)) => Some(streamed && done && early),
            };
            let mut facts = vec![(
                'b',
                ok,
                format!(
                    "{seen}; stream: {streamed}, head after {:?} ms (tried: {tried_text})",
                    x.head_ms
                ),
            )];
            if x.step == "sse-forced-modern" {
                // spec 16 §3.3: the result of a modern `tools/call` carries it.
                let kind = result.map(|r| r.get("resultType").and_then(Value::as_str));
                facts.push((
                    'd',
                    kind.map(|kind| kind == Some("complete")),
                    format!(
                        "resultType of the modern tools/call: {}",
                        kind.flatten().unwrap_or("none")
                    ),
                ));
            }
            facts
        }
        "sse-closed-early" => {
            let id = x
                .request
                .pointer("/body/id")
                .cloned()
                .unwrap_or(Value::Null);
            let answer = requests_with_method(log, "tools/call")
                .into_iter()
                .find(|e| e.body.get("id") == Some(&id))
                .map(|req| call_outcome(log, req).text);
            let fired = match answer.as_deref() {
                Some(text) if text.starts_with(SLEEP_CANCELLED) => Some(true),
                Some(text) if text.starts_with(SLEEP_DONE) => Some(false),
                _ => None,
            };
            // A recording, not a requirement: spec 16 §8.1 does not rely on it either way.
            vec![(
                'e',
                fired.map(|_| true),
                match fired {
                    Some(true) => "handler cancellation token fired on SSE close".to_owned(),
                    Some(false) => "handler ran to completion after SSE close".to_owned(),
                    None => "the server log does not show how the handler ended".to_owned(),
                },
            )]
        }
        _ => Vec::new(),
    }
}

/// PR-16-06: rmcp 3.12.0 items (a)–(e) of spec 16 §2.5, judged from the runner's raw
/// self-test `exchange` records (and the server's own log slice for (e)).
///
/// Against spec 16 §3: (a) `initialize`, `tools/list` and a fast `tools/call` answer 200
/// `application/json` (catalog order, no `nextCursor`); (c) legacy `initialize` echoes 2025-06-18
/// and 2025-11-25, answers 2025-11-25 to an unknown version, and an unsupported
/// `MCP-Protocol-Version` header gets 400 `-32600`; (d) 2026-07-28 `server/discover` returns
/// `resultType: "complete"`, `ttlMs: 3600000`, `cacheScope: "private"` and the served versions,
/// header, method and name mismatches get 400 `-32020`, an unsupported modern version 400
/// `-32022`, modern `tools/list` carries the cache fields, and the result of the modern `tools/call` has
/// `resultType: "complete"` (§3.3). Fail when any (a), (c) or (d) step
/// deviates (each deviation becomes `RmcpServer` wrapper work, spec 16 §2.5). (b) whether a handler
/// can force SSE before it has anything to send and (e) whether the handler's cancellation token
/// fires when an SSE stream closes are recorded answers: spec 16 has a fallback for (b) (§3.5:
/// answer in JSON) and does not rely on (e) (§8.1), so (b) not forced is NeedsHuman, never Fail. (b) is
/// an answer only when the server tried a mechanism ([`SseMechanism`], in its log) for a request
/// without a `progressToken`, once as a legacy and once as a modern request; a step for which nothing
/// was tried is undecided. "Forced" means the response started while the tool still slept.
/// NeedsHuman also when a step of [`selftest::steps`] is missing (the summary names it), failed, has no status or was
/// refused by the probe server's own
/// perimeter (401, 403), or (e) cannot be read; Pass otherwise, with the (b) and (e) answers in the summary.
pub fn pr_16_06(run: &ProbeRun, inputs: &CheckInputs<'_>) -> Verdict {
    let mut r = Report::of(run, inputs);
    let Some(c) = main_capture(run) else {
        return r.finish(Status::NeedsHuman, "no capture: the self-test did not run");
    };
    let mut facts: BTreeMap<char, Vec<(Option<bool>, String)>> = BTreeMap::new();
    let mut judged: BTreeSet<String> = BTreeSet::new();
    for (line, record) in records(c) {
        let Record::Exchange(x) = record else {
            continue;
        };
        let src = r.stdout_src(c, line);
        for (item, ok, seen) in judge_exchange(&x, &c.server_log) {
            let mark = match ok {
                Some(true) => "ok",
                Some(false) => "DEVIATES",
                None => "undecided",
            };
            r.add(
                &format!("({item}) {}", x.step),
                format!("{mark}: {seen}"),
                src.clone(),
            );
            facts.entry(item).or_default().push((ok, seen));
            judged.insert(x.step.clone());
        }
    }
    let has = |item: char, want: Option<bool>| {
        facts
            .get(&item)
            .is_some_and(|v| v.iter().any(|(ok, _)| *ok == want))
    };
    let deviations: Vec<String> = ['a', 'c', 'd']
        .into_iter()
        .filter(|i| has(*i, Some(false)))
        .map(String::from)
        .collect();
    let absent: Vec<&str> = selftest::steps()
        .iter()
        .map(|step| step.name)
        .filter(|name| !judged.contains(*name))
        .collect();
    let mut missing: BTreeSet<String> = ['a', 'b', 'c', 'd', 'e']
        .into_iter()
        .filter(|i| !facts.contains_key(i))
        .map(String::from)
        .collect();
    missing.extend(absent.iter().map(|step| item_of_step(step).to_string()));
    let undecided: Vec<String> = ['a', 'b', 'c', 'd', 'e']
        .into_iter()
        .filter(|i| has(*i, None))
        .map(String::from)
        .collect();
    let sse_forced = !has('b', Some(false)) && has('b', Some(true));
    let b_answer = facts.get(&'b').map_or_else(String::new, |v| {
        v.iter()
            .map(|(ok, seen)| {
                let tried = seen
                    .split_once("(tried: ")
                    .map_or("", |(_, rest)| rest.trim_end_matches(')'));
                format!(
                    "{} ({tried})",
                    if *ok == Some(true) {
                        "forced"
                    } else {
                        "not forced"
                    }
                )
            })
            .collect::<Vec<_>>()
            .join(", ")
    });
    let e_answer = facts
        .get(&'e')
        .and_then(|v| v.first())
        .map_or_else(|| "not observed".to_owned(), |(_, seen)| seen.clone());
    if !deviations.is_empty() {
        r.finish(
            Status::Fail,
            format!(
                "rmcp deviates from spec 16 §3 in item(s) {}: RmcpServer wrapper work; (b) SSE legacy, modern: {b_answer}; (e) {e_answer}",
                join(&deviations)
            ),
        )
    } else if !missing.is_empty() || !undecided.is_empty() {
        r.finish(
            Status::NeedsHuman,
            format!(
                "self-test incomplete (missing: {}{}; undecided: {})",
                join(&missing),
                if absent.is_empty() {
                    String::new()
                } else {
                    format!(" ({})", join(&absent))
                },
                join(&undecided)
            ),
        )
    } else if !sse_forced {
        r.finish(
            Status::NeedsHuman,
            format!("(a), (c), (d) as spec 16 §3; (b) SSE legacy, modern: {b_answer} (§3.5 JSON fallback?); (e) {e_answer}"),
        )
    } else {
        r.finish(
            Status::Pass,
            format!(
                "(a), (c), (d) as spec 16 §3; (b) SSE legacy, modern: {b_answer}; (e) {e_answer}"
            ),
        )
    }
}

/// Which views a text shows: `text` for the `text-view:` prefix of `probe_echo`'s text content,
/// `structured` for its structuredContent (the field `"view":"structured"`; the word alone, for example in an
/// error about structured content, is none).
fn views_in(text: &str) -> BTreeSet<&'static str> {
    let mut out = BTreeSet::new();
    if text.contains("text-view:") {
        out.insert("text");
    }
    let dense: String = text.chars().filter(|c| !c.is_whitespace()).collect();
    if dense.contains(r#""view":"structured""#) || dense.contains(r#"\"view\":\"structured\""#) {
        out.insert("structured");
    }
    out
}

/// PR-16-07: which view (text or structuredContent) Claude gives the model (Codex, agy: PX-10, PA-10).
///
/// From PC-1 and PC-6: `probe_echo` returns text `text-view: <t>` and structuredContent
/// `{"view":"structured",…}`. The `tool_result` blocks of the stream (what Claude handed the model) and the
/// model's reply are searched for either view. A call that failed gave the model no view: an error
/// `tool_result` is left out, and so is the reply of a turn that did not succeed or whose calls all failed.
/// Always NeedsHuman: the stream holds what the CLI reports of the `tool_result`, not the request it sent to
/// the model, so the owner reads the evidence. The summary holds the answer ("text" or "structured" when every
/// capture shows exactly the same one view).
pub fn pr_16_07(run: &ProbeRun, inputs: &CheckInputs<'_>) -> Verdict {
    let mut r = Report::of(run, inputs);
    let mut answers: BTreeSet<Vec<&'static str>> = BTreeSet::new();
    let mut seen = 0;
    for id in ["PC-1", "PC-6"] {
        let Some(c) = inputs.runs.get(id).and_then(main_capture) else {
            r.add(id, "no capture", "");
            continue;
        };
        seen += 1;
        let s = Stream::parse(&c.stdout);
        let mut views: BTreeSet<&'static str> = BTreeSet::new();
        let mut answered = false;
        for u in s.daromadar_tool_uses(PROBE_ECHO) {
            if let Some(tr) = s.tool_result_for(&u.id).filter(|tr| !tr.is_error) {
                answered = true;
                let found = views_in(&tr.text);
                let src = r.stdout_src(c, tr.line);
                r.add(
                    &format!("{id} tool_result view"),
                    join(found.iter().copied()),
                    src,
                );
                views.extend(found);
            }
        }
        if let Some(res) = s.first_result().filter(|_| answered && turn_succeeded(&s)) {
            let found = views_in(stream::str_of(&res.value, "result"));
            let src = r.stdout_src(c, res.line);
            r.add(
                &format!("{id} reply view"),
                join(found.iter().copied()),
                src,
            );
            views.extend(found);
        }
        answers.insert(views.into_iter().collect());
    }
    let only: Option<&Vec<&'static str>> = (answers.len() == 1)
        .then(|| answers.iter().next())
        .flatten()
        .filter(|v| v.len() == 1);
    match only {
        Some(view) if seen > 0 => r.finish(
            Status::NeedsHuman,
            format!(
                "claude gives the model the {} view, by its stream; owner confirms",
                view.join("")
            ),
        ),
        _ => r.finish(
            Status::NeedsHuman,
            "view not unambiguous across PC-1 and PC-6 (see evidence)",
        ),
    }
}

/// The JSON Schema keywords the probe tools use (from [`TOOLS`]).
fn probe_schema_keywords() -> BTreeSet<String> {
    fn walk(value: &Value, out: &mut BTreeSet<String>) {
        if let Value::Object(map) = value {
            for (k, v) in map {
                if k == "properties" {
                    if let Value::Object(props) = v {
                        out.insert(k.clone());
                        props.values().for_each(|p| walk(p, out));
                    }
                } else {
                    out.insert(k.clone());
                    walk(v, out);
                }
            }
        }
    }
    let mut out = BTreeSet::new();
    for tool in TOOLS {
        if let Ok(schema) = serde_json::from_str::<Value>(tool.input_schema) {
            walk(&schema, &mut out);
        }
    }
    out
}

/// The tools that the server listed in its successful `tools/list` answers of a log slice (bare names, in order,
/// each once).
fn listed_tools(log: &[LogEntry]) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for request in requests_with_method(log, "tools/list") {
        let id = request.body.get("id").cloned().unwrap_or(Value::Null);
        let Some(response) = response_to(log, request.seq).filter(|r| r.status == Some(200)) else {
            continue;
        };
        let tools = rpc_reply(response, &id)
            .and_then(|reply| reply.pointer("/result/tools"))
            .and_then(Value::as_array);
        for name in tools
            .into_iter()
            .flatten()
            .filter_map(|t| t.get("name").and_then(Value::as_str))
        {
            if !out.iter().any(|seen| seen == name) {
                out.push(name.to_owned());
            }
        }
    }
    out
}

/// Whether a text of the CLI or the API names a schema or a tool: the word `schema` (`input_schema`, `JSON schema`,
/// every `probe_schema_` tool), or a tool by its place in the API request (`tools.20`, `tools[20]`).
fn names_a_schema(text: &str) -> bool {
    let lower = text.to_ascii_lowercase();
    lower.contains("schema")
        || ["tools.", "tools["].iter().any(|start| {
            lower
                .match_indices(start)
                .any(|(at, m)| lower[at + m.len()..].starts_with(|c: char| c.is_ascii_digit()))
        })
}

/// Where the CLI or the API said that it refused a schema, and the text: an error result, `mcp_server_errors` or a
/// server entry of `system/init`, stderr, or a stdout line that is not JSON ([`names_a_schema`]).
fn schema_refusal(c: &Capture, s: &Stream) -> Option<(&'static str, String)> {
    if let Some(result) = s
        .first_result()
        .filter(|r| !stream::result_success(&r.value))
    {
        for key in ["result", "errors"] {
            let text = match result.value.get(key) {
                Some(Value::String(text)) => text.clone(),
                Some(other) if !other.is_null() => compact(other),
                _ => continue,
            };
            if names_a_schema(&text) {
                return Some(("the error result", text));
            }
        }
    }
    if let Some(init) = s.init() {
        for key in ["mcp_server_errors", "mcp_servers"] {
            let text = init.value.get(key).map(compact).unwrap_or_default();
            if names_a_schema(&text) {
                return Some(("system/init", text));
            }
        }
    }
    let other = s
        .non_json_lines
        .iter()
        .filter_map(|n| n.checked_sub(1).and_then(|i| c.stdout.get(i)));
    c.stderr
        .lines()
        .map(|l| ("stderr", l))
        .chain(other.map(|l| ("stdout", l.as_str())))
        .find(|(_, l)| names_a_schema(l))
        .map(|(source, l)| (source, l.to_owned()))
}

/// Why a PR-16-08 turn failed for a reason that has nothing to do with a schema: a login, a limit, an overload, a
/// retry, or the network. A request that the API refused for what it holds (another 4xx status, an
/// `invalid_request` error) is not one: that can be the answer. A turn that succeeded has no such reason.
fn not_about_schemas(c: &Capture, s: &Stream) -> Option<String> {
    if turn_succeeded(s) {
        return None;
    }
    for m in &s.messages {
        let why = match &m.kind {
            stream::Kind::Result => match m.value.get("api_error_status").and_then(Value::as_i64) {
                Some(401 | 403) => Some("an authentication error"),
                Some(429) => Some("a quota or rate limit"),
                Some(500..=599) => Some("an API overload or outage"),
                _ => None,
            },
            stream::Kind::Assistant => match stream::str_of(&m.value, "error") {
                "" | "invalid_request" => None,
                _ => Some("an API error of the model's message"),
            },
            stream::Kind::RateLimitEvent => {
                let status = m
                    .value
                    .pointer("/rate_limit_info/status")
                    .or_else(|| m.value.get("status"));
                (status.and_then(Value::as_str) == Some("rejected"))
                    .then_some("a quota or rate limit")
            }
            stream::Kind::System(sub) if sub == "api_retry" => Some("an API retry"),
            _ => None,
        };
        if let Some(why) = why {
            return Some(format!("turn not completed: {why}"));
        }
    }
    // The generic "API error" of a refused request is no outside reason here; a login, a limit or the network is.
    let outside =
        |text: &str| stream::outside_words(&text.to_ascii_lowercase().replace("api error", ""));
    let result_text = s.first_result().map(|r| {
        ["result", "errors"]
            .iter()
            .filter_map(|key| r.value.get(*key))
            .map(compact)
            .collect::<Vec<_>>()
            .join(" ")
    });
    let other = s
        .non_json_lines
        .iter()
        .filter_map(|n| n.checked_sub(1).and_then(|i| c.stdout.get(i)));
    let said = result_text
        .iter()
        .map(String::as_str)
        .chain([c.stderr.as_str()])
        .chain(other.map(String::as_str))
        .any(outside);
    said.then(|| {
        "turn not completed: the CLI names a login, plan-limit or network problem".to_owned()
    })
}

/// PC-1's reading of the four probe tools (the derived reading PR-16-08 had before it got a turn of its own): which
/// of them are missing from PC-1's `init.tools`, and `mcp_server_errors`. Evidence only.
fn pc1_reading(r: &mut Report, inputs: &CheckInputs<'_>) {
    r.add("probe schema keywords", join(probe_schema_keywords()), "");
    let Some(c) = inputs.runs.get("PC-1").and_then(main_capture) else {
        return;
    };
    let s = Stream::parse(&c.stdout);
    let Some(init) = s.init() else {
        return;
    };
    let tools = stream::init_tools(&init.value);
    let missing: Vec<&str> = TOOLS
        .iter()
        .map(|t| t.name)
        .filter(|name| {
            !tools
                .iter()
                .any(|t| t == &format!("{}{name}", stream::DAROMADAR_TOOL_PREFIX))
        })
        .collect();
    let src = r.stdout_src(c, init.line);
    r.add(
        "PC-1: probe tools missing from init.tools",
        join(&missing),
        src.clone(),
    );
    if let Some(errors) = init.value.get("mcp_server_errors") {
        r.add("PC-1: init.mcp_server_errors", compact(errors), src);
    }
}

/// Whether one asked-for call of PR-16-08 carries its argument in the form that tries the keyword: a non-empty
/// object for `propertyNames`, a string for `format`.
fn carries(arguments: &Value, argument: &str, keyword: &str) -> bool {
    let value = arguments.get(argument);
    if keyword == "propertyNames" {
        value
            .and_then(Value::as_object)
            .is_some_and(|o| !o.is_empty())
    } else {
        value.is_some_and(Value::is_string)
    }
}

/// PR-16-08: Claude accepts every published schema (spec 16 §5.3, §5.4), in particular `propertyNames` and `format`
/// (Codex and agy: PX-10, PA-10).
///
/// A turn of its own (spec 11 decision 59): the server also offers the schema tools ([`schemas`]), one per tool of
/// spec 16 §5.4 with the published input schema, and the prompt asks for one call of each tool of
/// [`plan::PR_16_08_CALLS`](super::plan::PR_16_08_CALLS). Pass: the server listed every schema tool,
/// `system/init` shows `daromadar` connected and lists every tool the server listed, the turn ended with a success
/// result and exit status 0, and each asked-for call reached the server with its argument ([`carries`]). Fail (only
/// when the server offered every schema tool): a tool that the server listed is missing from an init that shows
/// `daromadar` connected (init and the log prove it, however the turn ended), or the CLI or the API refused a schema
/// ([`schema_refusal`]) and nothing else explains the failure ([`not_about_schemas`]). NeedsHuman otherwise: the
/// server did not offer every schema tool (another variant), no init, a call that the model did not make or made with other arguments, an outside reason. Evidence:
/// how many tools the server listed and init lists, the missing ones, each asked-for call's argument keys, the
/// result and the exit, and PC-1's reading of the four probe tools when its run is there ([`pc1_reading`]).
pub fn pr_16_08(run: &ProbeRun, inputs: &CheckInputs<'_>) -> Verdict {
    let mut r = Report::of(run, inputs);
    pc1_reading(&mut r, inputs);
    let Some(c) = main_capture(run) else {
        return r.finish(Status::NeedsHuman, "no capture: the probe did not run");
    };
    let log = &c.server_log;
    let listed = listed_tools(log);
    let wanted = schemas::schema_tool_names();
    let offered = !wanted.is_empty() && wanted.iter().all(|n| listed.contains(n));
    let src = r.src(c, crate::probes::run::capture::files::SERVER, None);
    r.add(
        "tools the server listed",
        format!(
            "{} ({} schema tools of {})",
            listed.len(),
            listed.iter().filter(|t| schemas::is_schema_tool(t)).count(),
            wanted.len()
        ),
        src,
    );
    let s = Stream::parse(&c.stdout);
    let init = s.init();
    if let Some(init) = init {
        let tools = stream::init_tools(&init.value);
        let missing: Vec<&String> = listed
            .iter()
            .filter(|n| !tools.contains(&format!("{}{n}", stream::DAROMADAR_TOOL_PREFIX)))
            .collect();
        let connected = stream::daromadar_connected(&init.value);
        let src = r.stdout_src(c, init.line);
        r.add(
            "init",
            format!(
                "daromadar connected: {connected}, {} daromadar tool(s)",
                tools
                    .iter()
                    .filter(|t| t.starts_with(stream::DAROMADAR_TOOL_PREFIX))
                    .count()
            ),
            src.clone(),
        );
        r.add("listed tools missing from init.tools", join(&missing), src);
        if offered && connected && !missing.is_empty() {
            return r.refuted(format!(
                "claude leaves out {} of the {} tools that the server listed: {}",
                missing.len(),
                listed.len(),
                join(&missing)
            ));
        }
    }
    let mut not_made = Vec::new();
    for (tool, argument, keyword) in super::plan::PR_16_08_CALLS {
        let name = format!("{}{tool}", schemas::SCHEMA_TOOL_PREFIX);
        let calls = tool_calls(log, &name);
        let made = calls
            .iter()
            .any(|call| carries(&call_outcome(log, call).arguments, argument, keyword));
        let keys = calls
            .first()
            .and_then(|call| call.body.pointer("/params/arguments"))
            .and_then(Value::as_object)
            .map_or_else(|| "no call".to_owned(), |o| join(o.keys()));
        let src = calls
            .first()
            .map_or_else(String::new, |call| r.server_src(c, line_of(log, call)));
        r.add(
            &format!("{name} ({keyword})"),
            format!(
                "{} call(s), argument keys: {keys}, {argument} as asked: {made}",
                calls.len()
            ),
            src,
        );
        if !made {
            not_made.push(format!("{name} with {argument}"));
        }
    }
    let result = s.first_result();
    if let Some(m) = result {
        let src = r.stdout_src(c, m.line);
        r.add("result", stream::result_class(&m.value), src);
    }
    r.add_exit(c);
    r.add_stderr_head(c);
    if !offered {
        return r.finish(
            Status::NeedsHuman,
            "the server did not offer every schema tool: this is not PR-16-08's variant",
        );
    }
    if let Some((place, text)) = schema_refusal(c, &s) {
        let src = r.src(c, crate::probes::run::capture::files::STDOUT, None);
        r.add(&format!("a schema named in {place}"), &text, src);
        if not_about_schemas(c, &s).is_none() {
            return r.finish(
                Status::Fail,
                format!("claude or the API refused a schema ({place})"),
            );
        }
    }
    if let Some(why) = not_about_schemas(c, &s).or_else(|| outside_reason(c, &s)) {
        return r.finish(Status::NeedsHuman, why);
    }
    let Some(init) = init else {
        return r.finish(Status::NeedsHuman, "no system/init");
    };
    if !stream::daromadar_connected(&init.value) {
        return r.finish(
            Status::NeedsHuman,
            "daromadar is not connected in system/init",
        );
    }
    let exit_ok = c.exit.and_then(|e| e.code) == Some(0);
    if !turn_succeeded(&s) || !exit_ok {
        return r.finish(
            Status::NeedsHuman,
            format!(
                "init lists every tool, but the turn did not succeed (result {}, {})",
                result.map_or_else(|| "none".to_owned(), |m| stream::result_class(&m.value)),
                crate::probes::checks::evidence::exit_text(c)
            ),
        );
    }
    if !not_made.is_empty() {
        return r.finish(
            Status::NeedsHuman,
            format!(
                "init lists every tool and the turn succeeded, but the model did not call {}",
                join(&not_made)
            ),
        );
    }
    r.finish(
        Status::Pass,
        format!(
            "claude lists all {} schema tools of spec 16 §5.4 and sent propertyNames and format arguments to the server",
            wanted.len()
        ),
    )
}

/// PR-16-09: Codex delivers a 45 000-character result untruncated. NeedsHuman "no codex capture"
/// until group X runs a `probe_big` 45 000 call; then a NeedsHuman recording of the server side.
pub fn pr_16_09(run: &ProbeRun, inputs: &CheckInputs<'_>) -> Verdict {
    other_client(run, inputs, "codex", "PX-3")
}

/// What interrupted a PR-16-11 variant, when (epoch milliseconds), and the `tools/call` that was running then.
struct Interruption<'a> {
    what: &'static str,
    at: i64,
    call: Option<&'a LogEntry>,
}

/// The interruption of a PR-16-11 variant: the runner's SIGTERM, or the drop in the server's log.
fn interruption<'a>(c: &Capture, log: &'a [LogEntry]) -> Option<Interruption<'a>> {
    let calls = tool_calls(log, PROBE_SLOW_EFFECT);
    if c.variant == "sigterm" {
        let sent = c.signals.iter().find(|s| s.signal == Signal::Term)?;
        let at = c.spawned_at_ms? + i64::try_from(sent.at_ms).ok()?;
        let runs = |e: &&LogEntry| {
            e.t_ms <= at && response_to(log, e.seq).is_none_or(|answer| answer.t_ms > at)
        };
        return Some(Interruption {
            what: "the signal",
            at,
            call: calls.into_iter().rfind(runs),
        });
    }
    let dropped = log.iter().find(|e| e.dropped)?;
    Some(Interruption {
        what: "the drop",
        at: dropped.t_ms,
        call: calls
            .into_iter()
            .find(|call| dropped.request_seq == Some(call.seq)),
    })
}

/// Records the calls of one PR-16-11 variant; returns its part of the summary.
fn interrupted_call_facts(r: &mut Report, c: &Capture) -> String {
    let log = &c.server_log;
    let name = c.variant.clone();
    let s = Stream::parse(&c.stdout);
    let calls = tool_calls(log, PROBE_SLOW_EFFECT);
    let event = interruption(c, log);
    let src = r.exit_src(c);
    r.add(
        &format!("{name} interruption"),
        event.as_ref().map_or_else(
            || "none".to_owned(),
            |i| match i.call {
                Some(call) => format!("{}, {} ms after the call arrived", i.what, i.at - call.t_ms),
                None => format!("{}, while no call ran", i.what),
            },
        ),
        src,
    );
    let out = r.src(c, crate::probes::run::capture::files::STDOUT, None);
    r.add(
        &format!("{name} tool_use blocks of the model"),
        s.daromadar_tool_uses(PROBE_SLOW_EFFECT).len().to_string(),
        out,
    );
    r.add_exit(c);
    if let Some(why) = outside_reason(c, &s) {
        let src = r.exit_src(c);
        r.add(&format!("{name} outside reason"), why, src);
    }
    let arguments = |e: &LogEntry| e.body.pointer("/params/arguments").cloned();
    let tool_use_id = |e: &LogEntry| {
        e.body
            .pointer("/params/_meta")
            .and_then(|meta| meta.get("claudecode/toolUseId"))
            .cloned()
    };
    let target = event.as_ref().and_then(|i| i.call);
    for (n, call) in calls.iter().enumerate() {
        let after = event.as_ref().map_or_else(String::new, |i| {
            format!("; {} ms after {}", call.t_ms - i.at, i.what)
        });
        let answered = if response_to(log, call.seq).is_some_and(|a| a.dropped) {
            "connection dropped".to_owned()
        } else {
            call_outcome(log, call).describe()
        };
        let role = match target {
            Some(target) if target.seq == call.seq => "; the interrupted call",
            Some(target) if arguments(target) != arguments(call) => "; other arguments",
            _ => "",
        };
        let src = r.server_src(c, line_of(log, call));
        r.add(
            &format!("{name} call {}", n + 1),
            format!(
                "id {}; toolUseId {}{after}; {answered}{role}",
                call.body.get("id").map(compact).unwrap_or_default(),
                tool_use_id(call).map_or_else(|| "absent".to_owned(), |v| compact(&v)),
            ),
            src,
        );
    }
    if calls.is_empty() {
        return format!("{name}: precondition not met (no {PROBE_SLOW_EFFECT} call)");
    }
    let Some(Interruption { what, at, call }) = event else {
        return format!("{name}: precondition not met (nothing interrupted a call)");
    };
    let Some(target) = call else {
        return format!("{name}: precondition not met (no call ran at {what})");
    };
    let repeats: Vec<&LogEntry> = calls
        .into_iter()
        .filter(|e| e.seq > target.seq && e.t_ms >= at && arguments(e) == arguments(target))
        .collect();
    let id = tool_use_id(target);
    let same_use = repeats
        .iter()
        .filter(|e| id.is_some() && tool_use_id(e) == id)
        .count();
    format!(
        "{name}: {} repeat(s) after {what}, {same_use} with the same toolUseId",
        repeats.len()
    )
}

/// PR-16-11: does Claude repeat a call on reconnect, and with what id: an `idempotentHint: true` one, and a
/// `destructiveHint: true`, `idempotentHint: false` one on SIGTERM and on a dropped connection.
///
/// Always NeedsHuman: it records facts. From every Claude server log, its own included: `tools/call` requests with
/// equal name and arguments within one capture, each with its JSON-RPC ids and `_meta` keys. From its own variants,
/// `sigterm` (SIGTERM during a `probe_slow_effect` call) and `dropped` (the server drops the connection of one): every
/// call with its JSON-RPC id, its `_meta["claudecode/toolUseId"]`, its time after the signal or the drop and how it was
/// answered; which call was interrupted (the one that ran at the signal, the one whose connection was dropped), and how
/// many calls with its arguments came after that, with how many of its tool-use id; how many `tool_use` blocks the model
/// wrote; and whether the precondition held (a call ran at the signal or the drop).
pub fn pr_16_11(run: &ProbeRun, inputs: &CheckInputs<'_>) -> Verdict {
    let mut r = Report::of(run, inputs);
    let mut scanned = 0;
    let mut repeats = 0;
    for c in super::claude::scanned_captures(run, inputs) {
        scanned += 1;
        let log = &c.server_log;
        let mut groups: BTreeMap<String, Vec<&LogEntry>> = BTreeMap::new();
        for req in requests_with_method(log, "tools/call") {
            let key = format!(
                "{} {}",
                req.body
                    .pointer("/params/name")
                    .and_then(Value::as_str)
                    .unwrap_or("?"),
                req.body
                    .pointer("/params/arguments")
                    .map(compact)
                    .unwrap_or_default()
            );
            groups.entry(key).or_default().push(req);
        }
        for (key, reqs) in groups.iter().filter(|(_, v)| v.len() > 1) {
            repeats += 1;
            let ids: Vec<String> = reqs
                .iter()
                .map(|e| e.body.get("id").map(compact).unwrap_or_default())
                .collect();
            let metas: BTreeSet<String> = reqs
                .iter()
                .filter_map(|e| e.body.pointer("/params/_meta").and_then(Value::as_object))
                .flat_map(|m| m.keys().cloned())
                .collect();
            let src = r.server_src(c, line_of(log, reqs[0]));
            r.add(
                "repeated tools/call",
                format!("{key}: ids {}; _meta keys {}", ids.join(" "), join(metas)),
                src,
            );
        }
    }
    let mut parts = Vec::new();
    for variant in ["sigterm", "dropped"] {
        parts.push(match run.variant(variant) {
            Some(c) => interrupted_call_facts(&mut r, c),
            None => format!("{variant}: not run"),
        });
    }
    r.finish(
        Status::NeedsHuman,
        format!(
            "{repeats} repeated call(s) in {scanned} Claude capture(s); {}",
            parts.join("; ")
        ),
    )
}

/// PR-16-12: does Claude send `notifications/cancelled` when the turn is interrupted (Codex, agy: PX-10, PA-10).
///
/// From PC-10's two variants: Pass/Fail is not defined by spec 16 §8 (it handles both); always
/// NeedsHuman with the evidence: per signal, whether `notifications/cancelled` arrived, its
/// `requestId` and whether it names the `probe_sleep` call, its time after the call arrived and its
/// time after the signal (both clocks are the runner host's; a capture without a spawn time, and a
/// signal that was not sent, leave the second out). A variant whose signal was not sent, or that has no
/// `probe_sleep` call, was not interrupted: that no notification came says nothing then.
pub fn pr_16_12(run: &ProbeRun, inputs: &CheckInputs<'_>) -> Verdict {
    let mut r = Report::of(run, inputs);
    let Some(pc10) = inputs.runs.get("PC-10") else {
        return r.finish(Status::NeedsHuman, "no PC-10 capture: run PC-10 first");
    };
    let mut parts = Vec::new();
    for (variant, signal) in [("sigint", Signal::Int), ("sigterm", Signal::Term)] {
        let Some(c) = pc10.variant(variant) else {
            parts.push(format!("{variant}: not run"));
            continue;
        };
        let log = &c.server_log;
        let sent = c.signals.iter().find(|s| s.signal == signal);
        let src = r.exit_src(c);
        r.add(
            &format!("{variant} signal"),
            sent.map_or_else(
                || "not sent".to_owned(),
                |s| format!("{} at {} ms after spawn", signal.name(), s.at_ms),
            ),
            src,
        );
        let call = tool_calls(log, PROBE_SLEEP).into_iter().next();
        let cancels = requests_with_method(log, "notifications/cancelled");
        if cancels.is_empty() {
            parts.push(if sent.is_some() && call.is_some() {
                format!("{variant}: no notifications/cancelled")
            } else {
                format!("{variant}: not interrupted")
            });
        }
        for cancel in cancels {
            let request_id = cancel
                .body
                .pointer("/params/requestId")
                .cloned()
                .unwrap_or(Value::Null);
            let names_call = call.is_some_and(|c| c.body.get("id") == Some(&request_id));
            let after = call.map_or_else(String::new, |c| {
                format!(", {} ms after the call arrived", cancel.t_ms - c.t_ms)
            });
            let after_signal = match (c.spawned_at_ms, sent) {
                (Some(spawned), Some(s)) => i64::try_from(s.at_ms).map_or_else(
                    |_| String::new(),
                    |at| format!(", {} ms after the signal", cancel.t_ms - (spawned + at)),
                ),
                _ => String::new(),
            };
            let reason = cancel
                .body
                .pointer("/params/reason")
                .and_then(Value::as_str)
                .filter(|s| enum_like(s))
                .map_or_else(String::new, |s| format!(", reason {s}"));
            let src = r.server_src(c, line_of(log, cancel));
            r.add(
                &format!("{variant} notifications/cancelled"),
                format!(
                    "requestId {} (names the probe_sleep call: {names_call}){after}{after_signal}{reason}",
                    compact(&request_id)
                ),
                src,
            );
            parts.push(format!(
                "{variant}: cancelled sent (names call: {names_call})"
            ));
        }
    }
    r.finish(Status::NeedsHuman, parts.join("; "))
}

#[cfg(test)]
mod tests;
