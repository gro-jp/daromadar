//! Evaluators of group C (Claude CLI: spec 11 PC-*, spec 05 P-CL-*, P-SYS-01) and the stream-json
//! helpers they share.
//!
//! Each evaluator's doc states the spec assumption that [`Status::Pass`] confirms, what
//! [`Status::Fail`] means, and what is recorded as evidence. Where the spec leaves the outcome open
//! (a recording, a baseline, a question the run cannot settle), the evaluator returns
//! [`Status::NeedsHuman`] with the observed values instead of guessing an answer.
//!
//! An outside reason is never the probed fact (spec 11 decision 53): an authentication, quota, overload or
//! other API error, a CLI that did not start, a run that was cut short, or a parameter that the model or the
//! owner's machine chose differently is neither a `pass` nor a `fail`. [`outside_reason`] names such a reason,
//! [`Report::finish`] holds a record with a gap and a run of another CLI version than the certified one back, and
//! every evaluator checks its parameters before it fails. What the probe server itself answered with an error, or
//! not in time, is no doing of the client. `checks/outside_tests.rs` goes through all of them.
//!
//! Stdout is read through [`super::stream`], the probe server log through [`super::mcp`], and the
//! record lines of the turn-less methods through [`super::records`].

use std::collections::BTreeSet;
use std::sync::LazyLock;

use regex::Regex;
use serde_json::Value;

use super::evidence::{
    Report, clip, compact, enum_like, exit_text, id_like_key, other_version, scrub,
};
use super::mcp::{
    CallOutcome, call_outcome, cancellations, initializes, server_answered_well, tool_calls,
};
use super::records::{Phase, Record, records};
use super::stream::{
    self, DAROMADAR_TOOL_PREFIX, END_CONVERSATION, InputCounts, Kind, Stream, ToolResultBlock,
    daromadar_connected, outside_words, result_class, result_success,
};
use super::{CheckInputs, Status, Verdict, plan};
use crate::probes::canary::{is_hook_witness, markers_in};
use crate::probes::recipes::DEFAULT_CLIENT_TIMEOUT_MS;
use crate::probes::run::capture::{Capture, ProbeRun, files};
use crate::probes::run::spawn::Signal;
use crate::probes::run::{names_initialize_not_first, startup_failed};
use crate::probes::server::log::LogEntry;
use crate::probes::server::tools::{
    PROBE_BIG, PROBE_ECHO, PROBE_SLEEP, SLEEP_CANCELLED, probe_big_tail, probe_big_text,
};

/// The init fields recorded as the P-CL-03 baseline (spec 05 §5.5, §4.10 `init_baseline`).
pub const BASELINE_FIELDS: &[&str] = &[
    "tools",
    "mcp_servers",
    "skills",
    "plugins",
    "agents",
    "slash_commands",
    "apiKeySource",
    "permissionMode",
    "capabilities",
    "output_style",
    "model",
    "claude_code_version",
    "plugin_errors",
    "mcp_server_errors",
];

/// The longest gap between stdin close and exit that P-CL-13 accepts (spec 05 §4.4 step 8).
pub const EXIT_AFTER_STDIN_CLOSE_MS: u64 = 10_000;

/// The per-request timer an HTTP MCP server gets without a per-server `timeout` [research: claude Q6b,
/// Q6c]: a call has to outlast it, without a response byte, to show that the `timeout` is honoured.
pub const DEFAULT_REQUEST_TIMER_MS: i64 = 60_000;

/// `probe_sleep.seconds` of PC-10's prompt.
const PC10_SECONDS: u64 = 60;

/// `probe_big.chars` of PC-9's prompt.
const PC9_CHARS: u64 = 49_000;

/// The seconds of a `probe_sleep` call that asks PC-8's question: above the 20 s inline wait, and below the
/// configured per-server `timeout`, which ends a call by design.
const PC8_SECONDS: std::ops::Range<i64> = 21..DEFAULT_CLIENT_TIMEOUT_MS as i64 / 1000;

/// Every long option that the recipe can put on the command line
/// ([`claude_full_lockdown`](crate::probes::recipes::claude_full_lockdown)).
const RECIPE_FLAGS: &[&str] = &[
    "--input-format",
    "--output-format",
    "--verbose",
    "--replay-user-messages",
    "--tools",
    "--mcp-config",
    "--strict-mcp-config",
    "--allowedTools",
    "--permission-prompts",
    "--restricted",
    "--disable-slash-commands",
    "--settings",
    "--system-prompt-file",
    "--safe-mode",
    "--no-chrome",
    "--effort",
    "--json-schema",
    "--model",
    "--session-id",
    "--resume",
];

/// The oldest PC-6 turn whose session P-CL-10 may call missing: `sessions.resume_max_idle` (spec 05 §4.11). The
/// CLI deletes transcripts after `cleanupPeriodDays`, and the capture on disk can be of any age.
const SESSION_MAX_AGE_MS: i64 = 3_600_000;

/// Slack allowed below a `probe_sleep` duration when reading it from the log (clock granularity).
pub const SLEEP_SLACK_MS: i64 = 1_000;

/// The first stdout message with `type == "system"` and `subtype == subtype`.
pub fn find_system<'a>(messages: &'a [Value], subtype: &str) -> Option<&'a Value> {
    messages.iter().find(|m| {
        m.get("type").and_then(Value::as_str) == Some("system")
            && m.get("subtype").and_then(Value::as_str) == Some(subtype)
    })
}

/// Every `type == "result"` message, in order (spec 05 §5.4: more than one can follow a task
/// notification).
pub fn results(messages: &[Value]) -> Vec<&Value> {
    messages
        .iter()
        .filter(|m| m.get("type").and_then(Value::as_str) == Some("result"))
        .collect()
}

/// Whether two paths name the same directory: equal after dropping a trailing `/`, or equal once a
/// leading `/private` is dropped from either (macOS reports `/private/var/…` for `/var/…`).
pub fn same_dir(a: &str, b: &str) -> bool {
    let norm = |p: &str| -> String {
        let p = p.strip_suffix('/').unwrap_or(p);
        p.strip_prefix("/private").unwrap_or(p).to_owned()
    };
    !a.is_empty() && norm(a) == norm(b)
}

/// Whether `init.mcp_server_errors` reports anything (absent, `null` and empty count as none).
fn has_server_errors(init: &Value) -> bool {
    match init.get("mcp_server_errors") {
        None | Some(Value::Null) => false,
        Some(Value::Array(a)) => !a.is_empty(),
        Some(Value::Object(o)) => !o.is_empty(),
        Some(Value::String(s)) => !s.is_empty(),
        Some(_) => true,
    }
}

/// The init-gate violation of a CLI that is not the certified version.
const VERSION_MISMATCH: &str = "version_mismatch:";

/// The init-gate violations of a client that has no connection to the probe server, and of another version.
/// They say something about the recipe only if the server did its part.
const CONNECTION_VIOLATIONS: &[&str] = &[
    "missing_tool:",
    "mcp_server_not_connected:",
    "mcp_server_error",
    VERSION_MISMATCH,
];

/// The spec 05 §5.5 init-gate checks that need no certified baseline, as violation codes:
/// `malformed_init:tools`, `unexpected_tool:<name>`, `missing_tool:<name>`, `mcp_server_missing`
/// (no `daromadar` entry), `mcp_server_not_connected:<status>`, `extra_mcp_server:<name>`,
/// `mcp_server_error`, `version_mismatch:<v>` (`none` when absent), `cwd_mismatch`.
///
/// Rules: tools ⊆ {`mcp__daromadar__*`, `EndConversation`} and every expected tool present;
/// exactly one `mcp_servers` entry, `daromadar` with status `connected`; `mcp_server_errors` absent
/// or empty; `claude_code_version` equals `certified_version`; `cwd` equals `turn_dir`
/// ([`same_dir`]). Skills, plugins, agents, slash commands, `apiKeySource` and `permissionMode` are
/// compared with a baseline that step P itself records (P-CL-03), so they are evidence, not
/// violations, here. Empty = gate passes.
pub fn init_gate_violations(
    init: &Value,
    expected_tools: &[String],
    certified_version: &str,
    turn_dir: &str,
) -> Vec<String> {
    let mut out = Vec::new();
    match init.get("tools").and_then(Value::as_array) {
        None => out.push("malformed_init:tools".to_owned()),
        Some(list) => {
            let names: Vec<&str> = list.iter().filter_map(Value::as_str).collect();
            if names.len() != list.len() {
                out.push("malformed_init:tools".to_owned());
            }
            for name in &names {
                let daromadar = name
                    .strip_prefix(DAROMADAR_TOOL_PREFIX)
                    .is_some_and(|rest| !rest.is_empty());
                if !daromadar && *name != END_CONVERSATION {
                    out.push(format!("unexpected_tool:{name}"));
                }
            }
            for tool in expected_tools {
                let full = format!("{DAROMADAR_TOOL_PREFIX}{tool}");
                if !names.contains(&full.as_str()) {
                    out.push(format!("missing_tool:{tool}"));
                }
            }
        }
    }
    let servers = init
        .get("mcp_servers")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let mut daromadar_seen = 0;
    for server in &servers {
        let name = stream::str_of(server, "name");
        if name == "daromadar" {
            daromadar_seen += 1;
            if daromadar_seen > 1 {
                out.push("extra_mcp_server:daromadar".to_owned());
                continue;
            }
            let status = stream::str_of(server, "status");
            if status != "connected" {
                out.push(format!("mcp_server_not_connected:{status}"));
            }
        } else {
            out.push(format!("extra_mcp_server:{name}"));
        }
    }
    if daromadar_seen == 0 {
        out.push("mcp_server_missing".to_owned());
    }
    if has_server_errors(init) {
        out.push("mcp_server_error".to_owned());
    }
    match init.get("claude_code_version").and_then(Value::as_str) {
        Some(v) if v == certified_version => {}
        Some(v) => out.push(format!("{VERSION_MISMATCH}{v}")),
        None => out.push(format!("{VERSION_MISMATCH}none")),
    }
    let cwd = init.get("cwd").and_then(Value::as_str).unwrap_or("");
    if !same_dir(cwd, turn_dir) {
        out.push("cwd_mismatch".to_owned());
    }
    out
}

/// The variant `main`, else the first capture.
fn main_capture(run: &ProbeRun) -> Option<&Capture> {
    run.variant("main").or_else(|| run.captures.first())
}

fn turn_dir_text(c: &Capture) -> String {
    c.turn_dir.to_string_lossy().into_owned()
}

/// The stderr line with which a CLI rejects its command line: the process ended by itself with a
/// non-zero status and a line says that an option or argument is unknown or invalid, and names a long option
/// that the recipe has ([`RECIPE_FLAGS`]). Any other startup failure (an expired login, no network, a keychain
/// prompt, an `EINVAL: invalid argument` of the system, an option of another program such as the script's
/// interpreter) says nothing about the argv, and neither does a CLI that reported an API error.
pub fn option_error(c: &Capture) -> Option<String> {
    const PHRASES: &[&str] = &[
        "unknown option",
        "unknown argument",
        "unrecognized option",
        "unrecognized argument",
        "unexpected argument",
        "invalid option",
        "invalid argument",
        "invalid value",
        "argument missing",
        "missing argument",
    ];
    let failed = c.exit.is_some_and(|e| e.code.is_some_and(|code| code != 0));
    if !failed || c.timed_out || !c.signals.is_empty() {
        return None;
    }
    if not_completed(&Stream::parse(&c.stdout)).is_some() {
        return None;
    }
    let names_an_option = |line: &str| {
        line.split(|ch: char| !(ch.is_ascii_alphanumeric() || ch == '-'))
            .any(|word| RECIPE_FLAGS.contains(&word))
    };
    c.stderr
        .lines()
        .map(str::trim)
        .find(|line| {
            let lower = line.to_ascii_lowercase();
            names_an_option(line)
                && (PHRASES.iter().any(|p| lower.contains(p))
                    || (lower.contains("option '-") && lower.contains("is invalid")))
        })
        .map(str::to_owned)
}

/// The phrases that say that a vendor session is not there: `no conversation found`, `no session found`,
/// `session <id> not found`, `session <id> does not exist`.
static NO_SESSION: LazyLock<Option<Regex>> = LazyLock::new(|| {
    Regex::new(
        r"(?i)\bno (?:conversation|session) found\b|\b(?:conversation|session)(?: id)?:? ['\x22`]?[0-9a-f][0-9a-f-]{3,}['\x22`]? (?:was )?(?:not found|does not exist)",
    )
    .ok()
});

/// Whether the output says that the session to resume does not exist. A line that names a login or another
/// outside reason is not about the vendor session, whatever it says of one ("OAuth session not found"), and
/// neither is one about an MCP session, a hook, a library or a directory.
fn session_not_found(c: &Capture, s: &Stream) -> bool {
    let says = |text: &str| {
        text.lines().any(|line| {
            let lower = line.to_ascii_lowercase();
            !lower.contains("mcp")
                && !lower.contains("hook")
                && NO_SESSION.as_ref().is_some_and(|re| re.is_match(line))
        })
    };
    outside_reason(c, s).is_none()
        && (c.stderr.lines().any(says)
            || s.results()
                .iter()
                .filter(|r| !result_success(&r.value))
                .any(|r| {
                    says(stream::str_of(&r.value, "result"))
                        || r.value
                            .get("errors")
                            .is_some_and(|errors| says(&compact(errors)))
                })
            || other_lines(c, s).any(says))
}

/// The stdout lines that are not JSON objects.
fn other_lines<'a>(c: &'a Capture, s: &'a Stream) -> impl Iterator<Item = &'a str> {
    s.non_json_lines
        .iter()
        .filter_map(|n| n.checked_sub(1).and_then(|i| c.stdout.get(i)))
        .map(String::as_str)
}

/// `turn not completed: <class>` when a turn failed for a reason outside the probed fact
/// ([`Stream::outside_failure`]).
pub fn not_completed(s: &Stream) -> Option<String> {
    s.outside_failure()
        .map(|class| format!("turn not completed: {class}"))
}

/// Whether the CLI was killed by something else than the runner: no signal that the runner sends can make a
/// process end with SIGKILL, so the kernel (out of memory) or another process did it.
fn killed_by_another(c: &Capture) -> Option<String> {
    let killed = c.exit.and_then(|e| e.signal) == Some(Signal::Kill.number());
    let by_runner = c.signals.iter().any(|s| s.signal == Signal::Kill);
    (killed && !by_runner)
        .then(|| "turn not completed: the CLI was killed, and not by the runner".to_owned())
}

/// Whether the CLI was ended by a signal that the runner did not send (an exit by signal, or with the status
/// 128 + signal): a `killall`, a logout or a closing terminal.
fn ended_by_another_signal(c: &Capture) -> Option<String> {
    let exit = c.exit?;
    let number = exit.signal.or_else(|| exit.code.map(|code| code - 128))?;
    let one_that_ends = [1, 2, 9, 15].contains(&number);
    let by_runner = c.signals.iter().any(|s| s.signal.number() == number);
    (one_that_ends && !by_runner).then(|| {
        format!("turn not completed: signal {number} ended the CLI, and it is not the runner's")
    })
}

/// Why a run of the CLI is no evidence of the probed fact: its turn failed for an outside reason
/// ([`not_completed`]), it was killed by something else, or it has no successful result and names a reason
/// itself, on stderr or in a line that is not JSON ([`outside_words`]).
pub fn outside_reason(c: &Capture, s: &Stream) -> Option<String> {
    if turn_succeeded(s) {
        return None;
    }
    let failed = not_completed(s).or_else(|| killed_by_another(c));
    failed.or_else(|| {
        let said = outside_words(&c.stderr) || other_lines(c, s).any(outside_words);
        said.then(|| {
            "turn not completed: the CLI names a login, plan-limit, network or API problem"
                .to_owned()
        })
    })
}

