//! Test support for the evaluators: synthetic captures built from the hand-written artifacts in
//! `xtask/testdata/probes-checks/` (see its README: nothing there is real vendor output).

use std::collections::BTreeMap;
use std::path::PathBuf;

use super::{CheckInputs, plan};
use crate::probes::canary::CanaryReport;
use crate::probes::run::capture::{Capture, ProbeRun, Timings};
use crate::probes::run::spawn::ExitInfo;
use crate::probes::server::log::LogEntry;
use crate::probes::server::tools::expected_tools;

/// The synthetic artifacts, compiled in (no file I/O in the fast tier).
pub(crate) mod data {
    macro_rules! fixture {
        ($name:ident, $file:literal) => {
            pub(crate) const $name: &str =
                include_str!(concat!("../../../testdata/probes-checks/", $file));
        };
    }
    fixture!(ECHO_STDOUT, "claude-echo.stdout.jsonl");
    fixture!(ECHO_SERVER, "claude-echo.server.jsonl");
    fixture!(TWO_ECHO_STDOUT, "claude-two-echo.stdout.jsonl");
    fixture!(TWO_ECHO_SERVER, "claude-two-echo.server.jsonl");
    fixture!(RESUME_STDOUT, "claude-resume.stdout.jsonl");
    fixture!(SLEEP_STDOUT, "claude-sleep.stdout.jsonl");
    fixture!(SLEEP_SERVER, "claude-sleep.server.jsonl");
    fixture!(SIGINT_STDOUT, "claude-sigint.stdout.jsonl");
    fixture!(SIGINT_SERVER, "claude-sigint.server.jsonl");
    fixture!(SIGTERM_STDOUT, "claude-sigterm.stdout.jsonl");
    fixture!(SIGTERM_SERVER, "claude-sigterm.server.jsonl");
    fixture!(AUTH_STATUS, "claude-auth-status.stdout.txt");
    fixture!(JSON_SCHEMA_STDOUT, "claude-json-schema.stdout.jsonl");
    fixture!(UNAUTHORIZED_STDOUT, "claude-unauthorized.stdout.jsonl");
    fixture!(UNAUTHORIZED_SERVER, "claude-unauthorized.server.jsonl");
    fixture!(BINARY_RECORDS, "records-binary.stdout.jsonl");
    fixture!(PROCESS_RECORDS, "records-process-formats.stdout.jsonl");
    fixture!(
        PROCESS_RECORDS_LINUX,
        "records-process-formats-linux.stdout.jsonl"
    );
    fixture!(SELF_TEST_RECORDS, "records-self-test.stdout.jsonl");
    fixture!(SELF_TEST_SERVER, "records-self-test.server.jsonl");
}

/// The turn directory every synthetic init reports as `cwd` (except the resume fixture).
pub(crate) const TURN_DIR: &str = "/DATA/run/probe-synthetic/1-1-t1";

/// Lines of a text.
pub(crate) fn lines(text: &str) -> Vec<String> {
    text.lines().map(str::to_owned).collect()
}

/// A server-log slice from JSONL text.
pub(crate) fn log(text: &str) -> Vec<LogEntry> {
    text.lines()
        .filter(|l| !l.trim().is_empty())
        .map(|l| serde_json::from_str(l).unwrap())
        .collect()
}

/// The command line of a planned variant: the flags that a probe is about, without the rest of the recipe.
fn argv(probe: &str, variant: &str) -> Vec<String> {
    let mut out = vec!["/DATA/bin/claude".to_owned(), "-p".to_owned()];
    let planned = plan::plan(probe).and_then(|p| p.variants.iter().find(|v| v.name == variant));
    if let Some(flags) = planned.map(|v| v.flags) {
        let mut push = |words: &[&str]| out.extend(words.iter().map(|w| (*w).to_owned()));
        if flags.safe_mode {
            push(&["--safe-mode"]);
        }
        if flags.no_chrome {
            push(&["--no-chrome"]);
        }
        if let Some(level) = flags.effort {
            push(&["--effort", level]);
        }
        if let Some(schema) = flags.json_schema {
            push(&["--json-schema", schema]);
        }
    }
    out
}

/// A capture of a completed turn: exit 0, init before prompt, stdin closed after the result.
pub(crate) fn capture(probe: &str, variant: &str, stdout: &str, server: &str) -> Capture {
    Capture {
        probe: probe.to_owned(),
        variant: variant.to_owned(),
        recipe: "claude_full_lockdown".to_owned(),
        cli_version: "2.1.332 (Claude Code)".to_owned(),
        argv: argv(probe, variant),
        turn_dir: PathBuf::from(TURN_DIR),
        stdin: Vec::new(),
        stdout: lines(stdout),
        stderr: String::new(),
        exit: Some(ExitInfo {
            code: Some(0),
            signal: None,
        }),
        signals: Vec::new(),
        timed_out: false,
        timings: Timings {
            first_stdout_ms: Some(900),
            init_ms: Some(1_000),
            init_before_prompt: Some(true),
            control_response_ms: None,
            control_response_before_prompt: None,
            prompt_written_ms: Some(1_100),
            result_ms: Some(9_000),
            result_before_stdin_close: Some(true),
            stdin_closed_ms: Some(9_001),
            exited_ms: Some(9_200),
            exit_before_stdin_close: Some(false),
            watch_complete: None,
        },
        spawned_at_ms: Some(1_000_000),
        server_log: log(server),
        canaries: CanaryReport::default(),
        incomplete: Vec::new(),
        source: None,
    }
}

