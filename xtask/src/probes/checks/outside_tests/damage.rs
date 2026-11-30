//! What can happen to a capture that has nothing to do with the probed fact.

use std::sync::LazyLock;

use serde_json::{Value, json};

use super::worlds::{code, killed, no_result, sent};
use super::{Kind, is_result};
use crate::probes::run::capture::{Capture, Timings};
use crate::probes::run::spawn::{ExitInfo, Signal};

/// One thing that can happen. `class` is the letter of the module docs of `outside_tests`; `E` is the part of
/// (e) in which the runner's wait ran out, `u` an error result that gives no reason. `always`: the fast tier
/// does it too, the slow tier does all.
pub(super) struct Damage {
    pub(super) class: char,
    pub(super) always: bool,
    /// It happens only to a capture that has a result.
    pub(super) to_a_result: bool,
    pub(super) name: String,
    pub(super) apply: Box<dyn Fn(&mut Capture) + Send + Sync>,
}

impl Damage {
    fn new(
        class: char,
        name: impl Into<String>,
        apply: impl Fn(&mut Capture) + Send + Sync + 'static,
    ) -> Self {
        Self {
            class,
            always: true,
            to_a_result: false,
            name: name.into(),
            apply: Box::new(apply),
        }
    }

    /// The fast tier does it only `if` that holds.
    fn fast(self, always: bool) -> Self {
        Self { always, ..self }
    }

    fn with_a_result(self) -> Self {
        Self {
            to_a_result: true,
            ..self
        }
    }

    /// Whether it can happen to `c`.
    pub(super) fn can_hit(&self, c: &Capture) -> bool {
        !self.to_a_result || c.stdout.iter().any(|l| is_result(l))
    }
}

/// Everything that can happen to a capture of this kind.
pub(super) fn all(kind: Kind) -> &'static [Damage] {
    static STREAM: LazyLock<Vec<Damage>> = LazyLock::new(stream);
    static COMMAND: LazyLock<Vec<Damage>> = LazyLock::new(command);
    static RECORDS: LazyLock<Vec<Damage>> = LazyLock::new(records);
    match kind {
        Kind::Stream => &STREAM,
        Kind::Command => &COMMAND,
        Kind::Records => &RECORDS,
    }
}

/// Where the turn was when it failed.
#[derive(Debug, Clone, Copy)]
enum At {
    /// Before the model answered: `system/init`, and no `tools/call`.
    Init,
    /// After everything but the result.
    End,
}