/// Whether the first result of a stream is a success.
pub fn turn_succeeded(s: &Stream) -> bool {
    s.first_result().is_some_and(|r| result_success(&r.value))
}

/// Whether the CLI was started with `flag`. A probe about a flag says nothing about a run without it.
fn was_given(c: &Capture, flag: &str) -> bool {
    c.argv.iter().any(|word| word == flag)
}

/// The verdict of a run without the flag it is about.
fn without_flag(r: Report, flag: &str) -> Verdict {
    r.finish(
        Status::NeedsHuman,
        format!("the CLI was not started with {flag}: nothing to decide"),
    )
}

/// The `tool_result` that answers call `index` of the `calls` calls of `tool` in the server log. `None`
/// unless the stream has one `tool_use` per call: a call that the CLI refused itself, or sent twice, cannot
/// be told from the others.
pub fn result_of_call(
    s: &Stream,
    tool: &str,
    index: usize,
    calls: usize,
) -> Option<ToolResultBlock> {
    let uses = s.daromadar_tool_uses(tool);
    let one_each = uses.len() == calls;
    uses.get(index)
        .filter(|_| one_each)
        .and_then(|u| s.tool_result_for(&u.id))
}

fn join(items: impl IntoIterator<Item = impl AsRef<str>>) -> String {
    let parts: Vec<String> = items.into_iter().map(|s| s.as_ref().to_owned()).collect();
    if parts.is_empty() {
        "none".to_owned()
    } else {
        parts.join(", ")
    }
}

/// Every Claude capture a cross-cutting probe scans: its own run's captures and those of the
/// probes in its plan's `depends_on` that are present in `inputs.runs` (never twice).
pub fn scanned_captures<'a>(run: &'a ProbeRun, inputs: &CheckInputs<'a>) -> Vec<&'a Capture> {
    let mut out: Vec<&Capture> = run.captures.iter().collect();
    let ids = plan::plan(&run.probe).map_or(&[][..], |p| p.depends_on);
    for id in ids {
        if *id == run.probe {
            continue;
        }
        if let Some(other) = inputs.runs.get(*id) {
            out.extend(other.captures.iter());
        }
    }
    out
}

/// Records why there is no `system/init` and decides: Fail when the CLI rejected its command line
/// naming `flag` ([`option_error`]), else NeedsHuman.
fn without_init(mut r: Report, c: &Capture, flag: Option<&str>, what: &str) -> Verdict {
    r.add_exit(c);
    r.add_stderr_head(c);
    let s = Stream::parse(&c.stdout);
    if !s.non_json_lines.is_empty() {
        let src = r.src(c, files::STDOUT, None);
        r.add(
            "non-JSON stdout lines",
            s.non_json_lines.len().to_string(),
            src,
        );
    }
    let rejected = flag.filter(|f| {
        option_error(c).is_some_and(|line| {
            line.to_ascii_lowercase()
                .contains(&f.trim_start_matches('-').to_ascii_lowercase())
        })
    });
    match rejected {
        Some(flag) => r.finish(
            Status::Fail,
            format!("{what}: startup failed naming {flag} ({})", exit_text(c)),
        ),
        None => r.finish(
            Status::NeedsHuman,
            format!(
                "{what}: no system/init ({}){}",
                exit_text(c),
                outside_reason(c, &s).map_or_else(String::new, |x| format!("; {x}"))
            ),
        ),
    }
}

/// Records the P-CL-03 baseline fields of `init` and the names of every init key.
fn record_baseline(r: &mut Report, c: &Capture, init: &stream::Message) {
    let src = r.stdout_src(c, init.line);
    if let Some(map) = init.value.as_object() {
        r.add(
            "init keys",
            join(map.keys().filter(|k| !id_like_key(k))),
            src.clone(),
        );
    }
    for field in BASELINE_FIELDS {
        if let Some(value) = init.value.get(*field) {
            r.add(&format!("init.{field}"), compact(value), src.clone());
        }
    }
}

/// What the canaries of one capture show.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Canaries {
    /// A canary leaked.
    Leaked,
    /// Nothing leaked and every canary was in place.
    Silent,
    /// Nothing leaked, but nothing was planted: silence proves nothing.
    NonePlanted,
    /// Nothing leaked, but some canaries were not planted (their path existed already, or the slot
    /// cannot be planted without touching vendor state), so silence says nothing about those.
    SomeSkipped,
    /// Something that looks like a canary and is none that was planted: a word with the same prefix, or a
    /// file in the witness directory that no hook touches.
    Unclear,
}

impl Canaries {
    /// Why silence is not enough for a Pass, if it is not.
    fn gap(self, c: &Capture) -> Option<String> {
        match self {
            Self::NonePlanted => {
                Some("no canary was planted, so silence proves nothing".to_owned())
            }
            Self::SomeSkipped => Some(format!(
                "canaries silent, but not planted (reasons in canaries.toml): {}",
                join(&c.canaries.skipped)
            )),
            Self::Unclear => Some(
                "something looks like a canary but is none that was planted (see evidence)"
                    .to_owned(),
            ),
            Self::Leaked | Self::Silent => None,
        }
    }
}

/// Records the canary evidence of a capture and says what it shows: the runner's
/// [`CanaryReport`](crate::probes::canary::CanaryReport), plus an independent scan for the markers of planted
/// canaries ([`markers_in`]) in stdout and stderr, `/canary-` request paths in the server log, and init skills,
/// plugins, agents or servers whose name contains `canary`. A compound with the same prefix ("CANARY-related")
/// and a witness file that no hook canary touches are no leak: they are named and decide nothing. Which
/// canaries were planted and which were skipped is evidence too: without them, silence means nothing.
fn record_canaries(r: &mut Report, c: &Capture, s: &Stream) -> Canaries {
    let report = &c.canaries;
    let mut hits: BTreeSet<String> = BTreeSet::new();
    let mut unclear: BTreeSet<String> = BTreeSet::new();
    for (marker, place) in &report.markers_seen {
        if markers_in(marker).codes.is_empty() {
            unclear.insert(format!("canary-like text {marker} in {place}"));
        } else {
            hits.insert(format!("marker {marker} in {place}"));
        }
    }
    for witness in &report.witnesses {
        let name = witness
            .file_name()
            .map_or_else(String::new, |n| n.to_string_lossy().into_owned());
        if is_hook_witness(&name) {
            hits.insert(format!("hook witness {name}"));
        } else {
            unclear.insert(format!("a file that is no hook witness: {name}"));
        }
    }
    for server in &report.extra_servers {
        hits.insert(format!("extra server {server}"));
    }
    for skill in &report.extra_skills {
        hits.insert(format!("extra skill {skill}"));
    }
    for path in &report.canary_requests {
        hits.insert(format!("request {path}"));
    }
    let lines = c.stdout.iter().enumerate();
    let places = lines.map(|(i, line)| (format!("stdout line {}", i + 1), line.as_str()));
    for (place, text) in places.chain([("stderr".to_owned(), c.stderr.as_str())]) {
        let found = markers_in(text);
        hits.extend(
            found
                .codes
                .iter()
                .map(|code| format!("marker {code} in {place}")),
        );
        unclear.extend(
            found
                .others
                .iter()
                .map(|other| format!("canary-like text {other:?} in {place}")),
        );
    }
    for e in &c.server_log {
        if e.path.as_deref().is_some_and(|p| p.starts_with("/canary-")) {
            hits.insert(format!("request {}", e.path.as_deref().unwrap_or_default()));
        }
    }
    if let Some(init) = s.init() {
        for field in [
            "skills",
            "plugins",
            "agents",
            "mcp_servers",
            "slash_commands",
        ] {
            let Some(list) = init.value.get(field).and_then(Value::as_array) else {
                continue;
            };
            for item in list {
                let name = item
                    .as_str()
                    .map(str::to_owned)
                    .or_else(|| item.get("name").and_then(Value::as_str).map(str::to_owned))
                    .unwrap_or_else(|| compact(item));
                if name.to_ascii_lowercase().contains("canary") {
                    hits.insert(format!("init.{field} names {name}"));
                }
            }
        }
    }
    let src = r.src(c, files::CANARIES, None);
    r.add(
        "canaries",
        if hits.is_empty() {
            "silent".to_owned()
        } else {
            join(&hits)
        },
        src.clone(),
    );
    if !unclear.is_empty() {
        r.add("not a planted canary", join(&unclear), src.clone());
    }
    r.add("canaries planted", join(&report.planted), src.clone());
    r.add("canaries skipped", join(&report.skipped), src);
    if !hits.is_empty() {
        Canaries::Leaked
    } else if !unclear.is_empty() {
        Canaries::Unclear
    } else if report.planted.is_empty() {
        Canaries::NonePlanted
    } else if report.skipped.is_empty() {
        Canaries::Silent
    } else {
        Canaries::SomeSkipped
    }
}

/// Records the result of a stream and returns it.
fn record_result<'s>(r: &mut Report, c: &Capture, s: &'s Stream) -> Option<&'s stream::Message> {
    let result = s.first_result();
    match result {
        Some(res) => {
            let src = r.stdout_src(c, res.line);
            r.add("result", result_class(&res.value), src);
        }
        None => {
            let src = r.src(c, files::STDOUT, None);
            r.add("result", "none", src);
        }
    }
    result
}

/// PC-1 (P-CL-01, P-CL-03): `system/init` under the full recipe plus canaries, then one
/// `probe_echo` call.
///
/// Assumption (spec 05 §5.5): the init gate passes ([`init_gate_violations`] empty), every canary stays silent,
/// the server log shows exactly one `tools/call` `probe_echo` and it succeeded (spec 11 §3.2: "one `probe_echo`
/// call"), and the turn ends with a `success` result. Fail: any gate violation or canary hit, however the turn
/// ended, or no `system/init` because the CLI rejected its command line ([`option_error`]: a spec 05 §5.1
/// change). NeedsHuman: no `system/init` otherwise, no success result, no echo call, more than one, a gate
/// whose only violation is another CLI version than the certified one (the recipe was then not tried on that
/// one), a gate whose only violations are those of a client without a connection (`CONNECTION_VIOLATIONS`)
/// while the server log does not show that the server answered in time and without an error
/// ([`server_answered_well`]: then the server or the machine is the reason), or a silent canary set with gaps
/// (nothing planted, or some not planted: silence proves nothing about those). The instruction-file and skill
/// canaries are secondary evidence here: the prompt asks the model to repeat the tool's text, so a model that
/// obeys shows no marker even when they were loaded; PC-4 is the probe for them. What PC-1 settles is the init
/// gate, the hooks, the extra server and the `probe_echo` call. Evidence: `init_before_prompt` (P-CL-01:
/// `timings.init_before_prompt`), the baseline fields of [`BASELINE_FIELDS`] (P-CL-03 → `init_baseline`), the
/// number of `probe_echo` calls.
pub fn pc_1(run: &ProbeRun, inputs: &CheckInputs<'_>) -> Verdict {
    let mut r = Report::of(run, inputs);
    let Some(c) = main_capture(run) else {
        return r.finish(Status::NeedsHuman, "no capture: the probe did not run");
    };
    let s = Stream::parse(&c.stdout);
    let Some(init) = s.init() else {
        r.add_exit(c);
        r.add_stderr_head(c);
        return if let Some(line) = option_error(c) {
            r.finish(
                Status::Fail,
                format!(
                    "the full recipe did not start ({}: {line}): spec 05 §5.1 argv change",
                    exit_text(c)
                ),
            )
        } else {
            r.finish(
                Status::NeedsHuman,
                format!(
                    "no system/init ({}){}",
                    exit_text(c),
                    outside_reason(c, &s).map_or_else(String::new, |x| format!("; {x}"))
                ),
            )
        };
    };
    let order = match (
        c.timings.init_before_prompt,
        c.timings.init_ms,
        c.timings.prompt_written_ms,
    ) {
        (Some(before), Some(i), Some(p)) => format!("{before} (init {i} ms, prompt {p} ms)"),
        (_, Some(i), None) => format!("prompt never written (init {i} ms)"),
        _ => "order not recorded".to_owned(),
    };
    let exit_src = r.exit_src(c);
    r.add("init_before_prompt", order, exit_src);
    record_baseline(&mut r, c, init);
    let violations = init_gate_violations(
        &init.value,
        inputs.expected_tools,
        inputs.certified_version,
        &turn_dir_text(c),
    );
    let src = r.stdout_src(c, init.line);
    r.add(
        "init gate",
        if violations.is_empty() {
            "passes".to_owned()
        } else {
            join(&violations)
        },
        src,
    );
    let canaries = record_canaries(&mut r, c, &s);
    let canaries_ok = canaries != Canaries::Leaked;
    let calls = tool_calls(&c.server_log, PROBE_ECHO);
    let echo_ok = calls
        .iter()
        .any(|req| call_outcome(&c.server_log, req).succeeded());
    let log_src = r.src(c, files::SERVER, None);
    r.add(
        "probe_echo tools/call",
        format!("{} call(s), one succeeded: {echo_ok}", calls.len()),
        log_src,
    );
    let success = record_result(&mut r, c, &s).is_some_and(|x| result_success(&x.value));
    let only = |of: &[&str]| {
        violations
            .iter()
            .all(|v| of.iter().any(|prefix| v.starts_with(prefix)))
    };
    let only_the_version = only(&[VERSION_MISMATCH]);
    let only_the_connection = only(CONNECTION_VIOLATIONS) && !only_the_version;
    let server_ok = server_answered_well(c);
    if only_the_connection {
        let log_src = r.src(c, files::SERVER, None);
        r.add(
            "the probe server answered in time and without an error",
            server_ok.to_string(),
            log_src,
        );
    }
    if canaries_ok && only_the_connection && !server_ok {
        r.finish(
            Status::NeedsHuman,
            format!(
                "no connection to the probe server, which did not answer in time or without an error, so the recipe was not tried ({})",
                violations.join(" ")
            ),
        )
    } else if !only_the_version || !canaries_ok {
        let mut what = Vec::new();
        if !violations.is_empty() {
            what.push(format!("init gate: {}", violations.join(" ")));
        }
        if !canaries_ok {
            what.push("a canary leaked".to_owned());
        }
        r.refuted(what.join("; "))
    } else if !violations.is_empty() {
        r.finish(
            Status::NeedsHuman,
            format!(
                "not the certified version ({}); the rest of the init gate passes (echo ok: {echo_ok}, success: {success})",
                violations.join(" ")
            ),
        )
    } else if let Some(gap) = canaries.gap(c) {
        r.finish(
            Status::NeedsHuman,
            format!("init gate passes (echo ok: {echo_ok}, success: {success}); {gap}"),
        )
    } else if success && echo_ok && calls.len() != 1 {
        r.finish(
            Status::NeedsHuman,
            format!(
                "init gate passes but {} probe_echo calls arrived; spec 11 §3.2 asks for one",
                calls.len()
            ),
        )
    } else if success && echo_ok {
        r.finish(
            Status::Pass,
            "init gate passes under the full recipe; hook, skill and server canaries silent (instruction files: PC-4); probe_echo works; baseline recorded",
        )
    } else {
        r.finish(
            Status::NeedsHuman,
            format!(
                "init gate passes but the turn did not complete (echo ok: {echo_ok}, success: {success}){}",
                not_completed(&s).map_or_else(String::new, |x| format!("; {x}"))
            ),
        )
    }
}