/// PR-16-08's turn as the spec assumes it: the server listed the four probe tools and every schema tool, init lists
/// them all, and the calls of `plan::PR_16_08_CALLS` reached the server with their arguments (the stream keeps the
/// echo fixture's own call and reply; the evaluator reads the calls from the log).
pub(crate) fn schema_turn() -> Capture {
    use serde_json::{Value, json};

    use crate::probes::server::schemas::{SCHEMA_TOOL_TEXT, schema_tool_names};
    let mut c = capture("PR-16-08", "main", data::ECHO_STDOUT, data::ECHO_SERVER);
    let mut names = expected_tools();
    names.extend(schema_tool_names());
    let mut init: Value = serde_json::from_str(&c.stdout[0]).unwrap();
    let mut in_init: Vec<String> = names
        .iter()
        .map(|n| format!("mcp__daromadar__{n}"))
        .collect();
    in_init.push("EndConversation".to_owned());
    init["tools"] = json!(in_init);
    c.stdout[0] = init.to_string();
    c.server_log[5].body["result"]["tools"] =
        json!(names.iter().map(|n| json!({"name": n})).collect::<Vec<_>>());
    let calls = [
        (
            "probe_schema_workspace_exec",
            json!({"command": "true", "env": {"PROBE": "1"}}),
        ),
        (
            "probe_schema_artifact_read",
            json!({"artifact_id": "00000000-0000-4000-8000-000000000000"}),
        ),
    ];
    let mut entries = Vec::new();
    for (i, (tool, arguments)) in (0u64..).zip(calls) {
        let mut request = c.server_log[8].clone();
        request.seq = 20 + 2 * i;
        request.body["id"] = json!(10 + i);
        request.body["params"]["name"] = json!(tool);
        request.body["params"]["arguments"] = arguments;
        let mut answer = c.server_log[9].clone();
        answer.seq = 21 + 2 * i;
        answer.request_seq = Some(20 + 2 * i);
        answer.body = json!({"jsonrpc": "2.0", "id": 10 + i, "result": {
            "content": [{"type": "text", "text": SCHEMA_TOOL_TEXT}], "isError": false}});
        entries.extend([request, answer]);
    }
    c.server_log.splice(8..10, entries);
    c
}

/// P-CL-20's turn: the `initialize` request was the first stdin line, its `control_response` (listing no tools) came
/// before the prompt, and `system/init` after it.
pub(crate) fn initialize_turn() -> Capture {
    use serde_json::json;
    let mut c = capture(
        "P-CL-20",
        "initialize-first",
        data::ECHO_STDOUT,
        data::ECHO_SERVER,
    );
    let answer = json!({"type": "control_response", "response": {"subtype": "success",
        "request_id": "00000000-0000-7000-8000-000000000020", "response": {"commands": [], "models": []}}});
    c.stdout.insert(0, answer.to_string());
    c.stdin = vec![
        json!({"type": "control_request", "request_id": "00000000-0000-7000-8000-000000000020",
            "request": {"subtype": "initialize"}})
        .to_string(),
        json!({"type": "user", "message": {"role": "user", "content": "synthetic"}}).to_string(),
    ];
    c.timings.control_response_ms = Some(600);
    c.timings.control_response_before_prompt = Some(true);
    c.timings.init_before_prompt = Some(false);
    c.timings.init_ms = Some(2_700);
    c.timings.prompt_written_ms = Some(2_600);
    c
}

/// A probe run of these captures.
pub(crate) fn run_of(probe: &str, captures: Vec<Capture>) -> ProbeRun {
    ProbeRun {
        probe: probe.to_owned(),
        raw_dir: PathBuf::from("target/probes/raw/synthetic"),
        captures,
    }
}

/// Owned evaluator inputs.
#[derive(Debug, Clone, Default)]
pub(crate) struct Inputs {
    pub(crate) runs: BTreeMap<String, ProbeRun>,
    pub(crate) tools: Vec<String>,
}

impl Inputs {
    /// No other runs; the probe server's tools as expected tools.
    pub(crate) fn new() -> Self {
        Self {
            runs: BTreeMap::new(),
            tools: expected_tools(),
        }
    }

    /// Adds another probe's run.
    pub(crate) fn with(mut self, run: ProbeRun) -> Self {
        self.runs.insert(run.probe.clone(), run);
        self
    }

    /// The borrowed form the evaluators take.
    pub(crate) fn get(&self) -> CheckInputs<'_> {
        CheckInputs {
            runs: &self.runs,
            expected_tools: &self.tools,
            certified_version: super::CERTIFIED_CLAUDE_VERSION,
        }
    }
}

/// The labels and observed texts of a verdict, one `label: observed` per line (for asserts).
pub(crate) fn evidence_text(verdict: &super::Verdict) -> String {
    verdict
        .evidence
        .iter()
        .map(|e| format!("{}: {}", e.label, e.observed))
        .collect::<Vec<_>>()
        .join("\n")
}