/// The turn goes wrong `at` some point: `lines` are the last that the CLI prints.
fn end_with(c: &mut Capture, at: At, lines: &[String]) {
    match at {
        At::Init => {
            c.stdout.retain(|l| l.contains(r#""subtype":"init""#));
            let is_call = |v: &Value| v.get("method").and_then(Value::as_str) == Some("tools/call");
            let first = c.server_log.iter().position(|e| is_call(&e.body));
            c.server_log.truncate(first.unwrap_or(c.server_log.len()));
        }
        At::End => c.stdout.retain(|l| !is_result(l)),
    }
    c.stdout.extend(lines.iter().cloned());
    if lines.iter().any(|l| is_result(l)) {
        c.timings.result_ms.get_or_insert(9_000);
        c.timings.result_before_stdin_close.get_or_insert(true);
    } else {
        no_result(c);
    }
}

/// The results become errors, and keep everything else they hold (`modelUsage`, the reply, the cost).
fn turn_into(c: &mut Capture, subtype: &str, api_status: Option<u16>) {
    for line in c.stdout.iter_mut().filter(|l| is_result(l)) {
        let mut v: Value = serde_json::from_str(line).unwrap();
        v["subtype"] = json!(subtype);
        v["is_error"] = json!(true);
        v["api_error_status"] = json!(api_status);
        *line = v.to_string();
    }
}

/// The CLI ended by itself before `system/init`.
fn no_start(c: &mut Capture, exit: Option<ExitInfo>, stderr: &str) {
    c.stdout.clear();
    c.stderr = stderr.to_owned();
    c.exit = exit;
    c.signals.clear();
    c.timed_out = false;
    c.timings = Timings::default();
    c.canaries.witnesses.clear();
}

/// The runner stops the CLI (Ctrl-C, or an error of its own).
fn abort(c: &mut Capture, at_ms: u64) {
    c.incomplete = vec!["the runner stopped the CLI: interrupted".into()];
    c.timed_out = true;
    c.signals.push(sent(Signal::Term, at_ms));
    c.exit = killed(15);
    c.timings.exited_ms = Some(at_ms + 100);
    c.timings.exit_before_stdin_close = Some(true);
    if !c.stdout.iter().any(|l| is_result(l)) {
        no_result(c);
    }
}

/// (a) to (c): the lines with which a turn that failed at the API ends.
fn api_errors() -> Vec<(char, &'static str, Vec<Value>)> {
    let status = |status: u16| {
        vec![
            json!({"type": "result", "subtype": "success", "is_error": true,
            "api_error_status": status, "result": "synthetic"}),
        ]
    };
    let says = |text: &str| {
        vec![json!({"type": "result", "subtype": "success", "is_error": true, "result": text})]
    };
    let assistant = |error: &str| {
        let mut lines = says("synthetic");
        lines.insert(
            0,
            json!({"type": "assistant", "error": error, "message": {"id": "msg_e", "content": []}}),
        );
        lines
    };
    let retry =
        |error: &str| vec![json!({"type": "system", "subtype": "api_retry", "error": error})];
    let rejected = vec![
        json!({"type": "rate_limit_event", "rate_limit_info": {"status": "rejected"}}),
        json!({"type": "result", "subtype": "error_during_execution", "is_error": true}),
    ];
    let odd_success = vec![
        json!({"type": "result", "subtype": "success", "is_error": false,
        "api_error_status": 529, "result": "synthetic"}),
    ];
    vec![
        ('a', "result 401", status(401)),
        ('a', "result 403", status(403)),
        ('a', "assistant error", assistant("authentication_failed")),
        (
            'a',
            "result text",
            says("Invalid API key · Please run /login"),
        ),
        ('a', "retries", retry("authentication_failed")),
        ('b', "result 429", status(429)),
        ('b', "rejected", rejected),
        ('b', "assistant error", assistant("rate_limit")),
        (
            'b',
            "result text",
            says("You've hit your session limit · resets 3:45pm"),
        ),
        ('b', "retries", retry("rate_limit")),
        ('b', "billing", assistant("billing_error")),
        ('c', "result 529", status(529)),
        ('c', "result 500", status(500)),
        ('c', "assistant error", assistant("overloaded")),
        (
            'c',
            "result text",
            says("API Error: Connection error. (ECONNRESET)"),
        ),
        ('c', "retries", retry("overloaded")),
        ('c', "a success that carries an API status", odd_success),
    ]
}

/// (a) to (c) as a CLI says them when it gives up at startup: on stderr, or as a line that is not JSON.
const STARTUP_ERRORS: &[(char, &str)] = &[
    ('a', "Invalid API key · Please run /login"),
    ('a', "Error: OAuth session not found"),
    ('a', "errSecInteractionNotAllowed"),
    ('b', "You've hit your weekly limit · resets Mon 12:00am"),
    ('c', "API Error: 529 overloaded_error"),
    ('c', "Error: connect ECONNREFUSED"),
];

/// What can happen to a CLI that prints stream-json.
fn stream() -> Vec<Damage> {
    let mut out = Vec::new();
    for (class, name, lines) in api_errors() {
        let lines: Vec<String> = lines.iter().map(Value::to_string).collect();
        for at in [At::Init, At::End] {
            let lines = lines.clone();
            let fast = match at {
                At::Init => matches!(name, "result 401" | "result 429" | "result 529"),
                At::End => (name, class) == ("result text", 'a'),
            };
            let apply = move |c: &mut Capture| end_with(c, at, &lines);
            out.push(Damage::new(class, format!("{name} at {at:?}"), apply).fast(fast));
        }
    }
    for (class, status) in [('a', 401), ('b', 429), ('c', 529)] {
        let apply = move |c: &mut Capture| turn_into(c, "success", Some(status));
        let name = format!("the result, turned into an error {status}");
        out.push(Damage::new(class, name, apply).with_a_result());
    }
    let unexplained = |c: &mut Capture| turn_into(c, "error_during_execution", None);
    let name = "the result, turned into an error without a reason";
    out.push(Damage::new('u', name, unexplained).with_a_result());
    for &(class, text) in STARTUP_ERRORS {
        let on_stderr = move |c: &mut Capture| no_start(c, code(1), &format!("{text}\n"));
        let on_stdout = move |c: &mut Capture| {
            no_start(c, code(1), "");
            c.stdout = vec![text.to_owned()];
            c.server_log.clear();
        };
        let fast = !text.contains("/login") && !text.contains("529") && !text.contains("errSec");
        out.push(Damage::new(class, format!("at startup: {text}"), on_stderr).fast(fast));
        let fast = text.contains("OAuth");
        out.push(Damage::new(class, format!("on stdout: {text}"), on_stdout).fast(fast));
    }
    // The turn was running (the runner's signals stay), and the CLI ended with a reason of its own.
    for &(class, text) in STARTUP_ERRORS {
        let apply = move |c: &mut Capture| {
            c.stdout.retain(|l| !is_result(l));
            no_result(c);
            c.stderr = format!("{text}\n");
            c.exit = code(1);
            c.timings.exit_before_stdin_close = Some(true);
        };
        out.push(Damage::new(class, format!("in the turn: {text}"), apply).fast(false));
    }
    for (name, exit, stderr) in [
        ("no such program", code(127), ""),
        ("not reaped", None, ""),
        ("killed", killed(9), ""),
        ("crashed", killed(6), "dyld: Library not loaded\n"),
        (
            "an OS error",
            code(1),
            "Error: EINVAL: invalid argument, open '/DATA/x'\n",
        ),
        ("nothing at all", code(0), ""),
    ] {
        let apply = move |c: &mut Capture| {
            no_start(c, exit, stderr);
            c.server_log.clear();
        };
        let fast = name == "an OS error" || name == "nothing at all";
        out.push(Damage::new('d', name, apply).fast(fast));
    }
    let no_init = |c: &mut Capture| {
        no_start(c, killed(15), "");
        c.timed_out = true;
        c.signals = vec![sent(Signal::Term, 60_000)];
        c.server_log.clear();
    };
    out.push(Damage::new('d', "no system/init within the wait", no_init).fast(false));
    for kept in [0, 1, 2, 3] {
        for log in [true, false] {
            let apply = move |c: &mut Capture| {
                c.stdout.truncate(kept);
                if kept == 0 {
                    c.canaries.witnesses.clear();
                }
                if !log {
                    c.server_log.clear();
                }
                abort(c, 8_000);
            };
            let name = format!("interrupted after {kept} line(s), log read: {log}");
            out.push(Damage::new('e', name, apply).fast(kept == 3 && log));
        }
    }
    let before_result = |c: &mut Capture| {
        c.stdout.retain(|l| !is_result(l));
        abort(c, 8_000);
    };
    let while_ending = |c: &mut Capture| {
        abort(c, 9_500);
        c.timings.exit_before_stdin_close = Some(false);
    };
    let killed_by_another = |c: &mut Capture| {
        c.stdout.retain(|l| !is_result(l));
        no_result(c);
        c.exit = killed(9);
        c.timings.exit_before_stdin_close = Some(true);
    };
    let file_missing =
        |c: &mut Capture| c.incomplete = vec!["server.jsonl could not be written".into()];
    out.extend([
        Damage::new('e', "interrupted before the result", before_result).fast(false),
        Damage::new('e', "interrupted while it was ending", while_ending),
        Damage::new('e', "killed by something else", killed_by_another),
        Damage::new('e', "a file of the record is missing", file_missing).fast(false),
        Damage::new('E', "no result within the wait", |c| {
            c.stdout.retain(|l| !is_result(l));
            no_result(c);
            c.timed_out = true;
            c.signals.push(sent(Signal::Term, 46_000));
            c.exit = killed(15);
            c.timings.exit_before_stdin_close = Some(false);
            c.timings.stdin_closed_ms = Some(45_000);
            c.timings.exited_ms = Some(46_100);
        }),
    ]);
    out
}

/// What can happen to `claude auth status --json`.
fn command() -> Vec<Damage> {
    let mut out = Vec::new();
    for (class, stdout, exit) in [
        ('a', r#"{"loggedIn":false,"authMethod":"none"}"#, 1),
        ('a', r#"{"loggedIn":false}"#, 0),
        ('a', r#"{"loggedIn":true,"authMethod":null}"#, 0),
        ('a', "Not logged in. Run the login command first.", 0),
        ('a', "Not logged in. Run the login command first.", 1),
        ('a', "Your session has expired.", 0),
        ('b', "You've hit your weekly limit · resets Mon 12:00am", 0),
        ('c', r#"{"error":"overloaded_error"}"#, 0),
        ('c', "API Error: 529 overloaded_error", 0),
        ('c', "API Error: Connection error. (ECONNRESET)", 1),
    ] {
        let apply = move |c: &mut Capture| {
            c.stdout = vec![stdout.to_owned()];
            c.exit = code(exit);
        };
        out.push(Damage::new(class, format!("{stdout}, exit {exit}"), apply));
    }
    out.push(Damage::new('a', "on stderr only", |c| {
        c.stdout.clear();
        c.stderr = "Please run /login\n".into();
    }));
    out.push(Damage::new('a', "on stderr, beside a text", |c| {
        c.stdout = vec!["No status.".into()];
        c.stderr = "Please run /login\n".into();
    }));
    for (name, exit) in [
        ("no such program", code(127)),
        ("not reaped", None),
        ("killed", killed(9)),
        ("nothing at all", code(0)),
    ] {
        let apply = move |c: &mut Capture| no_start(c, exit, "");
        out.push(Damage::new('d', name, apply));
    }
    for kept in [0, 1, 3, 6] {
        let apply = move |c: &mut Capture| {
            c.stdout.truncate(kept);
            abort(c, 8_000);
        };
        let name = format!("interrupted after {kept} line(s)");
        out.push(Damage::new('e', name, apply));
    }
    out.push(Damage::new('e', "a file of the record is missing", |c| {
        c.incomplete = vec!["stderr.log could not be written".into()];
    }));
    // The ladder's SIGTERM can end in exit 0.
    out.push(Damage::new('E', "still running after the wait", |c| {
        c.timed_out = true;
        c.signals = vec![sent(Signal::Term, 70_000)];
        c.exit = code(0);
    }));
    out
}

/// What can happen to the runner's own records.
fn records() -> Vec<Damage> {
    let mut out = vec![
        Damage::new('d', "nothing was recorded", |c| c.stdout.clear()),
        Damage::new('e', "a file of the record is missing", |c| {
            c.incomplete = vec!["server.jsonl could not be written".into()];
        }),
    ];
    for kept in [1, 2, 3, 8] {
        let apply = move |c: &mut Capture| {
            c.stdout.truncate(kept);
            abort(c, 8_000);
        };
        out.push(Damage::new(
            'e',
            format!("cut after {kept} record(s)"),
            apply,
        ));
    }
    out
}