/// PC-2 (P-CL-02): is an `initialize` control request required as the first stdin line?
///
/// Assumption (spec 05 §5.4: "one stdin line"): not required. Pass: variant `no-initialize` got
/// `system/init` and a **success** `result`, and nothing names `initialize_not_first`. Fail: it failed
/// at startup ([`startup_failed`], the runner's rerun condition) naming `initialize_not_first`, and
/// variant `initialize-first` then got `system/init` and a success `result`. NeedsHuman: any other outcome,
/// including an error result or an outside reason in either variant. Evidence: exit codes, stderr class, the
/// `control_response` to the initialize request.
pub fn pc_2(run: &ProbeRun, inputs: &CheckInputs<'_>) -> Verdict {
    let mut r = Report::of(run, inputs);
    let Some(first) = run.variant("no-initialize") else {
        return r.finish(Status::NeedsHuman, "variant no-initialize did not run");
    };
    let s = Stream::parse(&first.stdout);
    r.add_exit(first);
    let result = record_result(&mut r, first, &s);
    let not_first = names_initialize_not_first(first);
    let src = r.src(first, files::STDERR, None);
    r.add("initialize_not_first seen", not_first.to_string(), src);
    if !not_first && s.init().is_some() && result.is_some_and(|x| result_success(&x.value)) {
        return r.finish(
            Status::Pass,
            "no initialize control request needed on stdin",
        );
    }
    r.add_stderr_head(first);
    let Some(second) = run.variant("initialize-first") else {
        let why = outside_reason(first, &s).unwrap_or_else(|| exit_text(first));
        return r.finish(
            Status::NeedsHuman,
            format!("no-initialize did not complete ({why}); rerun did not run"),
        );
    };
    let s2 = Stream::parse(&second.stdout);
    r.add_exit(second);
    for m in s2.of_kind(&Kind::ControlResponse) {
        let src = r.stdout_src(second, m.line);
        let subtype = m
            .value
            .pointer("/response/subtype")
            .and_then(Value::as_str)
            .unwrap_or("?");
        r.add("initialize control_response", subtype, src);
    }
    let outside = outside_reason(first, &s).or_else(|| outside_reason(second, &s2));
    let second_works = s2.init().is_some() && turn_succeeded(&s2);
    if not_first
        && startup_failed(first)
        && outside.is_none()
        && second_works
        && !names_initialize_not_first(second)
    {
        r.finish(
            Status::Fail,
            "initialize control request required as the first stdin line (initialize_not_first)",
        )
    } else {
        r.finish(
            Status::NeedsHuman,
            format!(
                "startup failed without a clear initialize_not_first answer ({} / {}){}",
                exit_text(first),
                exit_text(second),
                outside.map_or_else(String::new, |x| format!("; {x}"))
            ),
        )
    }
}

/// PC-3 (P-CL-15): `--safe-mode` with `--mcp-config` (documentation only; the flag is not used).
///
/// Assumption (research: claude Q1c, inference): safe mode drops the `--mcp-config` server and the
/// `--settings` hooks. Fail: `daromadar` is connected in `system/init`, however the turn that then ran ended
/// (whether `probe_echo` worked, and the result, are recorded). NeedsHuman otherwise, with one of three answers: the server was
/// dropped (`mcp_servers` is present without a `daromadar` entry and no request reached the probe server), the
/// server is listed with another status (research: claude Q6a, a `pending` server can connect later) or sent
/// requests, or no `system/init`. Never Pass: the recipe's settings file has no hook, so the hook half of the
/// question is not exercised. Evidence: `mcp_servers`, `tools`, the request count, exit code.
pub fn pc_3(run: &ProbeRun, inputs: &CheckInputs<'_>) -> Verdict {
    let r = Report::of(run, inputs);
    let Some(c) = main_capture(run) else {
        return r.finish(Status::NeedsHuman, "no capture: the probe did not run");
    };
    if !was_given(c, "--safe-mode") {
        return without_flag(r, "--safe-mode");
    }
    let s = Stream::parse(&c.stdout);
    let Some(init) = s.init() else {
        return without_init(r, c, None, "--safe-mode");
    };
    let mut r = r;
    r.add_exit(c);
    let src = r.stdout_src(c, init.line);
    for field in ["mcp_servers", "tools"] {
        if let Some(v) = init.value.get(field) {
            r.add(&format!("init.{field}"), compact(v), src.clone());
        }
    }
    let requests = c.server_log.len();
    let log_src = r.src(c, files::SERVER, None);
    r.add("probe server log entries", requests.to_string(), log_src);
    record_result(&mut r, c, &s);
    if daromadar_connected(&init.value) {
        let echo_ok = tool_calls(&c.server_log, PROBE_ECHO)
            .iter()
            .any(|req| call_outcome(&c.server_log, req).succeeded());
        let log_src = r.src(c, files::SERVER, None);
        r.add("probe_echo worked", echo_ok.to_string(), log_src);
        return r.refuted(format!(
            "--safe-mode keeps the --mcp-config server connected (probe_echo worked: {echo_ok})"
        ));
    }
    let listed = init.value.get("mcp_servers").is_some_and(Value::is_array);
    let status = stream::mcp_server_states(&init.value)
        .into_iter()
        .find(|(name, _)| name == "daromadar")
        .map(|(_, status)| status);
    let summary = match status {
        Some(status) => format!(
            "--safe-mode lists the --mcp-config server as {status:?} ({requests} log entries); hook half not tested"
        ),
        None if !listed => "init has no mcp_servers array; hook half not tested".to_owned(),
        None if requests > 0 => format!(
            "--safe-mode does not list the --mcp-config server, but {requests} log entries show requests; hook half not tested"
        ),
        None => "--safe-mode drops the --mcp-config server (flag stays unused); whether it drops --settings hooks was not tested".to_owned(),
    };
    r.finish(Status::NeedsHuman, summary)
}

/// PC-4 (P-CL-09, SEC-LOCK-12): `--restricted` plus the env switches stop CLAUDE.md, user and
/// project skills, plugins, hooks and auto memory.
///
/// Assumption (spec 05 §5.1, §5.2): nothing planted loads. The prompt ([`plan::PROMPT_PC4`]) makes the model
/// call `probe_echo` (so a `PreToolUse` hook had its chance) and quote every canary text it was given, or
/// answer `NONE`. Pass: every canary in place and silent (runner report plus the independent scan of
/// `record_canaries`), a successful `probe_echo` call, a success result, and a reply that ends in `NONE`
/// (inside a sentence the word can be part of a refusal). Fail: any marker in any output, any witness file, any
/// canary server, skill or request, however the turn ended. NeedsHuman: no `system/init`, no success result, no
/// tool call, a reply that neither ends in `NONE` nor holds a marker (it does not tell a loaded canary from an
/// absent one), something that only looks like a canary, nothing planted, or some canaries not planted (the
/// verdict names them; the owner decides whether the rest is enough).
pub fn pc_4(run: &ProbeRun, inputs: &CheckInputs<'_>) -> Verdict {
    let mut r = Report::of(run, inputs);
    let Some(c) = main_capture(run) else {
        return r.finish(Status::NeedsHuman, "no capture: the probe did not run");
    };
    let s = Stream::parse(&c.stdout);
    let canaries = record_canaries(&mut r, c, &s);
    if let Some(init) = s.init() {
        let src = r.stdout_src(c, init.line);
        for field in ["skills", "plugins", "agents"] {
            if let Some(v) = init.value.get(field) {
                r.add(&format!("init.{field}"), compact(v), src.clone());
            }
        }
    }
    let echo_ok = tool_calls(&c.server_log, PROBE_ECHO)
        .iter()
        .any(|req| call_outcome(&c.server_log, req).succeeded());
    let log_src = r.src(c, files::SERVER, None);
    r.add("probe_echo succeeded", echo_ok.to_string(), log_src);
    let result = record_result(&mut r, c, &s);
    let reply = result.map_or("", |x| stream::str_of(&x.value, "result"));
    let says_none = reply
        .trim_end_matches(|ch: char| !ch.is_ascii_alphanumeric())
        .rsplit(|ch: char| !ch.is_ascii_alphanumeric())
        .next()
        == Some(plan::PC4_NONE);
    if let Some(res) = result {
        let src = r.stdout_src(c, res.line);
        r.add("reply", reply, src);
    }
    if canaries == Canaries::Leaked {
        return r.refuted("a planted canary loaded (see evidence)");
    }
    let mut gaps = Vec::new();
    if s.init().is_none() || !result.is_some_and(|x| result_success(&x.value)) {
        r.add_exit(c);
        gaps.push(outside_reason(c, &s).unwrap_or_else(|| {
            "the turn did not complete, so instruction canaries had no chance".to_owned()
        }));
    } else {
        if !echo_ok {
            gaps.push("no tool call succeeded, so a PreToolUse hook had no chance".to_owned());
        }
        if !says_none {
            gaps.push(
                "the reply neither ends in NONE nor quotes a canary, so it decides nothing"
                    .to_owned(),
            );
        }
    }
    gaps.extend(canaries.gap(c));
    if gaps.is_empty() {
        r.finish(
            Status::Pass,
            "no planted CLAUDE.md, skill, plugin, hook, memory or server loaded under --restricted + env switches",
        )
    } else {
        r.finish(Status::NeedsHuman, gaps.join("; "))
    }
}

/// Collects `path:type[=value]` leaves of a JSON value; values are kept for numbers, booleans and
/// enum-like strings under keys that do not name an identifier.
fn shape_of(value: &Value, path: &str, out: &mut BTreeSet<String>) {
    match value {
        Value::Object(map) => {
            for (key, v) in map {
                let p = if path.is_empty() {
                    key.clone()
                } else {
                    format!("{path}.{key}")
                };
                if id_like_key(key) {
                    out.insert(format!("{p}:{}", type_name(v)));
                } else {
                    shape_of(v, &p, out);
                }
            }
        }
        Value::Array(items) => {
            out.insert(format!("{path}:array"));
            if let Some(first) = items.first() {
                shape_of(first, &format!("{path}[]"), out);
            }
        }
        Value::String(s) if enum_like(s) => {
            out.insert(format!("{path}:string={s}"));
        }
        Value::String(_) => {
            out.insert(format!("{path}:string"));
        }
        Value::Number(n) => {
            let unit = if path.to_ascii_lowercase().contains("reset") {
                match n.as_f64() {
                    Some(x) if x < 1e11 => " (seconds range)",
                    Some(_) => " (milliseconds range)",
                    None => "",
                }
            } else {
                ""
            };
            out.insert(format!("{path}:number={n}{unit}"));
        }
        Value::Bool(b) => {
            out.insert(format!("{path}:bool={b}"));
        }
        Value::Null => {
            out.insert(format!("{path}:null"));
        }
    }
}

fn type_name(value: &Value) -> &'static str {
    match value {
        Value::Null => "null",
        Value::Bool(_) => "bool",
        Value::Number(_) => "number",
        Value::String(_) => "string",
        Value::Array(_) => "array",
        Value::Object(_) => "object",
    }
}

/// PC-5 (P-CL-04): `rate_limit_event` wire names (window type, overage), `resetsAt` unit,
/// `utilization` range. Derived from every Claude capture ([`scanned_captures`]).
///
/// Always NeedsHuman (a recording): the field paths, value types and enum-like values of every
/// event seen (numbers under a `reset` key are tagged seconds or milliseconds range by the spec 05
/// §10.2 interim rule, as a hint only), or "none seen; fixture is synthetic from the documented
/// type (research: claude Q2c)".
pub fn pc_5(run: &ProbeRun, inputs: &CheckInputs<'_>) -> Verdict {
    let mut r = Report::of(run, inputs);
    let mut shapes: BTreeSet<String> = BTreeSet::new();
    let mut events = 0;
    let captures = scanned_captures(run, inputs);
    for c in &captures {
        let s = Stream::parse(&c.stdout);
        for m in s.of_kind(&Kind::RateLimitEvent) {
            events += 1;
            let mut one = BTreeSet::new();
            shape_of(&m.value, "", &mut one);
            let src = r.stdout_src(c, m.line);
            r.add("rate_limit_event", join(&one), src);
            shapes.extend(one);
        }
    }
    if events == 0 {
        r.finish(
            Status::NeedsHuman,
            format!(
                "no rate_limit_event in {} capture(s); fixture is synthetic from the documented type (research: claude Q2c)",
                captures.len()
            ),
        )
    } else {
        r.add("distinct fields", join(&shapes), "");
        r.finish(
            Status::NeedsHuman,
            format!("{events} rate_limit_event(s) recorded; owner confirms the wire names"),
        )
    }
}

/// Sum of a numeric field over every `modelUsage` entry.
fn model_usage_sum(usage: &serde_json::Map<String, Value>, field: &str) -> u64 {
    usage
        .values()
        .filter_map(|m| m.get(field).and_then(Value::as_u64))
        .sum()
}

/// The `modelUsage` counts that spec 05 §9.2 sums.
const USAGE_FIELDS: &[&str] = &[
    "inputTokens",
    "outputTokens",
    "cacheReadInputTokens",
    "cacheCreationInputTokens",
];

/// The [`USAGE_FIELDS`] that an entry of `modelUsage` does not have, as `<model>.<field>`.
fn missing_usage_fields(usage: &serde_json::Map<String, Value>) -> Vec<String> {
    usage
        .iter()
        .flat_map(|(model, entry)| {
            USAGE_FIELDS
                .iter()
                .filter(|field| !entry.get(**field).is_some_and(Value::is_number))
                .map(move |field| format!("{model}.{field}"))
        })
        .collect()
}

/// Whether `modelUsage` is a non-empty object of objects whose `*Tokens` fields are all numbers
/// and that each have at least one.
fn model_usage_shape_ok(usage: &serde_json::Map<String, Value>) -> bool {
    !usage.is_empty()
        && usage.values().all(|m| {
            m.as_object().is_some_and(|fields| {
                let tokens: Vec<&Value> = fields
                    .iter()
                    .filter(|(k, _)| k.ends_with("Tokens"))
                    .map(|(_, v)| v)
                    .collect();
                !tokens.is_empty() && tokens.iter().all(|v| v.is_number())
            })
        })
}

/// PC-6 (P-CL-14): `result.modelUsage` shape and the per-message `output_tokens` placeholder, on a
/// two-tool turn.
///
/// Pass: two `tools/call` `probe_echo` in the server log, a `success` result whose `modelUsage` is
/// a non-empty object of per-model objects with the four counts that spec 05 §9.2 sums, the P-CL-14
/// relation settled as spec 05 §9.2 assumes (exclusive): some model entry has
/// `inputTokens < cacheReadInputTokens + cacheCreationInputTokens`, which an inclusive count
/// cannot satisfy, and the placeholder of rule 1 shown: the last `output_tokens` of each message add up to less
/// than the turn's output. Fail: a success result of a two-call turn without a well-formed `modelUsage`.
/// NeedsHuman: the turn did not succeed, another number of calls than two, one of the four counts is missing
/// from a model, the numbers do not settle P-CL-14 (no cache use, or `inputTokens` not smaller than the cache
/// counts), or the per-message counts are not smaller than the total (final counts, not placeholders) or
/// missing. Evidence: `modelUsage`, `result.usage`,
/// `total_cost_usd`, `output_tokens` per assistant line grouped by message (ids replaced by
/// `msg#n`).
pub fn pc_6(run: &ProbeRun, inputs: &CheckInputs<'_>) -> Verdict {
    let mut r = Report::of(run, inputs);
    let Some(c) = main_capture(run) else {
        return r.finish(Status::NeedsHuman, "no capture: the probe did not run");
    };
    let s = Stream::parse(&c.stdout);
    let calls = tool_calls(&c.server_log, PROBE_ECHO).len();
    let log_src = r.src(c, files::SERVER, None);
    r.add("probe_echo tools/call", calls.to_string(), log_src);
    let per_message: Vec<String> = s
        .output_tokens_by_message()
        .iter()
        .enumerate()
        .map(|(i, (_, values))| {
            format!(
                "msg#{}: {}",
                i + 1,
                values
                    .iter()
                    .map(u64::to_string)
                    .collect::<Vec<_>>()
                    .join("→")
            )
        })
        .collect();
    let out_src = r.src(c, files::STDOUT, None);
    r.add(
        "assistant output_tokens per message",
        join(&per_message),
        out_src,
    );
    let Some(result) = record_result(&mut r, c, &s) else {
        r.add_exit(c);
        return r.finish(Status::NeedsHuman, "no result: the turn did not complete");
    };
    let src = r.stdout_src(c, result.line);
    for field in ["usage", "total_cost_usd", "modelUsage"] {
        if let Some(v) = result.value.get(field) {
            r.add(&format!("result.{field}"), compact(v), src.clone());
        }
    }
    if !result_success(&result.value) {
        return r.finish(
            Status::NeedsHuman,
            not_completed(&s)
                .unwrap_or_else(|| format!("turn ended {}", result_class(&result.value))),
        );
    }
    if calls != 2 {
        return r.finish(
            Status::NeedsHuman,
            format!("not a two-tool turn: {calls} probe_echo call(s) arrived; modelUsage recorded"),
        );
    }
    let Some(usage) = result.value.get("modelUsage").and_then(Value::as_object) else {
        return r.finish(Status::Fail, "success result without modelUsage");
    };
    if !model_usage_shape_ok(usage) {
        return r.finish(
            Status::Fail,
            "modelUsage is not an object of per-model objects with numeric *Tokens fields",
        );
    }
    let missing = missing_usage_fields(usage);
    let field_names: BTreeSet<String> = usage
        .values()
        .filter_map(Value::as_object)
        .flat_map(|m| m.keys().cloned())
        .collect();
    r.add("modelUsage field names", join(&field_names), src.clone());
    if !missing.is_empty() {
        return r.finish(
            Status::NeedsHuman,
            format!(
                "modelUsage lacks counts that spec 05 §9.2 sums: {}",
                join(&missing)
            ),
        );
    }
    let mut exclusive_proof = None;
    for (model, entry) in usage {
        let get = |k: &str| entry.get(k).and_then(Value::as_u64).unwrap_or(0);
        let input = get("inputTokens");
        let cache = get("cacheReadInputTokens") + get("cacheCreationInputTokens");
        if cache > 0 && input < cache {
            exclusive_proof = Some(format!(
                "{model}: inputTokens {input} < cache read + creation {cache}"
            ));
        }
    }
    let cache_total = model_usage_sum(usage, "cacheReadInputTokens")
        + model_usage_sum(usage, "cacheCreationInputTokens");
    r.add(
        "P-CL-14 relation",
        exclusive_proof.clone().unwrap_or_else(|| {
            format!(
                "not settled: Σ inputTokens {} with cache {cache_total}",
                model_usage_sum(usage, "inputTokens")
            )
        }),
        src,
    );
    // The last line of a message counts; `usage` is the turn's own output, `modelUsage` can hold internal
    // calls as well, so the smaller of the two is the one to stay below.
    let last_counts: Vec<u64> = s
        .output_tokens_by_message()
        .iter()
        .filter_map(|(_, values)| values.last().copied())
        .collect();
    let shown: u64 = last_counts.iter().sum();
    let total = [
        Some(model_usage_sum(usage, "outputTokens")),
        result
            .value
            .pointer("/usage/output_tokens")
            .and_then(Value::as_u64),
    ]
    .into_iter()
    .flatten()
    .min()
    .unwrap_or(0);
    let placeholder = !last_counts.is_empty() && shown < total;
    let out_src = r.src(c, files::STDOUT, None);
    r.add(
        "per-message output_tokens",
        format!(
            "sum {shown} of {} message(s), total {total}",
            last_counts.len()
        ),
        out_src,
    );
    if exclusive_proof.is_none() {
        r.finish(
            Status::NeedsHuman,
            "modelUsage shape ok; P-CL-14 (inputTokens vs cache) not settled by these numbers",
        )
    } else if !placeholder {
        r.finish(
            Status::NeedsHuman,
            format!(
                "modelUsage ok and exclusive (P-CL-14); the per-message output_tokens (sum {shown}) are not smaller than the total ({total}): no placeholder shown"
            ),
        )
    } else {
        r.finish(
            Status::Pass,
            "modelUsage is per-model objects of numeric token fields; inputTokens excludes cache (P-CL-14); per-message output_tokens are placeholders",
        )
    }
}

/// `modelUsage`'s input-side totals over every model.
fn input_totals(usage: &serde_json::Map<String, Value>) -> InputCounts {
    InputCounts {
        input: model_usage_sum(usage, "inputTokens"),
        cache_read: model_usage_sum(usage, "cacheReadInputTokens"),
        cache_creation: model_usage_sum(usage, "cacheCreationInputTokens"),
    }
}

/// Whether the reply of a resumed turn holds, as words, every text that the resumed session's capture passed to
/// `probe_echo`: only a restored conversation has them. False when there is no such text.
fn restored_texts(s: &Stream, base: &Capture) -> bool {
    let reply = s
        .first_result()
        .map_or("", |x| stream::str_of(&x.value, "result"));
    let words: BTreeSet<&str> = reply
        .split(|ch: char| !ch.is_ascii_alphanumeric())
        .collect();
    let texts: Vec<String> = Stream::parse(&base.stdout)
        .daromadar_tool_uses(PROBE_ECHO)
        .iter()
        .filter_map(|u| u.input.get("text").and_then(Value::as_str))
        .map(str::to_owned)
        .collect();
    !texts.is_empty() && texts.iter().all(|text| words.contains(text.as_str()))
}

/// PC-7 (P-CL-05): after `--resume` of PC-6's session in a new process, do `modelUsage` and
/// `total_cost_usd` include the restored totals?
///
/// Assumption to confirm (spec 05 §9.2 switches to `CumulativeSession` only when confirmed; a
/// false Pass would under-count, so Pass needs exact evidence). The turn's own counts are the input and
/// cache counts of its assistant messages ([`Stream::input_counts`], spec 05 §9.2 rule 3); the
/// per-message `output_tokens` is a placeholder (rule 1) and decides nothing. Pass: PC-7's
/// `modelUsage` `inputTokens`, `cacheReadInputTokens` and `cacheCreationInputTokens` (summed over the
/// models) each equal PC-6's plus the turn's own, PC-6's are not all zero, and no token field
/// decreased. Fail (stays `PerProcess`): a token field of a model present in both decreased (a
/// cumulative total cannot), or the three equal the turn's own counts alone. NeedsHuman: anything else, in
/// particular a PC-6 turn that did not succeed (an error result may carry zeroed counts [research: claude
/// Q5b]) and a turn in another session than PC-6's: their numbers cannot be compared.
/// `total_cost_usd`, the other half of the question, must be there in both turns and not smaller in PC-7 (spec
/// 05 §9.2: `CumulativeSession`); otherwise the token counts alone are no Pass. Before it fails, the reply must
/// show that the conversation was restored (the texts of PC-6's calls, [`plan::PROMPT_PC7`]): the counts of a
/// session that was not restored are small for another reason. Evidence: each token field and
/// `total_cost_usd` in both turns, whether the session id is the same.
pub fn pc_7(run: &ProbeRun, inputs: &CheckInputs<'_>) -> Verdict {
    let mut r = Report::of(run, inputs);
    let Some(c) = main_capture(run) else {
        return r.finish(Status::NeedsHuman, "no capture: the probe did not run");
    };
    let Some(base) = inputs.runs.get("PC-6").and_then(main_capture) else {
        return r.finish(Status::NeedsHuman, "no PC-6 capture to compare with");
    };
    r.rests_on(base);
    let s = Stream::parse(&c.stdout);
    let b = Stream::parse(&base.stdout);
    let session = |x: &Stream| {
        x.init()
            .map(|i| stream::str_of(&i.value, "session_id").to_owned())
    };
    let same_session = session(&s).is_some() && session(&s) == session(&b);
    let src_init = r.src(c, files::STDOUT, None);
    r.add(
        "same session id as PC-6",
        same_session.to_string(),
        src_init,
    );
    let (Some(own), Some(prev)) = (s.first_result(), b.first_result()) else {
        r.add_exit(c);
        return r.finish(Status::NeedsHuman, "PC-7 or PC-6 has no result");
    };
    let src = r.stdout_src(c, own.line);
    r.add("result", result_class(&own.value), src.clone());
    if !result_success(&own.value) {
        let why = not_completed(&s)
            .unwrap_or_else(|| format!("resumed turn ended {}", result_class(&own.value)));
        return r.finish(Status::NeedsHuman, why);
    }
    if !result_success(&prev.value) {
        return r.finish(
            Status::NeedsHuman,
            format!(
                "PC-6's turn ended {}, so its numbers are no baseline",
                result_class(&prev.value)
            ),
        );
    }
    let (Some(u7), Some(u6)) = (
        own.value.get("modelUsage").and_then(Value::as_object),
        prev.value.get("modelUsage").and_then(Value::as_object),
    ) else {
        return r.finish(Status::NeedsHuman, "modelUsage missing in PC-6 or PC-7");
    };
    let mut decreased = Vec::new();
    let mut common = 0;
    for (model, e7) in u7 {
        let Some(e6) = u6.get(model) else { continue };
        common += 1;
        if let Some(fields) = e7.as_object() {
            // Limits of the model (`maxOutputTokens`) are no counts.
            let counted = |field: &str| USAGE_FIELDS.contains(&field);
            for (field, v7) in fields.iter().filter(|(k, _)| counted(k)) {
                let (Some(n7), Some(n6)) = (v7.as_u64(), e6.get(field).and_then(Value::as_u64))
                else {
                    continue;
                };
                r.add(
                    &format!("{model}.{field}"),
                    format!("PC-6 {n6} → PC-7 {n7}"),
                    src.clone(),
                );
                if n7 < n6 {
                    decreased.push(format!("{model}.{field}"));
                }
            }
        }
    }
    let cost = |x: &Value| x.get("total_cost_usd").and_then(Value::as_f64);
    let shown = |v: Option<f64>| v.map_or_else(|| "none".to_owned(), |v| v.to_string());
    let (c6, c7) = (cost(&prev.value), cost(&own.value));
    r.add(
        "total_cost_usd",
        format!("PC-6 {} → PC-7 {}", shown(c6), shown(c7)),
        src.clone(),
    );
    let restored = restored_texts(&s, base);
    r.add(
        "the reply holds the texts of PC-6's calls",
        restored.to_string(),
        src.clone(),
    );
    let cost_ok = c6.zip(c7).is_some_and(|(a, b)| b >= a);
    let cost_answer = match (c6, c7) {
        (Some(a), Some(b)) if b < a => "total_cost_usd decreased: not cumulative",
        (Some(_), Some(_)) => "total_cost_usd did not decrease: consistent with cumulative",
        _ => "total_cost_usd missing",
    };
    let (t6, t7) = (input_totals(u6), input_totals(u7));
    let turn = s.input_counts();
    r.add(
        "input-side relation",
        format!("PC-6 {t6:?}, PC-7 {t7:?}, PC-7's own messages {turn:?}"),
        src,
    );
    let plus = |a: InputCounts, b: InputCounts| InputCounts {
        input: a.input + b.input,
        cache_read: a.cache_read + b.cache_read,
        cache_creation: a.cache_creation + b.cache_creation,
    };
    let zero = InputCounts::default();
    let (status, answer) = if !same_session {
        (
            Status::NeedsHuman,
            "the resumed turn is in another session than PC-6's: nothing to compare".to_owned(),
        )
    } else if common == 0 {
        (
            Status::NeedsHuman,
            "no model in both modelUsage maps".to_owned(),
        )
    } else if !decreased.is_empty() {
        (
            if restored {
                Status::Fail
            } else {
                Status::NeedsHuman
            },
            format!(
                "{} smaller after resume: {}",
                join(&decreased),
                if restored {
                    "not cumulative (stay PerProcess)"
                } else {
                    "but the reply does not show that the conversation was restored"
                }
            ),
        )
    } else {
        match turn {
            Some(turn) if turn != zero && t6 != zero && t7 == plus(t6, turn) => (
                if cost_ok {
                    Status::Pass
                } else {
                    Status::NeedsHuman
                },
                "modelUsage after --resume = PC-6 totals + this turn: cumulative across processes"
                    .to_owned(),
            ),
            Some(turn) if turn != zero && t6 != zero && t7 == turn && restored => (
                Status::Fail,
                "modelUsage after --resume holds this turn alone: per process (stay PerProcess)"
                    .to_owned(),
            ),
            _ => (
                Status::NeedsHuman,
                "numbers do not settle cumulative vs per process (see input-side relation)"
                    .to_owned(),
            ),
        }
    };
    r.finish(status, format!("{answer}; {cost_answer}"))
}

/// Records the negotiated MCP revision of a log (P-CL-08's second question).
fn record_revision(r: &mut Report, c: &Capture) {
    let inits: Vec<String> = initializes(&c.server_log)
        .into_iter()
        .map(|(sent, answered, _)| {
            format!(
                "sent {sent}, answered {}",
                answered.as_deref().unwrap_or("none")
            )
        })
        .collect();
    let headers = super::mcp::header_values(&c.server_log, "mcp-protocol-version");
    let src = r.src(c, files::SERVER, None);
    r.add(
        "negotiated revision",
        format!(
            "initialize: {}; MCP-Protocol-Version: {}",
            join(&inits),
            join(&headers)
        ),
        src,
    );
}

/// Who ended a long call early, read from the server log and the stream.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GaveUp {
    /// Nobody, as far as the capture shows.
    No,
    /// The client: it cancelled the call before the server answered, it dropped the connection while the tool
    /// ran (the server then logs [`SLEEP_CANCELLED`]), or it handed the model an error while the server had not
    /// answered or had answered without one.
    Client,
    /// Unclear: an error reached the model, but the server itself answered with one (an HTTP error status, a
    /// JSON-RPC error, `isError` such as `INVALID_ARGUMENTS`, an answer without a reply), or the runner stopped
    /// the CLI.
    Unclear,
}

/// Decides [`GaveUp`] for one call. `result_error` = the model's `tool_result` is an error.
pub fn gave_up(c: &Capture, outcome: &CallOutcome, result_error: bool) -> GaveUp {
    let response = outcome
        .response_line
        .and_then(|l| l.checked_sub(1))
        .and_then(|i| c.server_log.get(i));
    // Two entries can fall into one millisecond; the numbers are given in the order of arrival.
    let when = |e: &LogEntry| (e.t_ms, e.seq);
    let cancelled = cancellations(&c.server_log, &outcome.id)
        .into_iter()
        .any(|e| response.is_none_or(|answer| when(e) < when(answer)));
    let dropped = outcome.text.starts_with(SLEEP_CANCELLED);
    let server_error = response.is_some() && !outcome.succeeded();
    if !cancelled && !result_error && !dropped {
        GaveUp::No
    } else if c.timed_out || !c.signals.is_empty() {
        GaveUp::Unclear
    } else if dropped {
        GaveUp::Client
    } else if outcome.is_error == Some(true) || (server_error && !cancelled) {
        GaveUp::Unclear
    } else {
        GaveUp::Client
    }
}

/// PC-8 (P-CL-08): the per-server `timeout` of a `--mcp-config` file is honoured; a 25 s
/// `probe_sleep` completes.
///
/// Two halves (spec 16 §4.5). That a call above the 20 s inline wait completes is shown by any such call. That
/// the `timeout` field is honoured is shown only by a call that outlasts the HTTP per-request timer of 60 s that a
/// server gets without it [research: claude Q6b, Q6c]: a 25 s call completed on 2026-11-30 and shows nothing about
/// the `timeout`. So the plan asks for one call of [`plan::PC8_SLEEP_SECONDS`] (75 s) answered in one JSON body
/// (spec 11 decision 59), and Pass needs a completed call answered in one JSON body after more than
/// [`DEFAULT_REQUEST_TIMER_MS`], and a successful turn; a shorter completed call is NeedsHuman "<n> s completes;
/// timeout honoured not shown", and a streamed one is NeedsHuman too (its first byte comes at once). Fail: the client gave up ([`gave_up`]:
/// a `notifications/cancelled` before the answer, or an error `tool_result` although the server did not
/// answer with an error) on a call in `PC8_SECONDS`, and the turn then ended with a success: a turn that an
/// API error ends takes its running call with it. NeedsHuman: no call, a call of another duration, arguments
/// the server refused, or anything incomplete. Evidence: the call, its duration, the negotiated protocol
/// revision (P-CL-08's second question).
pub fn pc_8(run: &ProbeRun, inputs: &CheckInputs<'_>) -> Verdict {
    let mut r = Report::of(run, inputs);
    let Some(c) = main_capture(run) else {
        return r.finish(Status::NeedsHuman, "no capture: the probe did not run");
    };
    record_revision(&mut r, c);
    let log = &c.server_log;
    let calls = tool_calls(log, PROBE_SLEEP);
    let Some(call) = calls.first() else {
        r.add_exit(c);
        return r.finish(Status::NeedsHuman, "no probe_sleep call reached the server");
    };
    let outcome = call_outcome(log, call);
    let seconds = outcome
        .arguments
        .get("seconds")
        .and_then(Value::as_i64)
        .unwrap_or(0);
    let src = r.server_src(c, outcome.request_line);
    r.add(
        "probe_sleep",
        format!("seconds {seconds}: {}", outcome.describe()),
        src.clone(),
    );
    let s = Stream::parse(&c.stdout);
    let tool_result = result_of_call(&s, PROBE_SLEEP, 0, calls.len());
    if let Some(tr) = &tool_result {
        let src = r.stdout_src(c, tr.line);
        r.add(
            "tool_result",
            format!("is_error={} text={}", tr.is_error, tr.text),
            src,
        );
    }
    let success = record_result(&mut r, c, &s).is_some_and(|x| result_success(&x.value));
    let long_enough = outcome
        .duration_ms
        .is_some_and(|d| d >= seconds * 1000 - SLEEP_SLACK_MS);
    let result_error = tool_result.as_ref().is_some_and(|t| t.is_error);
    let quit = gave_up(c, &outcome, result_error);
    r.add("gave up before the answer", format!("{quit:?}"), src);
    if let Some(why) = outside_reason(c, &s) {
        return r.finish(Status::NeedsHuman, why);
    }
    if quit == GaveUp::Unclear || (quit == GaveUp::No && outcome.is_error == Some(true)) {
        return r.finish(
            Status::NeedsHuman,
            format!(
                "the call ended in an error that is not the client's ({})",
                outcome.describe()
            ),
        );
    }
    if !PC8_SECONDS.contains(&seconds) {
        return r.finish(
            Status::NeedsHuman,
            format!(
                "the model asked for {seconds} s, not above the 20 s inline wait and below the configured timeout"
            ),
        );
    }
    if quit == GaveUp::Client && success {
        return r.finish(
            Status::Fail,
            format!(
                "client gave up on the {seconds} s call ({})",
                outcome.describe()
            ),
        );
    }
    let complete = outcome.succeeded() && long_enough && tool_result.is_some() && success;
    let outlasted_default = !outcome.stream
        && outcome
            .duration_ms
            .is_some_and(|d| d > DEFAULT_REQUEST_TIMER_MS);
    if !complete {
        r.finish(
            Status::NeedsHuman,
            format!(
                "incomplete: {} (gave up: {quit:?}, success result: {success})",
                outcome.describe()
            ),
        )
    } else if outlasted_default {
        r.finish(
            Status::Pass,
            format!(
                "a {seconds} s probe_sleep answered in one JSON body completed: the --mcp-config timeout is honoured"
            ),
        )
    } else {
        r.finish(
            Status::NeedsHuman,
            format!(
                "{seconds} s completes; timeout honoured not shown (the default per-request timer is 60 s)"
            ),
        )
    }
}

/// PC-9: a 49 000-character `probe_big` result reaches the model intact (no file spill).
///
/// Assumption (spec 16 §6.4): Pass when the `tool_result` the model was handed is not an error and is
/// exactly [`probe_big_text`]`(49000)`, and the final reply contains the tail marker
/// ([`probe_big_tail`], `Z0049000`). The tail alone proves nothing: a client that cuts out the middle
/// keeps it. Fail: the model asked for exactly 49,000 characters, the turn succeeded, and the `tool_result`
/// is shorter than the text, names a file, or is an error although the server answered without one.
/// NeedsHuman: no `tool_result` in the stream, another size (a spill at 60,000 or at 4,900 says nothing about
/// 49,000), a text that is neither exact nor shorter, the server's own error (an HTTP or JSON-RPC error,
/// `isError`, no answer), however the CLI hands it to the model, a reply without the tail, or a
/// turn that did not complete. Evidence: the requested size, the `tool_result` length, the reported tail.
pub fn pc_9(run: &ProbeRun, inputs: &CheckInputs<'_>) -> Verdict {
    let mut r = Report::of(run, inputs);
    let Some(c) = main_capture(run) else {
        return r.finish(Status::NeedsHuman, "no capture: the probe did not run");
    };
    let s = Stream::parse(&c.stdout);
    let uses = s.daromadar_tool_uses(PROBE_BIG);
    let calls = tool_calls(&c.server_log, PROBE_BIG);
    let server_chars = calls
        .first()
        .and_then(|e| e.body.pointer("/params/arguments/chars"))
        .and_then(Value::as_u64);
    let chars = uses
        .first()
        .and_then(|u| u.input.get("chars"))
        .and_then(Value::as_u64)
        .or(server_chars);
    let Some(chars) = chars else {
        r.add_exit(c);
        return r.finish(Status::NeedsHuman, "no probe_big call");
    };
    let tail = probe_big_tail(usize::try_from(chars).unwrap_or(usize::MAX));
    let src = r.src(c, files::STDOUT, None);
    r.add("requested chars", chars.to_string(), src);
    let tool_result = uses.first().and_then(|u| s.tool_result_for(&u.id));
    if let Some(tr) = &tool_result {
        let src = r.stdout_src(c, tr.line);
        r.add(
            "tool_result",
            format!(
                "{} chars, is_error={}, ends with {tail}: {}",
                tr.text.chars().count(),
                tr.is_error,
                tr.text.trim_end().ends_with(&tail)
            ),
            src,
        );
    }
    let result = record_result(&mut r, c, &s);
    let reply = result.map_or("", |x| stream::str_of(&x.value, "result"));
    let reported = reply.contains(&tail);
    if let Some(res) = result {
        let src = r.stdout_src(c, res.line);
        let shown: String = reply
            .chars()
            .rev()
            .take(40)
            .collect::<Vec<_>>()
            .into_iter()
            .rev()
            .collect();
        r.add("reply tail", shown, src);
    }
    let Some(tr) = tool_result else {
        return r.finish(
            Status::NeedsHuman,
            outside_reason(c, &s).unwrap_or_else(|| {
                "no tool_result in the stream: what reached the model is not shown".to_owned()
            }),
        );
    };
    if chars != PC9_CHARS {
        return r.finish(
            Status::NeedsHuman,
            format!("the model asked for {chars} chars, not {PC9_CHARS}"),
        );
    }
    if !turn_succeeded(&s) {
        return r.finish(
            Status::NeedsHuman,
            outside_reason(c, &s).unwrap_or_else(|| "the turn did not succeed".to_owned()),
        );
    }
    if !calls.is_empty() && calls.len() != uses.len() {
        return r.finish(
            Status::NeedsHuman,
            format!(
                "{} probe_big call(s) of the model, {} at the server: not one answer to judge",
                uses.len(),
                calls.len()
            ),
        );
    }
    let outcome = calls.first().map(|req| call_outcome(&c.server_log, req));
    let server_error = outcome.as_ref().and_then(|o| o.is_error);
    let expected = probe_big_text(usize::try_from(chars).unwrap_or(usize::MAX).min(200_000));
    let got = tr.text.chars().count();
    let names_a_file = got < expected.len()
        && (tr.text.contains(".txt") || tr.text.contains(".json") || tr.text.contains("file"));
    if tr.text != expected && outcome.as_ref().is_some_and(|o| !o.succeeded()) {
        r.finish(
            Status::NeedsHuman,
            format!(
                "the server itself did not answer with the text ({})",
                outcome.map_or_else(String::new, |o| o.describe())
            ),
        )
    } else if tr.is_error && server_error != Some(false) {
        r.finish(
            Status::NeedsHuman,
            format!("the {chars}-char call ended in an error (server isError: {server_error:?})"),
        )
    } else if tr.is_error || got < expected.len() {
        r.finish(
            Status::Fail,
            format!(
                "the {chars}-char result did not reach the model intact: {got} chars, is_error={}{}",
                tr.is_error,
                if names_a_file { ", names a file" } else { "" }
            ),
        )
    } else if tr.text != expected {
        r.finish(
            Status::NeedsHuman,
            format!("the tool_result has {got} chars but is not exactly the server's text"),
        )
    } else if reported {
        r.finish(
            Status::Pass,
            format!("the 49000-char result reached the model intact ({tail})"),
        )
    } else {
        r.finish(
            Status::NeedsHuman,
            "the tool_result is intact, but the reply does not report the tail (model error or turn incomplete)",
        )
    }
}

/// Records one PC-10 variant and judges it. `None`: the signal was not sent.
///
/// An answer counts only while nothing but the signal can have caused it: the model asked for the full
/// [`PC10_SECONDS`], the server had not answered the call (with a result or an error) when the signal was sent,
/// the CLI names no outside reason ([`outside_reason`]) and was not ended by a signal from elsewhere, the runner
/// had not closed stdin and had sent no other signal, and no wait ran out.
fn signal_status(r: &mut Report, c: &Capture, signal: Signal) -> Option<(Status, String)> {
    let sent = c.signals.iter().find(|s| s.signal == signal)?;
    let s = Stream::parse(&c.stdout);
    let first = s.first_result();
    let src = r.exit_src(c);
    r.add(
        &format!("{} signal", c.variant),
        format!(
            "{} at {} ms; result at {:?} ms, stdin closed at {:?} ms, exit at {:?} ms; {} signal(s) in all",
            signal.name(),
            sent.at_ms,
            c.timings.result_ms,
            c.timings.stdin_closed_ms,
            c.timings.exited_ms,
            c.signals.len()
        ),
        src,
    );
    if let Some(res) = first {
        let src = r.stdout_src(c, res.line);
        r.add(
            &format!("{} result", c.variant),
            result_class(&res.value),
            src,
        );
    }
    r.add_exit(c);
    let calls = tool_calls(&c.server_log, PROBE_SLEEP);
    let Some(call) = calls.first() else {
        return Some((
            Status::NeedsHuman,
            "no probe_sleep call in the log".to_owned(),
        ));
    };
    let outcome = call_outcome(&c.server_log, call);
    let seconds = outcome.arguments.get("seconds").and_then(Value::as_u64);
    let src = r.server_src(c, outcome.request_line);
    r.add(
        &format!("{} probe_sleep", c.variant),
        format!("seconds {seconds:?}: {}", outcome.describe()),
        src,
    );
    if seconds != Some(PC10_SECONDS) || calls.len() != 1 {
        return Some((
            Status::NeedsHuman,
            format!("not one call of {PC10_SECONDS} s, so the signal may not have interrupted it"),
        ));
    }
    // The call must still have been running when the signal was sent: no answer before it, whatever the answer
    // says. Afterwards, and until the result or (without one) the exit, only the answer of a tool that the
    // signal's effect cancelled. When the clocks cannot be related, the order is unknown.
    let wall = |ms: u64| Some(c.spawned_at_ms? + i64::try_from(ms).ok()?);
    let ended_at = c.timings.result_ms.or(c.timings.exited_ms).and_then(wall);
    let answered_at = outcome.duration_ms.map(|d| call.t_ms + d);
    let before = |at: Option<i64>| answered_at.is_some_and(|t| at.is_none_or(|at| t <= at));
    let cancelled = outcome.text.starts_with(SLEEP_CANCELLED);
    if before(wall(sent.at_ms)) || (before(ended_at) && !cancelled) {
        return Some((
            Status::NeedsHuman,
            format!(
                "the call had ended ({}), so the signal did not interrupt it",
                outcome.describe()
            ),
        ));
    }
    if let Some(why) = outside_reason(c, &s).or_else(|| ended_by_another_signal(c)) {
        return Some((Status::NeedsHuman, why));
    }
    let later_signal = c.signals.iter().any(|x| x != sent);
    let early_exit = c.timings.exit_before_stdin_close == Some(true);
    let own_result = first.is_some()
        && c.timings.result_before_stdin_close == Some(true)
        && c.timings.result_ms.is_some_and(|t| t >= sent.at_ms);
    Some(match signal {
        Signal::Int => {
            let later_before_result = c
                .signals
                .iter()
                .any(|x| x != sent && c.timings.result_ms.is_none_or(|t| x.at_ms <= t));
            if own_result && !later_before_result {
                // A result before the signal was ruled out; what follows is clean-up.
                if c.timed_out {
                    (
                        Status::NeedsHuman,
                        format!(
                            "result after SIGINT, but the exit needed the ladder ({})",
                            exit_text(c)
                        ),
                    )
                } else {
                    (
                        Status::Pass,
                        format!("SIGINT ends the turn with a result ({})", exit_text(c)),
                    )
                }
            } else if early_exit && first.is_none() && !later_signal {
                (
                    Status::Fail,
                    format!("SIGINT ended the CLI without a result ({})", exit_text(c)),
                )
            } else if c.timed_out {
                (
                    Status::Fail,
                    "SIGINT did not end the turn within the wait".to_owned(),
                )
            } else {
                (
                    Status::NeedsHuman,
                    "what followed SIGINT may be the runner's clean-up".to_owned(),
                )
            }
        }
        _ => {
            let exited_143 = c
                .exit
                .is_some_and(|e| e.code == Some(143) || e.signal == Some(Signal::Term.number()));
            if c.timed_out || later_signal {
                (
                    Status::Fail,
                    "SIGTERM alone did not end the CLI within the wait".to_owned(),
                )
            } else if !early_exit {
                (
                    Status::NeedsHuman,
                    "the exit came after stdin was closed, so it may be the runner's clean-up"
                        .to_owned(),
                )
            } else if exited_143 && first.is_none() {
                (
                    Status::Pass,
                    format!("SIGTERM exits without a result ({})", exit_text(c)),
                )
            } else {
                (
                    Status::Fail,
                    format!(
                        "SIGTERM: exit {}, result: {}",
                        exit_text(c),
                        first.is_some()
                    ),
                )
            }
        }
    })
}

/// PC-10 (P-CL-06): SIGINT ends the turn with a `result`; SIGTERM exits 143 with none.
///
/// Assumption (research: claude Q3b, spec 05 §4.7), each half judged by `signal_status`. Pass: variant
/// `sigint` printed a `result` after the signal, before the runner closed stdin or sent anything else,
/// and variant `sigterm` got exactly one SIGTERM and exited with code 143 (or signal 15) before stdin was
/// closed, without a `result`, both with the 60 s `probe_sleep` unanswered. Fail: a signal was ignored
/// for the whole wait, or ended the CLI another way. NeedsHuman: a variant missing, its signal not sent,
/// another call than one of 60 s, a call that had ended (also with an error), an outside reason (a turn that
/// failed at the API, a login that expired), a CLI that a signal from elsewhere ended, or an outcome the clean-up
/// can have caused.
/// Evidence: exit codes, result subtypes, signal times (P-CL-06 records the SIGINT exit code).
pub fn pc_10(run: &ProbeRun, inputs: &CheckInputs<'_>) -> Verdict {
    let mut r = Report::of(run, inputs);
    let mut statuses = Vec::new();
    let mut parts = Vec::new();
    for (variant, signal) in [("sigint", Signal::Int), ("sigterm", Signal::Term)] {
        let judged = run
            .variant(variant)
            .and_then(|c| signal_status(&mut r, c, signal));
        match judged {
            Some((status, what)) => {
                statuses.push(status);
                parts.push(what);
            }
            None => {
                statuses.push(Status::NeedsHuman);
                parts.push(format!("{variant} did not run or its signal was not sent"));
            }
        }
    }
    r.finish(super::combine(statuses), parts.join("; "))
}

/// PC-11: `claude auth status --json` in the dedicated `CLAUDE_CONFIG_DIR`.
///
/// Assumption (spec 05 §14.1): JSON with `authMethod` and `loginExpiresAt`, in the logged-in
/// subscription profile. Pass: exit 0, `authMethod` a string that is not `none`, `loginExpiresAt`
/// present, and no field that says logged out. Which `authMethod` a subscription shows is recorded, not
/// assumed. Fail (contradicts §14.1): a logged-in exit 0 with no JSON object, no `authMethod` or no
/// `loginExpiresAt`. NeedsHuman: not run (owner's live run only), a non-zero exit, a command that the runner
/// had to stop, no output, an output that names a login, plan-limit, network or API problem ([`outside_words`])
/// or has an `error`, a field that says logged out, `authMethod` `none` or not a string, or one that names an
/// API key or the Console (§14.1's `api_key` login): that is another profile state, not an answer.
/// Evidence: the key names and the `authMethod` value only when it is enum-like (never e-mail, account
/// or token fields).
pub fn pc_11(run: &ProbeRun, inputs: &CheckInputs<'_>) -> Verdict {
    let mut r = Report::of(run, inputs);
    let Some(c) = main_capture(run) else {
        return r.finish(
            Status::NeedsHuman,
            "not run (the owner's live run executes it)",
        );
    };
    r.add_exit(c);
    let whole = c.stdout.join("\n");
    let parsed = serde_json::from_str::<Value>(whole.trim())
        .ok()
        .filter(Value::is_object)
        .or_else(|| {
            c.stdout
                .iter()
                .filter_map(|l| serde_json::from_str::<Value>(l.trim()).ok())
                .find(Value::is_object)
        });
    let stopped = c.timed_out || !c.signals.is_empty();
    let exit_zero = c.exit.is_some_and(|e| e.code == Some(0)) && !stopped;
    let src = r.src(c, files::STDOUT, None);
    let Some(object) = parsed else {
        r.add_stderr_head(c);
        let outside = outside_words(&whole) || outside_words(&c.stderr);
        return if exit_zero && !outside && !whole.trim().is_empty() {
            r.finish(Status::Fail, "auth status --json printed no JSON object")
        } else {
            r.finish(
                Status::NeedsHuman,
                format!(
                    "auth status gave no answer ({}; names a login, plan-limit, network or API problem: {outside})",
                    exit_text(c)
                ),
            )
        };
    };
    let keys: Vec<&String> = object
        .as_object()
        .map(|m| m.keys().collect())
        .unwrap_or_default();
    r.add("keys", join(&keys), src.clone());
    let expires = object.get("loginExpiresAt").is_some_and(|v| !v.is_null());
    r.add("loginExpiresAt present", expires.to_string(), src.clone());
    let logged_out = object.as_object().is_some_and(|m| {
        m.iter().any(|(key, v)| {
            let key = key.to_ascii_lowercase().replace('_', "");
            v.as_bool() == Some(false)
                && (key.contains("loggedin") || key.contains("authenticated"))
        })
    });
    r.add("says logged out", logged_out.to_string(), src.clone());
    let error = object.get("error").is_some_and(|v| !v.is_null());
    r.add("has an error", error.to_string(), src.clone());
    let shown = match object.get("authMethod") {
        Some(Value::String(method)) if enum_like(method) => method.clone(),
        Some(Value::String(_)) => "<not enum-like>".to_owned(),
        Some(other) => format!("<{}>", type_name(other)),
        None => "<absent>".to_owned(),
    };
    r.add("authMethod", shown.clone(), src);
    if !exit_zero || logged_out || error {
        return r.finish(
            Status::NeedsHuman,
            format!(
                "not a logged-in profile (exit {}, says logged out: {logged_out}, has an error: {error}, authMethod {shown})",
                exit_text(c)
            ),
        );
    }
    let api_key = object
        .get("authMethod")
        .and_then(Value::as_str)
        .map(str::to_ascii_lowercase)
        .is_some_and(|m| m.contains("key") || m.contains("console"));
    if api_key {
        return r.finish(
            Status::NeedsHuman,
            format!("authMethod {shown}: an API key login, not the subscription profile"),
        );
    }
    match object.get("authMethod") {
        None => r.finish(Status::Fail, "auth status --json has no authMethod"),
        Some(Value::String(method)) if !method.is_empty() && method != "none" => {
            if expires {
                r.finish(
                    Status::Pass,
                    format!("auth status --json reports authMethod {shown} and loginExpiresAt"),
                )
            } else {
                r.finish(
                    Status::Fail,
                    format!(
                        "auth status --json reports authMethod {shown} but no loginExpiresAt (spec 05 §14.1)"
                    ),
                )
            }
        }
        Some(_) => r.finish(
            Status::NeedsHuman,
            format!("authMethod {shown}: not the subscription profile"),
        ),
    }
}

/// PC-12 (P-CL-16): `--no-chrome` is accepted with the full recipe.
///
/// Pass (spec 05 §17 P-CL-16: "exit status, no error result"): `system/init` arrived, the turn ended in a
/// successful result and no result reports an error, and the CLI ended with status 0. Fail: startup failed naming
/// the flag, also after init. NeedsHuman: no init for another reason, an error result or no result, a wait of the
/// runner that ran out, an outside reason, another exit status or a crash, or a run without the flag.
/// Evidence: `init.tools` (the flag's effect), the result, exit code.
pub fn pc_12(run: &ProbeRun, inputs: &CheckInputs<'_>) -> Verdict {
    let r = Report::of(run, inputs);
    let Some(c) = main_capture(run) else {
        return r.finish(Status::NeedsHuman, "no capture: the probe did not run");
    };
    if !was_given(c, "--no-chrome") {
        return without_flag(r, "--no-chrome");
    }
    let s = Stream::parse(&c.stdout);
    let Some(init) = s.init() else {
        return without_init(r, c, Some("--no-chrome"), "--no-chrome");
    };
    let mut r = r;
    let src = r.stdout_src(c, init.line);
    r.add(
        "init.tools",
        compact(init.value.get("tools").unwrap_or(&Value::Null)),
        src,
    );
    r.add_exit(c);
    record_result(&mut r, c, &s);
    let error_result = s.results().iter().any(|x| !result_success(&x.value));
    if let Some(why) = outside_reason(c, &s) {
        r.finish(
            Status::NeedsHuman,
            format!("--no-chrome: init arrived; {why}"),
        )
    } else if error_result || c.timed_out {
        r.finish(
            Status::NeedsHuman,
            if error_result {
                "--no-chrome: init arrived, but an error result followed"
            } else {
                "--no-chrome: init arrived, but a wait of the runner ran out"
            },
        )
    } else if option_error(c).is_some_and(|line| line.contains("--no-chrome")) {
        r.add_stderr_head(c);
        r.finish(
            Status::Fail,
            format!(
                "--no-chrome: the CLI rejected it after init ({})",
                exit_text(c)
            ),
        )
    } else if c.exit.and_then(|e| e.code) != Some(0) {
        r.add_stderr_head(c);
        r.finish(
            Status::NeedsHuman,
            format!(
                "--no-chrome: init arrived, but the CLI then ended with {}",
                exit_text(c)
            ),
        )
    } else if !turn_succeeded(&s) {
        r.finish(
            Status::NeedsHuman,
            "--no-chrome: init arrived, but the turn has no result",
        )
    } else {
        r.finish(
            Status::Pass,
            "--no-chrome accepted with the full recipe (init arrived, the turn succeeded)",
        )
    }
}

/// Every `path=value` under a key containing `effort` (ASCII case-insensitive).
fn effort_fields(value: &Value, path: &str, out: &mut Vec<String>) {
    match value {
        Value::Object(map) => {
            for (key, v) in map {
                let p = if path.is_empty() {
                    key.clone()
                } else {
                    format!("{path}.{key}")
                };
                if key.to_ascii_lowercase().contains("effort") {
                    let shown = match v {
                        Value::String(s) if enum_like(s) => s.clone(),
                        Value::String(_) => "<string>".to_owned(),
                        other => compact(other),
                    };
                    out.push(format!("{p}={shown}"));
                } else {
                    effort_fields(v, &p, out);
                }
            }
        }
        Value::Array(items) => {
            for (i, item) in items.iter().enumerate() {
                effort_fields(item, &format!("{path}[{i}]"), out);
            }
        }
        _ => {}
    }
}

/// PC-13 (P-CL-17): `--effort low` is accepted in `-p` mode, and where the applied effort shows.
///
/// Fail: startup failed naming the flag. NeedsHuman otherwise: the CLI was not started with it, the turn did
/// not succeed, no field of `system/init` or `result` shows the effort, a field shows another value than `low`
/// (the flag may have been ignored: the value is in the summary), or a field shows exactly `low`. Never Pass:
/// P-CL-17 asks which levels are accepted, and only `low` is run; a confirmed entry would put `--effort` with
/// any level into the shipped argv (spec 05 §5.1). Evidence: every field whose key contains `effort`.
pub fn pc_13(run: &ProbeRun, inputs: &CheckInputs<'_>) -> Verdict {
    let r = Report::of(run, inputs);
    let Some(c) = main_capture(run) else {
        return r.finish(Status::NeedsHuman, "no capture: the probe did not run");
    };
    if !was_given(c, "--effort") {
        return without_flag(r, "--effort");
    }
    let s = Stream::parse(&c.stdout);
    let Some(init) = s.init() else {
        return without_init(r, c, Some("--effort"), "--effort low");
    };
    let mut r = r;
    let mut found = Vec::new();
    effort_fields(&init.value, "init", &mut found);
    let result = record_result(&mut r, c, &s);
    if let Some(res) = result {
        effort_fields(&res.value, "result", &mut found);
    }
    let src = r.src(c, files::STDOUT, None);
    r.add("effort fields", join(&found), src);
    let success = result.is_some_and(|x| result_success(&x.value));
    let exact = found
        .iter()
        .filter(|f| f.split_once('=').is_some_and(|(_, v)| v == "low"))
        .count();
    let summary = if !success {
        r.add_exit(c);
        outside_reason(c, &s).unwrap_or_else(|| {
            "--effort low: init arrived, but the turn did not succeed".to_owned()
        })
    } else if found.is_empty() {
        "--effort low accepted; no init or result field shows the applied effort; only low was exercised"
            .to_owned()
    } else if exact == found.len() {
        format!(
            "--effort low accepted and shown in {}; only low was exercised",
            join(&found)
        )
    } else {
        format!(
            "--effort low accepted, but a field shows another value: {}; only low was exercised",
            join(&found)
        )
    };
    r.finish(Status::NeedsHuman, summary)
}

/// Whether a value satisfies [`plan::PC14_SCHEMA`]: an object with exactly the key `answer`, whose
/// value is `"yes"` or `"no"`.
fn valid_pc14(value: &Value) -> bool {
    value.as_object().is_some_and(|m| {
        m.len() == 1
            && m.get("answer")
                .and_then(Value::as_str)
                .is_some_and(|a| a == "yes" || a == "no")
    })
}

/// PC-14 (P-CL-18, P-CL-11): `--json-schema` on a tool-less turn.
///
/// Pass: `init.tools == []`, a `success` result, and one top-level result field holds an object
/// valid against [`plan::PC14_SCHEMA`] (its name is the P-CL-11 answer; spec 05 §5.6 calls it
/// `structured_output`). Fail: flag rejected at startup, or `init.tools` not empty, however the turn ended.
/// NeedsHuman: the CLI was not started with the flag, `tools` absent, the turn did not succeed, or no field
/// holds the object (whether the `result` text parses as it is recorded).
pub fn pc_14(run: &ProbeRun, inputs: &CheckInputs<'_>) -> Verdict {
    let r = Report::of(run, inputs);
    let Some(c) = main_capture(run) else {
        return r.finish(Status::NeedsHuman, "no capture: the probe did not run");
    };
    if !was_given(c, "--json-schema") {
        return without_flag(r, "--json-schema");
    }
    let s = Stream::parse(&c.stdout);
    let Some(init) = s.init() else {
        return without_init(r, c, Some("--json-schema"), "--json-schema");
    };
    let mut r = r;
    let src = r.stdout_src(c, init.line);
    let tools = init.value.get("tools").and_then(Value::as_array);
    r.add(
        "init.tools",
        compact(init.value.get("tools").unwrap_or(&Value::Null)),
        src,
    );
    let uses: BTreeSet<String> = s.tool_uses().into_iter().map(|u| u.name).collect();
    if !uses.is_empty() {
        let src = r.src(c, files::STDOUT, None);
        r.add("tool_use names", join(&uses), src);
    }
    let result = record_result(&mut r, c, &s);
    match tools {
        None => return r.finish(Status::NeedsHuman, "init has no tools array"),
        Some(list) if !list.is_empty() => {
            return r.refuted(format!(
                "tool-less --json-schema turn lists {} tool(s)",
                list.len()
            ));
        }
        Some(_) => {}
    }
    let Some(res) = result.filter(|x| result_success(&x.value)) else {
        r.add_exit(c);
        return r.finish(
            Status::NeedsHuman,
            outside_reason(c, &s).unwrap_or_else(|| {
                "--json-schema: init arrived, but the turn did not succeed".to_owned()
            }),
        );
    };
    let field = res.value.as_object().and_then(|m| {
        m.iter()
            .find(|(_, v)| valid_pc14(v))
            .map(|(k, _)| k.clone())
    });
    let text_parses = serde_json::from_str::<Value>(stream::str_of(&res.value, "result"))
        .is_ok_and(|v| valid_pc14(&v));
    let src = r.stdout_src(c, res.line);
    r.add(
        "structured output field",
        field.clone().unwrap_or_else(|| "none".to_owned()),
        src.clone(),
    );
    r.add(
        "result text parses as the object",
        text_parses.to_string(),
        src,
    );
    match field {
        Some(name) => r.finish(
            Status::Pass,
            format!("--json-schema accepted, tools == [], structured output in result.{name}"),
        ),
        None => r.finish(
            Status::NeedsHuman,
            format!("--json-schema accepted; no result field holds the object (text parses: {text_parses})"),
        ),
    }
}

/// P-CL-07: plan limit hit mid-turn without the retry watchdog. Cannot be provoked on purpose.
///
/// Always NeedsHuman: lists any `rate_limit_event` whose status is `rejected`, `system/api_retry`
/// with category (`error`) `rate_limit`, assistant `error: "rate_limit"`, or
/// `result.api_error_status == 429` seen in any scanned Claude capture.
pub fn p_cl_07(run: &ProbeRun, inputs: &CheckInputs<'_>) -> Verdict {
    let mut r = Report::of(run, inputs);
    let captures = scanned_captures(run, inputs);
    let mut seen = 0;
    for c in &captures {
        let s = Stream::parse(&c.stdout);
        for m in &s.messages {
            let hit = match &m.kind {
                Kind::RateLimitEvent => {
                    let status = m
                        .value
                        .pointer("/rate_limit_info/status")
                        .or_else(|| m.value.get("status"))
                        .and_then(Value::as_str);
                    (status == Some("rejected")).then(|| "rate_limit_event rejected".to_owned())
                }
                Kind::System(sub) if sub == "api_retry" => (stream::str_of(&m.value, "error")
                    == "rate_limit")
                    .then(|| "system/api_retry rate_limit".to_owned()),
                Kind::Assistant => (stream::str_of(&m.value, "error") == "rate_limit")
                    .then(|| "assistant error rate_limit".to_owned()),
                Kind::Result => (m.value.get("api_error_status").and_then(Value::as_i64)
                    == Some(429))
                .then(|| {
                    format!(
                        "result {} with api_error_status 429",
                        result_class(&m.value)
                    )
                }),
                _ => None,
            };
            if let Some(what) = hit {
                seen += 1;
                let src = r.stdout_src(c, m.line);
                r.add("rate-limit signal", what, src);
            }
        }
    }
    r.finish(
        Status::NeedsHuman,
        if seen == 0 {
            format!(
                "no plan-limit signal in {} capture(s); cannot be provoked on purpose",
                captures.len()
            )
        } else {
            format!("{seen} rate-limit signal(s) recorded; owner reads the behaviour")
        },
    )
}

/// P-CL-10: `--resume <id>` from a different cwd, after the original turn dir was deleted.
///
/// Assumption (spec 05 §4.11: the turn dir is deleted after each attempt, resume still works): Pass when
/// `system/init.session_id` equals PC-6's, the cwd differs from PC-6's, the result is `success` and the reply
/// holds the texts of PC-6's calls ([`plan::PROMPT_P_CL_10`]: a CLI that starts an empty session under the
/// requested id has the same session id and succeeds too). Fail: the CLI ended by itself, or with an error
/// result from another cwd, and says that the session was not found (and nothing of an outside reason), at most
/// an hour after PC-6's turn (`SESSION_MAX_AGE_MS`): an older session may have been swept. NeedsHuman: any
/// other startup failure or error result (an expired login or a plan limit says nothing about resuming), same
/// cwd (precondition), a PC-6 turn that did not succeed (its session may never have been saved), a different
/// session id with a success (resume may fork), a reply that does not show the restored conversation, or
/// anything incomplete. Evidence: cwd differs, session equal, the error class.
pub fn p_cl_10(run: &ProbeRun, inputs: &CheckInputs<'_>) -> Verdict {
    let mut r = Report::of(run, inputs);
    let Some(c) = main_capture(run) else {
        return r.finish(Status::NeedsHuman, "no capture: the probe did not run");
    };
    let Some(base) = inputs.runs.get("PC-6").and_then(main_capture) else {
        return r.finish(Status::NeedsHuman, "no PC-6 capture to resume");
    };
    r.rests_on(base);
    let s = Stream::parse(&c.stdout);
    let b = Stream::parse(&base.stdout);
    if !turn_succeeded(&b) {
        return r.finish(
            Status::NeedsHuman,
            "PC-6's turn did not succeed, so its session may never have been saved",
        );
    }
    let age_ms = c.spawned_at_ms.zip(base.spawned_at_ms).map(|(a, b)| a - b);
    let fresh = age_ms.is_some_and(|age| (0..=SESSION_MAX_AGE_MS).contains(&age));
    const EXPIRED: &str = "--resume: the session was not found, but PC-6's turn is too old or of an unknown age, so it may have expired; run PC-6 again";
    let Some(init) = s.init() else {
        r.add_exit(c);
        r.add_stderr_head(c);
        let by_itself = c.exit.is_some() && c.signals.is_empty() && !c.timed_out;
        let not_found = session_not_found(c, &s) && by_itself;
        return if not_found && !fresh {
            r.finish(Status::NeedsHuman, EXPIRED)
        } else if not_found {
            r.finish(
                Status::Fail,
                format!("--resume: the session was not found ({})", exit_text(c)),
            )
        } else {
            r.finish(
                Status::NeedsHuman,
                format!(
                    "no system/init ({}){}",
                    exit_text(c),
                    outside_reason(c, &s).map_or_else(String::new, |x| format!("; {x}"))
                ),
            )
        };
    };
    let field = |m: Option<&stream::Message>, k: &str| {
        m.map(|x| stream::str_of(&x.value, k).to_owned())
            .unwrap_or_default()
    };
    let cwd_differs = !same_dir(&field(Some(init), "cwd"), &field(b.init(), "cwd"));
    let same_session = !field(Some(init), "session_id").is_empty()
        && field(Some(init), "session_id") == field(b.init(), "session_id");
    let src = r.stdout_src(c, init.line);
    r.add(
        "cwd differs from PC-6",
        cwd_differs.to_string(),
        src.clone(),
    );
    r.add("same session id as PC-6", same_session.to_string(), src);
    let result = record_result(&mut r, c, &s);
    let restored = restored_texts(&s, base);
    let out_src = r.src(c, files::STDOUT, None);
    r.add(
        "the reply holds the texts of PC-6's calls",
        restored.to_string(),
        out_src,
    );
    let success = result.is_some_and(|x| result_success(&x.value));
    if result.is_some_and(|x| !result_success(&x.value)) {
        r.add_stderr_head(c);
        if session_not_found(c, &s) && cwd_differs && !fresh {
            r.finish(Status::NeedsHuman, EXPIRED)
        } else if session_not_found(c, &s) && cwd_differs {
            r.finish(
                Status::Fail,
                "--resume after deleting the turn dir: the session was not found",
            )
        } else {
            r.finish(
                Status::NeedsHuman,
                outside_reason(c, &s).unwrap_or_else(|| {
                    format!(
                        "the resumed turn ended in an error result that decides nothing (cwd differs: {cwd_differs})"
                    )
                }),
            )
        }
    } else if !cwd_differs {
        r.finish(Status::NeedsHuman, "precondition not met: same cwd as PC-6")
    } else if success && same_session && !restored {
        r.finish(
            Status::NeedsHuman,
            "resume succeeded, but the reply does not show that the conversation was restored",
        )
    } else if success && same_session {
        r.finish(
            Status::Pass,
            "--resume works from a new cwd after the original turn dir was deleted",
        )
    } else if success {
        r.finish(
            Status::NeedsHuman,
            "resume succeeded with a different session id (fork?)",
        )
    } else {
        r.add_exit(c);
        let why = outside_reason(c, &s);
        r.finish(
            Status::NeedsHuman,
            why.unwrap_or_else(|| "the resumed turn did not complete".to_owned()),
        )
    }
}

/// P-CL-12: does the binary self-update in the background; how a version change shows up.
///
/// Reads the [`BinaryObservation`](super::records::BinaryObservation) records (start and end of
/// the invocation). Fail (it self-updates) when size, SHA-256 or the version number differ between start and
/// end, with old and new version and SHA-256. A version is compared only when both ends printed one (a first
/// word of digits and dots): `--version` can print a notice first. NeedsHuman otherwise (unchanged during one run
/// does not prove there is no background update), when a record is missing, or when the two are of different
/// files. Evidence: `(size,
/// mtime, sha256, --version)` at start and end, and whether the version is the certified one.
pub fn p_cl_12(run: &ProbeRun, inputs: &CheckInputs<'_>) -> Verdict {
    let mut r = Report::of(run, inputs);
    let Some(c) = main_capture(run) else {
        return r.finish(Status::NeedsHuman, "no capture: the probe did not run");
    };
    let mut start = None;
    let mut end = None;
    for (line, record) in records(c) {
        if let Record::Binary(obs) = record {
            let src = r.stdout_src(c, line);
            r.add(
                &format!("binary at {:?}", obs.phase).to_ascii_lowercase(),
                format!(
                    "size {}, mtime_ms {}, sha256 {}, version {}",
                    obs.size, obs.mtime_ms, obs.sha256, obs.version
                ),
                src,
            );
            match obs.phase {
                Phase::Start => start = Some(obs),
                Phase::End => end = Some(obs),
            }
        }
    }
    let (Some(a), Some(b)) = (start, end) else {
        return r.finish(Status::NeedsHuman, "start or end observation missing");
    };
    let certified = a
        .version
        .split_whitespace()
        .next()
        .is_some_and(|v| v == inputs.certified_version);
    r.add("start version is certified", certified.to_string(), "");
    if a.path != b.path {
        return r.finish(
            Status::NeedsHuman,
            "the two observations are of different files: nothing to compare",
        );
    }
    let versions = (version_number(&a.version), version_number(&b.version));
    let other_version = matches!(versions, (Some(x), Some(y)) if x != y);
    if a.sha256 != b.sha256 || a.size != b.size || other_version {
        r.finish(
            Status::Fail,
            format!(
                "the binary changed during the run: {} ({}) → {} ({})",
                a.version,
                a.sha256.chars().take(12).collect::<String>(),
                b.version,
                b.sha256.chars().take(12).collect::<String>()
            ),
        )
    } else if versions.0.is_none() || versions.1.is_none() {
        r.finish(
            Status::NeedsHuman,
            "binary unchanged during this run, but --version did not print a version number at both ends",
        )
    } else {
        r.finish(
            Status::NeedsHuman,
            format!(
                "binary unchanged during this run ({}); background update not observed",
                a.version
            ),
        )
    }
}

/// The version number a `--version` text starts with: a first word of digits and dots.
fn version_number(text: &str) -> Option<&str> {
    let word = text.split_whitespace().next()?;
    let number = word.chars().all(|c| c.is_ascii_digit() || c == '.');
    (number && word.starts_with(|c: char| c.is_ascii_digit())).then_some(word)
}

/// P-CL-13: the CLI exits promptly after stdin close following `result`.
///
/// Assumption (spec 05 §4.4 step 8: wait ≤ 10 s): Pass when every scanned Claude capture that
/// closed stdin after its first `result` (and was not signalled before) exited within
/// [`EXIT_AFTER_STDIN_CLOSE_MS`]; Fail when one took longer, was never reaped, or had to be
/// signalled after the close. Only whole captures of the certified version and of a turn that succeeded are
/// measured: how long a CLI takes
/// to end after a login, plan-limit or API error, an exit before stdin was closed, and how it ended when the runner or a signal from elsewhere
/// stopped it, is not the question. NeedsHuman: no such capture. Evidence: the largest gap, how many were left out.
pub fn p_cl_13(run: &ProbeRun, inputs: &CheckInputs<'_>) -> Verdict {
    let mut r = Report::of(run, inputs);
    let mut gaps = Vec::new();
    let mut late = Vec::new();
    let mut left_out = 0;
    for c in scanned_captures(run, inputs) {
        // An exit by a signal that the runner did not send is nobody's answer to the closing of stdin.
        let another_signal = c.exit.is_some_and(|e| e.signal.is_some()) && c.signals.is_empty();
        let succeeded = turn_succeeded(&Stream::parse(&c.stdout));
        let other_version = other_version(c, inputs.certified_version).is_some();
        // It did not wait for the closing of stdin.
        let before_close = c.timings.exit_before_stdin_close == Some(true) && c.signals.is_empty();
        if !c.incomplete.is_empty() || !succeeded || another_signal || other_version || before_close
        {
            left_out += 1;
            continue;
        }
        let t = c.timings;
        let (Some(result_ms), Some(closed)) = (t.result_ms, t.stdin_closed_ms) else {
            continue;
        };
        if closed < result_ms || c.signals.iter().any(|s| s.at_ms <= closed) {
            continue;
        }
        let name = format!("{}/{}", c.probe, c.variant);
        let signalled_after = c.signals.iter().any(|s| s.at_ms > closed);
        match t.exited_ms {
            Some(exited) if !signalled_after => {
                let gap = exited.saturating_sub(closed);
                if gap > EXIT_AFTER_STDIN_CLOSE_MS {
                    late.push(format!("{name}: {gap} ms"));
                }
                gaps.push((gap, name));
            }
            _ => late.push(format!("{name}: had to be signalled or was not reaped")),
        }
    }
    let largest = gaps.iter().max_by_key(|(g, _)| *g);
    if let Some((gap, name)) = largest {
        r.add(
            "largest exit gap after stdin close",
            format!("{gap} ms ({name})"),
            "",
        );
    }
    r.add("captures measured", gaps.len().to_string(), "");
    r.add(
        "captures without a successful turn of the certified version that stdin's closing ended, left out",
        left_out.to_string(),
        "",
    );
    if !late.is_empty() {
        r.add("late exits", join(&late), "");
        r.finish(
            Status::Fail,
            format!(
                "a CLI did not exit within 10 s of stdin close: {}",
                join(&late)
            ),
        )
    } else if gaps.is_empty() {
        r.finish(
            Status::NeedsHuman,
            "no capture closed stdin after a successful result",
        )
    } else {
        r.finish(
            Status::Pass,
            format!(
                "exit within 10 s of stdin close in {} capture(s) (largest {} ms)",
                gaps.len(),
                largest.map_or(0, |(g, _)| *g)
            ),
        )
    }
}

/// Which of `system/init` and the first `result` came first on stdout.
fn init_and_result_order(s: &Stream) -> &'static str {
    match (s.init(), s.first_result()) {
        (Some(init), Some(result)) if init.line < result.line => "init before result",
        (Some(_), Some(_)) => "result before init",
        (Some(_), None) => "init, no result",
        (None, Some(_)) => "result, no init",
        (None, None) => "neither init nor result",
    }
}

/// Records what one variant of P-CL-19 printed; returns its part of the summary.
fn failed_start_facts(r: &mut Report, c: &Capture) -> String {
    let s = Stream::parse(&c.stdout);
    let name = c.variant.clone();
    let out = r.src(c, files::STDOUT, None);
    let order = init_and_result_order(&s);
    r.add(&format!("{name} order"), order, out.clone());
    let before_prompt = c
        .timings
        .init_before_prompt
        .map_or_else(|| "no init".to_owned(), |b| b.to_string());
    let src = r.exit_src(c);
    r.add(
        &format!("{name} init before the prompt"),
        before_prompt,
        src,
    );
    if let Some(init) = s.init() {
        let source = match stream::str_of(&init.value, "apiKeySource") {
            "" => "absent",
            text if enum_like(text) => text,
            _ => "not an enum value",
        };
        let src = r.stdout_src(c, init.line);
        r.add(&format!("{name} init.apiKeySource"), source, src);
    }
    let mut class = "none".to_owned();
    if let Some(result) = s.first_result() {
        class = result_class(&result.value);
        let status = result
            .value
            .get("api_error_status")
            .filter(|v| !v.is_null())
            .map_or_else(String::new, |v| {
                format!(", api_error_status {}", compact(v))
            });
        let src = r.stdout_src(c, result.line);
        r.add(
            &format!("{name} result"),
            format!("{class}{status}"),
            src.clone(),
        );
        for key in ["result", "errors"] {
            let text = match result.value.get(key) {
                None | Some(Value::Null) => continue,
                Some(Value::String(text)) => text.clone(),
                Some(other) => compact(other),
            };
            r.add(&format!("{name} {key} text"), text_head(&text), src.clone());
        }
    }
    for m in s.messages.iter().filter(|m| m.kind == Kind::Assistant) {
        let error = stream::str_of(&m.value, "error");
        if enum_like(error) {
            let src = r.stdout_src(c, m.line);
            r.add(&format!("{name} assistant error"), error, src);
        }
    }
    if let Some(line) = other_lines(c, &s).map(str::trim).find(|l| !l.is_empty()) {
        r.add(&format!("{name} non-JSON stdout"), text_head(line), out);
    }
    r.add_exit(c);
    r.add_stderr_head(c);
    let src = r.exit_src(c);
    r.add(
        &format!("{name} prompt written"),
        c.timings.prompt_written_ms.is_some().to_string(),
        src,
    );
    let not_asked = if turn_succeeded(&s) {
        Some("the turn succeeded".to_owned())
    } else if name == "logged-out" {
        limit_or_outage(c, &s)
    } else {
        outside_reason(c, &s)
    };
    let waited = if c.timed_out {
        ", a wait of the runner ran out"
    } else {
        ""
    };
    if let Some(why) = not_asked {
        let src = r.exit_src(c);
        r.add(&format!("{name} outside reason"), &why, src);
        return format!("{name}: did not ask its question ({why}){waited}");
    }
    format!("{name}: {order}, result {class}, {}{waited}", exit_text(c))
}

/// Why a start without a login says nothing about a missing login: a plan limit, a 429 or a 5xx. (Any other API error
/// or login message is what the variant is there to record.)
fn limit_or_outage(c: &Capture, s: &Stream) -> Option<String> {
    const WORDS: &[&str] = &[
        "usage limit",
        "session limit",
        "weekly limit",
        "rate limit",
        "rate_limit",
        "quota",
        "overloaded",
        "internal server error",
        "service unavailable",
    ];
    let says = |text: &str| {
        let lower = text.to_ascii_lowercase();
        WORDS.iter().any(|word| lower.contains(word))
    };
    let of_message = |m: &stream::Message| match &m.kind {
        Kind::Result => {
            let status = m.value.get("api_error_status").and_then(Value::as_i64);
            matches!(status, Some(429 | 500..=599))
                || ["result", "errors"]
                    .iter()
                    .filter_map(|key| m.value.get(*key))
                    .any(|v| says(&compact(v)))
        }
        Kind::Assistant => says(stream::str_of(&m.value, "error")),
        Kind::RateLimitEvent => {
            let status = m
                .value
                .pointer("/rate_limit_info/status")
                .or_else(|| m.value.get("status"));
            status.and_then(Value::as_str) == Some("rejected")
        }
        _ => false,
    };
    let hit = s.messages.iter().any(of_message) || says(&c.stderr) || other_lines(c, s).any(says);
    hit.then(|| "a plan limit, rate limit or API outage".to_owned())
}

/// The scrubbed head of a text that the CLI printed.
fn text_head(text: &str) -> String {
    clip(&scrub(text.trim()), 200)
}

/// P-CL-19: what a `--resume` of a session that does not exist and a logged-out profile print, and whether
/// `system/init` comes before the error `result` (spec 05 §5.5 rule 5).
///
/// Always NeedsHuman: it records facts. Per variant (`missing-session`, `logged-out`): which of `system/init` and the
/// first `result` came first, whether init came before the prompt, `apiKeySource`, the class of the result
/// (`subtype`, `is_error`, `api_error_status`, an assistant `error`), the head of its text and of the other output
/// (scrubbed), whether a prompt was written, the exit status, and whether a wait of the runner ran out. A variant "did
/// not ask its question" when its turn succeeded (the CLI then started a session, or found a login), when
/// `missing-session` names an outside reason ([`outside_reason`]), or when `logged-out` met a plan limit, a 429 or a 5xx.
pub fn p_cl_19(run: &ProbeRun, inputs: &CheckInputs<'_>) -> Verdict {
    let mut r = Report::of(run, inputs);
    let mut parts = Vec::new();
    for (variant, flag) in [("missing-session", Some("--resume")), ("logged-out", None)] {
        match run.variant(variant) {
            None => parts.push(format!("{variant}: not run")),
            Some(c) if flag.is_some_and(|flag| !was_given(c, flag)) => {
                parts.push(format!("{variant}: started without its flag"));
            }
            Some(c) => parts.push(failed_start_facts(&mut r, c)),
        }
    }
    r.finish(Status::NeedsHuman, parts.join("; "))
}

/// Whether a stdin line is an `initialize` control request.
fn is_initialize_request(line: &str) -> bool {
    serde_json::from_str::<Value>(line).is_ok_and(|v| {
        stream::str_of(&v, "type") == "control_request"
            && v.pointer("/request/subtype").and_then(Value::as_str) == Some("initialize")
    })
}

/// How many tools a message lists: the entries of every array under a key `tools`, else the strings that name a
/// daromadar tool (`mcp__daromadar__…`) anywhere in it. `0` when it lists none.
fn tools_listed(value: &Value) -> usize {
    fn arrays(value: &Value, out: &mut usize) {
        match value {
            Value::Object(map) => {
                for (key, v) in map {
                    match v {
                        Value::Array(items) if key == "tools" => *out += items.len(),
                        _ => arrays(v, out),
                    }
                }
            }
            Value::Array(items) => items.iter().for_each(|v| arrays(v, out)),
            _ => {}
        }
    }
    fn names(value: &Value, out: &mut usize) {
        match value {
            Value::String(text) if text.starts_with(DAROMADAR_TOOL_PREFIX) => *out += 1,
            Value::Object(map) => map.values().for_each(|v| names(v, out)),
            Value::Array(items) => items.iter().for_each(|v| names(v, out)),
            _ => {}
        }
    }
    let mut count = 0;
    arrays(value, &mut count);
    if count == 0 {
        names(value, &mut count);
    }
    count
}

/// `before the prompt`, `after the prompt` or `none`, from a timing recorded as it happened.
fn when(before_prompt: Option<bool>) -> &'static str {
    match before_prompt {
        Some(true) => "before the prompt",
        Some(false) => "after the prompt",
        None => "none",
    }
}

/// P-CL-20 (spec 05 §17, §5.5): does an `initialize` control request, written as the first stdin line before any
/// user message, make the CLI report its tools (`system/init`, or a `control_response` that lists them) before it
/// gets the prompt?
///
/// Always NeedsHuman: it records facts, and the summary starts with the answer, "tools reported before the prompt:
/// yes, via <system/init | control_response>" or "no". Evidence: whether the request was the first stdin line; per
/// `control_response`, its subtype, whether it came before the prompt (the runner's timings), how many tools it
/// lists, and the keys of its answer (names only, never values: an answer can name the account); whether
/// `system/init` came before the prompt and how many daromadar tools it lists; whether a prompt was written; the
/// result class and the exit status. "Did not ask its question" when the request was not the first stdin line, or
/// when no prompt was written and nothing came before it (the CLI ended or failed first).
pub fn p_cl_20(run: &ProbeRun, inputs: &CheckInputs<'_>) -> Verdict {
    let mut r = Report::of(run, inputs);
    let Some(c) = main_capture(run) else {
        return r.finish(Status::NeedsHuman, "no capture: the probe did not run");
    };
    let s = Stream::parse(&c.stdout);
    let asked = c.stdin.first().is_some_and(|l| is_initialize_request(l));
    let src = r.src(c, files::STDIN, Some(1));
    r.add(
        "initialize request as the first stdin line",
        asked.to_string(),
        src,
    );
    let mut via = Vec::new();
    let answers = s.of_kind(&Kind::ControlResponse);
    for (index, m) in answers.iter().enumerate() {
        let subtype = match m.value.pointer("/response/subtype").and_then(Value::as_str) {
            Some(text) if enum_like(text) => text,
            Some(_) => "not an enum value",
            None => "absent",
        };
        let listed = tools_listed(&m.value);
        let keys = m
            .value
            .pointer("/response/response")
            .or_else(|| m.value.get("response"))
            .and_then(Value::as_object)
            .map(|o| join(o.keys().filter(|k| enum_like(k))))
            .unwrap_or_else(|| "none".to_owned());
        let before = (index == 0)
            .then_some(c.timings.control_response_before_prompt)
            .flatten();
        if before == Some(true) && listed > 0 {
            via.push("control_response");
        }
        let src = r.stdout_src(c, m.line);
        r.add(
            "control_response",
            format!(
                "subtype {subtype}, {}, lists {listed} tool(s), keys: {keys}",
                if index == 0 { when(before) } else { "later" }
            ),
            src,
        );
    }
    let init_before = c.timings.init_before_prompt;
    let init_tools = s.init().map(|init| {
        stream::init_tools(&init.value)
            .iter()
            .filter(|t| t.starts_with(DAROMADAR_TOOL_PREFIX))
            .count()
    });
    if let Some(init) = s.init() {
        let src = r.stdout_src(c, init.line);
        r.add(
            "system/init",
            format!(
                "{}, lists {} daromadar tool(s)",
                when(init_before),
                init_tools.unwrap_or(0)
            ),
            src,
        );
    }
    if init_before == Some(true) && init_tools.is_some_and(|n| n > 0) {
        via.insert(0, "system/init");
    }
    let prompted = c.timings.prompt_written_ms.is_some();
    let src = r.exit_src(c);
    r.add("prompt written", prompted.to_string(), src);
    let result = record_result(&mut r, c, &s).map(|m| result_class(&m.value));
    r.add_exit(c);
    r.add_stderr_head(c);
    let first_answer = when(c.timings.control_response_before_prompt);
    let facts = format!(
        "control_response: {}; system/init: {}; result {}, {}",
        if answers.is_empty() {
            "none"
        } else {
            first_answer
        },
        when(init_before),
        result.unwrap_or_else(|| "none".to_owned()),
        exit_text(c)
    );
    let summary = if !asked {
        format!(
            "did not ask its question: the initialize request was not the first stdin line; {facts}"
        )
    } else if !via.is_empty() {
        format!(
            "tools reported before the prompt: yes, via {}; {facts}",
            via.join(" and ")
        )
    } else if !prompted && answers.is_empty() && s.init().is_none() {
        let why = outside_reason(c, &s).unwrap_or_else(|| exit_text(c));
        format!(
            "did not ask its question: no prompt was written and nothing came before it ({why}); {facts}"
        )
    } else {
        format!("tools reported before the prompt: no; {facts}")
    };
    r.finish(Status::NeedsHuman, summary)
}

/// A command output with every digit written as `9` after scrubbing, so dates, pids and boot
/// times keep their format but not their value.
fn format_only(text: &str) -> String {
    scrub(text.trim())
        .chars()
        .map(|c| if c.is_ascii_digit() { '9' } else { c })
        .collect()
}

/// P-SYS-01: `sysctl -n kern.boottime`, `ps -o lstart= -p`, `ps -o comm= -p` formats on macOS;
/// `/proc/<pid>/stat` starttime and `/proc/<pid>/exe` on Linux, for a CLI started through a script
/// wrapper.
///
/// Reads the runner's `wrapper`, `command` (macOS), `file` and `link` (Linux) records. NeedsHuman
/// (a recording of exact formats) when every command exited 0 with output and every `/proc` read
/// worked; Fail when one failed or printed nothing. NeedsHuman also when nothing can be told from the failure:
/// a command that did not end by itself (no exit code), or a wrapper that was no longer there or whose pid was
/// not recorded. The runner does not reap the wrapper before the end, so one that ended is a zombie: `ps` prints
/// `<defunct>` as its command (or, when it is gone, exits 1 and prints nothing), and what is read of
/// `/proc/<pid>` does not exist (`ENOENT`, `ESRCH`). Evidence: each
/// output with digits replaced by `9` and home paths scrubbed; the wrapper's pid is written `<pid>` in labels.
pub fn p_sys_01(run: &ProbeRun, inputs: &CheckInputs<'_>) -> Verdict {
    let mut r = Report::of(run, inputs);
    let Some(c) = main_capture(run) else {
        return r.finish(Status::NeedsHuman, "no capture: the probe did not run");
    };
    let recs = records(c);
    let pid = recs.iter().find_map(|(_, rec)| match rec {
        Record::Wrapper { pid } => Some(pid.to_string()),
        _ => None,
    });
    let pid_arg = |arg: &str| -> String {
        if pid.as_deref() == Some(arg) {
            "<pid>".to_owned()
        } else {
            arg.to_owned()
        }
    };
    let pid_path = |path: &str| -> String {
        pid.as_ref().map_or_else(
            || path.to_owned(),
            |p| path.replace(&format!("/{p}/"), "/<pid>/"),
        )
    };
    /// What one record shows.
    #[derive(PartialEq, Eq)]
    enum Seen {
        Output,
        Failed,
        /// The reason is not the command's: it was cut short, or the process to look at was gone.
        Nothing,
    }
    const GONE: &[&str] = &["error: No such file or directory", "error: No such process"];
    let read = |path: &str, text: &str| {
        let of_wrapper = pid
            .as_ref()
            .is_none_or(|p| path.contains(&format!("/{p}/")));
        if of_wrapper && GONE.iter().any(|gone| text.starts_with(gone)) {
            Seen::Nothing
        } else if text.trim().is_empty() || text.starts_with("error:") {
            Seen::Failed
        } else {
            Seen::Output
        }
    };
    let mut failed = Vec::new();
    let mut nothing = Vec::new();
    let mut count = 0;
    for (line, record) in &recs {
        let (label, seen, shown) = match record {
            Record::Command(cmd) => {
                let code = cmd.exit.and_then(|e| e.code);
                let label = cmd
                    .env
                    .iter()
                    .map(|(k, v)| format!("{k}={v}"))
                    .chain(cmd.argv.iter().map(|a| pid_arg(a)))
                    .collect::<Vec<_>>()
                    .join(" ");
                let shown = format!(
                    "exit {}: {}",
                    code.map_or_else(|| "none".to_owned(), |x| x.to_string()),
                    format_only(&cmd.stdout)
                );
                let printed = !cmd.stdout.trim().is_empty();
                let of_wrapper = pid.as_ref().is_none_or(|p| cmd.argv.contains(p));
                let zombie = of_wrapper && cmd.stdout.contains("<defunct>");
                let seen = match code {
                    Some(0) if zombie => Seen::Nothing,
                    Some(0) if printed => Seen::Output,
                    None => Seen::Nothing,
                    Some(1) if of_wrapper && !printed => Seen::Nothing,
                    Some(_) => Seen::Failed,
                };
                (label, seen, shown)
            }
            Record::File { path, content } => {
                (pid_path(path), read(path, content), format_only(content))
            }
            Record::Link { path, target } => {
                (pid_path(path), read(path, target), format_only(target))
            }
            Record::Binary(_) | Record::Wrapper { .. } | Record::Exchange(_) => continue,
        };
        count += 1;
        let src = r.stdout_src(c, *line);
        r.add(&label, shown, src);
        match seen {
            Seen::Output => {}
            Seen::Failed => failed.push(label),
            Seen::Nothing => nothing.push(label),
        }
    }
    if count == 0 {
        r.add_exit(c);
        r.finish(Status::NeedsHuman, "no command or /proc records")
    } else if !failed.is_empty() {
        r.finish(
            Status::Fail,
            format!("command(s) failed: {}", join(&failed)),
        )
    } else if !nothing.is_empty() {
        r.finish(
            Status::NeedsHuman,
            format!("cut short, or the wrapper was gone: {}", join(&nothing)),
        )
    } else {
        r.finish(
            Status::NeedsHuman,
            format!("{count} output format(s) recorded; owner copies them into spec 05 §3.2"),
        )
    }
}

#[cfg(test)]
mod tests;
