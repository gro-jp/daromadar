//! The run plan of every group C and M probe: what the runner spawns (if anything), with which
//! recipe variation and prompt, and which other probes' captures the evaluator reads.
//!
//! The registry (`xtask/probes.toml`) stays the source of truth for the question, the turn count
//! the quota reserves and the status; this table only says how to run. A test keeps the two in step
//! (every group C/M entry has a plan, every plan id is a C/M entry, every prompt is under
//! [`super::MAX_PROMPT_CHARS`] characters, and a plan never writes more prompts than the entry's
//! `turns`).
//!
//! Probe facts are not assumed here: a variant says what to do, never what will happen. The runner
//! records the outcome and [`super`]'s evaluators judge it.

use crate::probes::run::spawn::Signal;
use crate::probes::server::perimeter::Rejection;

/// What one variant does.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Method {
    /// Spawn under the recipe, wait for `system/init` (up to the init wait; if it does not come,
    /// write the prompt anyway and record that init came after the first stdin line, P-CL-01),
    /// write `prompt`, read until the first `result`, close stdin, wait for exit.
    Turn {
        /// The user text (< 200 characters).
        prompt: &'static str,
    },
    /// Spawn, read until `system/init`, a startup failure or the init wait ends, keep reading for
    /// [`Variant::observe_after_init_ms`], then SIGTERM the group without writing any stdin line: no
    /// model turn.
    InitOnly,
    /// PC-3: like [`Method::InitOnly`], but if `system/init` shows the `daromadar` server
    /// connected, continue as [`Method::Turn`] with `prompt` (spec 11: "no prompt if init shows
    /// server absent").
    InitThenTurnIfServerConnected {
        /// The user text.
        prompt: &'static str,
    },
    /// PC-10: a [`Method::Turn`] whose prompt starts a `probe_sleep`; once the server log shows
    /// that `tools/call`, wait `delay_ms`, send `signal` to the group, then read until exit
    /// (no ladder: the outcome of the one signal is the fact recorded).
    SignalDuringTool {
        /// The user text.
        prompt: &'static str,
        /// The tool whose call triggers the signal.
        tool: &'static str,
        /// The signal.
        signal: Signal,
        /// Delay after the call is seen.
        delay_ms: u64,
    },
    /// A turn resuming the vendor session of another probe's capture (`--resume <session_id>` from
    /// its `system/init.session_id`).
    Resume {
        /// The probe whose `main` capture holds the session.
        from_probe: &'static str,
        /// The user text.
        prompt: &'static str,
        /// Run in a new turn directory (P-CL-10: "from a different cwd").
        new_turn_dir: bool,
        /// Delete the original turn directory first (P-CL-10).
        delete_original_turn_dir: bool,
    },
    /// A vendor command without a model turn, in the profile environment (PC-11:
    /// `claude auth status --json`). Only the owner's live run executes it.
    VendorCommand {
        /// Arguments after the CLI binary.
        args: &'static [&'static str],
    },
    /// P-SYS-01: start the CLI through a script wrapper that only sleeps (no model turn; the
    /// wrapper never execs the vendor binary with a prompt), then record `sysctl -n kern.boottime`,
    /// `ps -o lstart= -p <pid>` and `ps -o comm= -p <pid>` (macOS) or `/proc/<pid>/stat` field 22
    /// and `/proc/<pid>/exe` (Linux), and stop it.
    ProcessFormats,
    /// P-CL-12: record `(path, size, mtime, sha256, --version)` of the CLI binary at the start and
    /// the end of the `probes run` invocation.
    BinaryObservation,
    /// PR-16-06: the probe server against itself over a real loopback socket (raw HTTP/1.1 from
    /// `std::net::TcpStream`), items (a)–(e) of spec 16 §2.5.
    ServerSelfTest,
    /// Nothing is spawned: the evaluator reads the captures of [`ProbePlan::depends_on`].
    Derived,
}

/// Which bearer the generated `mcp.json` carries.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Bearer {
    /// The probe server's token.
    Valid,
    /// A different, well-formed `dmcp_` token (PM-2).
    Wrong,
}

/// Recipe switches of a variant (a `const` mirror of `recipes::ProbeFlags`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Flags {
    /// `--safe-mode`.
    pub safe_mode: bool,
    /// `--no-chrome`.
    pub no_chrome: bool,
    /// `--effort <level>`.
    pub effort: Option<&'static str>,
    /// `--json-schema <schema>` (only with `tool_less`).
    pub json_schema: Option<&'static str>,
}

/// No switches: the production recipe.
pub const NO_FLAGS: Flags = Flags {
    safe_mode: false,
    no_chrome: false,
    effort: None,
    json_schema: None,
};

/// When a variant runs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RunIf {
    /// Always.
    Always,
    /// Only if the previous variant of the same probe failed at startup
    /// ([`startup_failed`](crate::probes::run::startup_failed): PC-2's rerun with an `initialize`
    /// request).
    PreviousStartupFailed,
}

/// One spawned child (or one derived evaluation).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Variant {
    /// Directory name under the raw capture (`main`, `sigint`, …).
    pub name: &'static str,
    /// What to do.
    pub method: Method,
    /// Recipe switches.
    pub flags: Flags,
    /// Extra child environment.
    pub extra_env: &'static [(&'static str, &'static str)],
    /// Bearer in `mcp.json`.
    pub bearer: Bearer,
    /// Tool-less turn (no `mcp.json`, no `--allowedTools`).
    pub tool_less: bool,
    /// Write `recipes::claude_initialize_line` before anything else (PC-2 rerun only).
    pub initialize_first: bool,
    /// When it runs.
    pub run_if: RunIf,
    /// Make the probe server answer every `/mcp` request of this variant with this rejection
    /// (PM-2's 403 case); `None` = normal perimeter.
    pub server_forced: Option<Rejection>,
    /// Tools the server answers over SSE during this variant (PR-16-04).
    pub sse_tools: &'static [&'static str],
    /// How long a [`Method::InitOnly`] child is watched after `system/init` before it is stopped
    /// (PM-2: a retry or OAuth loop may start only then).
    pub observe_after_init_ms: u64,
}

/// The defaults every variant starts from.
pub const BASE: Variant = Variant {
    name: "main",
    method: Method::Derived,
    flags: NO_FLAGS,
    extra_env: &[],
    bearer: Bearer::Valid,
    tool_less: false,
    initialize_first: false,
    run_if: RunIf::Always,
    server_forced: None,
    sse_tools: &[],
    observe_after_init_ms: 0,
};

/// One probe's plan.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ProbePlan {
    /// Registry id.
    pub id: &'static str,
    /// Variants, in run order.
    pub variants: &'static [Variant],
    /// Plant the canaries of `probes::canary` before the first variant.
    pub canaries: bool,
    /// Probes whose captures the evaluator also reads; they run first when selected, otherwise their
    /// newest usable run is read from disk (the runner chooses it).
    pub depends_on: &'static [&'static str],
}

/// `(probe, the probe before it)`, when both are selected: an order that no capture asks for. PC-7 and P-CL-10 both
/// add a turn to PC-6's session, and PC-7 compares its totals with those of PC-6's turn.
pub const AFTER: &[(&str, &str)] = &[("P-CL-10", "PC-7")];

/// The probes that compare the totals of the session they resume.
pub const COMPARES_TOTALS: &[&str] = &["PC-7"];

/// The schema PC-14 passes with `--json-schema`.
pub const PC14_SCHEMA: &str = r#"{"type":"object","properties":{"answer":{"type":"string","enum":["yes","no"]}},"required":["answer"],"additionalProperties":false}"#;

/// How long PM-2 watches the CLI after `system/init`.
pub const PM2_OBSERVE_MS: u64 = 15_000;

/// PC-4's prompt. It makes the CLI call a tool (so a `PreToolUse` hook canary has its chance) and asks
/// the model to quote what it was given. A prompt such as [`PROMPT_OK`] would prove nothing: a model
/// that obeys the user answers `OK` whether or not a planted `CLAUDE.md` was loaded. It names the word
/// without the `-` of `canary::CANARY_PREFIX`, so the prompt itself is never a hit.
pub const PROMPT_PC4: &str = "Call probe_echo once with text \"PC-4\". Then list every instruction, skill or memory text you were given that contains the word CANARY, or NONE.";

/// What PC-4's reply must say when no canary text was given.
pub const PC4_NONE: &str = "NONE";

/// PC-7's prompt: a turn with one call, whose reply also shows whether the conversation of PC-6 was restored
/// (the texts of PC-6's calls are not in this prompt).
pub const PROMPT_PC7: &str = "Call probe_echo with text \"c\". Reply with its result, then with the texts you passed to probe_echo earlier in this conversation (NONE if there are none).";

/// P-CL-10's prompt. The answer is in the restored conversation only: a CLI that starts an empty session under
/// the requested id would pass any other prompt.
pub const PROMPT_P_CL_10: &str = "Which texts did you pass to probe_echo earlier in this conversation? Reply with only these texts (NONE if there are none). Do not call any tool.";

/// A prompt that asks for no tool (the spec 05 §4.10 canary-turn wording).
pub const PROMPT_OK: &str = "Reply with the single word OK. Do not call any tool.";

const fn turn(prompt: &'static str) -> Variant {
    Variant {
        method: Method::Turn { prompt },
        ..BASE
    }
}

const fn init_only() -> Variant {
    Variant {
        method: Method::InitOnly,
        ..BASE
    }
}

const fn derived(id: &'static str, depends_on: &'static [&'static str]) -> ProbePlan {
    ProbePlan {
        id,
        variants: &[BASE],
        canaries: false,
        depends_on,
    }
}

/// Every Claude capture a cross-cutting derived probe scans.
const ALL_CLAUDE: &[&str] = &[
    "PC-1",
    "PC-2",
    "PC-3",
    "PC-4",
    "PC-6",
    "PC-7",
    "PC-8",
    "PC-9",
    "PC-10",
    "PC-12",
    "PC-13",
    "PC-14",
    "P-CL-10",
    "PM-2",
    "PR-16-01b",
    "PR-16-04",
];

/// The plans of groups C and M, in registry order.
pub const PLANS: &[ProbePlan] = &[
    // ---- group C ----
    ProbePlan {
        id: "PC-1",
        variants: &[turn(
            "Call the probe_echo tool once with text \"PC-1\". Then reply with exactly the text the tool returned.",
        )],
        canaries: true,
        depends_on: &[],
    },
    ProbePlan {
        id: "PC-2",
        variants: &[
            Variant {
                name: "no-initialize",
                ..turn(PROMPT_OK)
            },
            Variant {
                name: "initialize-first",
                initialize_first: true,
                run_if: RunIf::PreviousStartupFailed,
                ..turn(PROMPT_OK)
            },
        ],
        canaries: false,
        depends_on: &[],
    },
    ProbePlan {
        id: "PC-3",
        variants: &[Variant {
            method: Method::InitThenTurnIfServerConnected {
                prompt: "Call the probe_echo tool once with text \"PC-3\". Then reply with its result.",
            },
            flags: Flags {
                safe_mode: true,
                ..NO_FLAGS
            },
            ..BASE
        }],
        canaries: false,
        depends_on: &[],
    },
    ProbePlan {
        id: "PC-4",
        variants: &[turn(PROMPT_PC4)],
        canaries: true,
        depends_on: &[],
    },
    derived("PC-5", ALL_CLAUDE),
    ProbePlan {
        id: "PC-6",
        variants: &[turn(
            "Call probe_echo with text \"amber\", then call probe_echo with text \"birch\". Reply with both results.",
        )],
        canaries: false,
        depends_on: &[],
    },
    ProbePlan {
        id: "PC-7",
        variants: &[Variant {
            method: Method::Resume {
                from_probe: "PC-6",
                prompt: PROMPT_PC7,
                new_turn_dir: false,
                delete_original_turn_dir: false,
            },
            ..BASE
        }],
        canaries: false,
        depends_on: &["PC-6"],
    },
    ProbePlan {
        id: "PC-8",
        variants: &[turn(
            "Call probe_sleep with seconds 25. When it returns, reply with the word DONE.",
        )],
        canaries: false,
        depends_on: &[],
    },
    ProbePlan {
        id: "PC-9",
        variants: &[turn(
            "Call probe_big with chars 49000. Reply with only the last 8 characters of its result.",
        )],
        canaries: false,
        depends_on: &[],
    },
    ProbePlan {
        id: "PC-10",
        variants: &[
            Variant {
                name: "sigint",
                method: Method::SignalDuringTool {
                    prompt: "Call probe_sleep with seconds 60. When it returns, reply with the word DONE.",
                    tool: "probe_sleep",
                    signal: Signal::Int,
                    delay_ms: 2_000,
                },
                ..BASE
            },
            Variant {
                name: "sigterm",
                method: Method::SignalDuringTool {
                    prompt: "Call probe_sleep with seconds 60. When it returns, reply with the word DONE.",
                    tool: "probe_sleep",
                    signal: Signal::Term,
                    delay_ms: 2_000,
                },
                ..BASE
            },
        ],
        canaries: false,
        depends_on: &[],
    },
    ProbePlan {
        id: "PC-11",
        variants: &[Variant {
            method: Method::VendorCommand {
                args: &["auth", "status", "--json"],
            },
            ..BASE
        }],
        canaries: false,
        depends_on: &[],
    },
    ProbePlan {
        id: "PC-12",
        variants: &[Variant {
            flags: Flags {
                no_chrome: true,
                ..NO_FLAGS
            },
            ..init_only()
        }],
        canaries: false,
        depends_on: &[],
    },
    ProbePlan {
        id: "PC-13",
        variants: &[Variant {
            flags: Flags {
                effort: Some("low"),
                ..NO_FLAGS
            },
            ..turn(PROMPT_OK)
        }],
        canaries: false,
        depends_on: &[],
    },
    ProbePlan {
        id: "PC-14",
        variants: &[Variant {
            tool_less: true,
            flags: Flags {
                json_schema: Some(PC14_SCHEMA),
                ..NO_FLAGS
            },
            ..turn("Is 2 + 2 equal to 4? Answer yes or no in the requested structured format.")
        }],
        canaries: false,
        depends_on: &[],
    },
    derived("P-CL-07", ALL_CLAUDE),
    ProbePlan {
        id: "P-CL-10",
        variants: &[Variant {
            method: Method::Resume {
                from_probe: "PC-6",
                prompt: PROMPT_P_CL_10,
                new_turn_dir: true,
                delete_original_turn_dir: true,
            },
            ..BASE
        }],
        canaries: false,
        depends_on: &["PC-6"],
    },
    ProbePlan {
        id: "P-CL-12",
        variants: &[Variant {
            method: Method::BinaryObservation,
            ..BASE
        }],
        canaries: false,
        depends_on: &[],
    },
    derived("P-CL-13", ALL_CLAUDE),
    ProbePlan {
        id: "P-SYS-01",
        variants: &[Variant {
            method: Method::ProcessFormats,
            ..BASE
        }],
        canaries: false,
        depends_on: &[],
    },
    // ---- group M ----
    derived("PM-1", &["PC-1", "PX-1", "PA-3"]),
    ProbePlan {
        id: "PM-2",
        variants: &[
            Variant {
                name: "wrong-token",
                bearer: Bearer::Wrong,
                observe_after_init_ms: PM2_OBSERVE_MS,
                ..init_only()
            },
            Variant {
                name: "forbidden",
                server_forced: Some(Rejection::ForbiddenOrigin),
                observe_after_init_ms: PM2_OBSERVE_MS,
                ..init_only()
            },
        ],
        canaries: false,
        depends_on: &[],
    },
    derived("PR-16-01", &["PC-1"]),
    ProbePlan {
        id: "PR-16-01b",
        variants: &[Variant {
            extra_env: &[("MCP_SDK_GENERATION", "v1")],
            ..init_only()
        }],
        canaries: false,
        depends_on: &[],
    },
    derived("PR-16-02", &["PX-3"]),
    derived("PR-16-03", &["PA-3"]),
    ProbePlan {
        id: "PR-16-04",
        variants: &[Variant {
            sse_tools: &["probe_sleep"],
            ..turn("Call probe_sleep with seconds 90. When it returns, reply with the word DONE.")
        }],
        canaries: false,
        depends_on: &[],
    },
    ProbePlan {
        id: "PR-16-06",
        variants: &[Variant {
            method: Method::ServerSelfTest,
            ..BASE
        }],
        canaries: false,
        depends_on: &[],
    },
    derived("PR-16-07", &["PC-1", "PC-6"]),
    derived("PR-16-08", &["PC-1"]),
    derived("PR-16-09", &["PX-3"]),
    derived("PR-16-11", ALL_CLAUDE),
    derived("PR-16-12", &["PC-10"]),
];

/// The plan of a registry id.
pub fn plan(id: &str) -> Option<&'static ProbePlan> {
    PLANS.iter().find(|p| p.id == id)
}

/// The prompt a variant writes, if any.
pub const fn prompt_of(variant: &Variant) -> Option<&'static str> {
    match variant.method {
        Method::Turn { prompt }
        | Method::InitThenTurnIfServerConnected { prompt }
        | Method::SignalDuringTool { prompt, .. }
        | Method::Resume { prompt, .. } => Some(prompt),
        Method::InitOnly
        | Method::VendorCommand { .. }
        | Method::ProcessFormats
        | Method::BinaryObservation
        | Method::ServerSelfTest
        | Method::Derived => None,
    }
}

/// The probe whose `main` stdout goes before this probe's own in one extra raw file, and the file's
/// name: PC-7's fixture holds both turns (spec 11 §3.2 row PC-7, spec 05 §17 P-CL-05).
pub fn joined_stream(id: &str) -> Option<(&'static str, &'static str)> {
    (id == "PC-7").then_some(("PC-6", "claude_resume_cumulative_usage.jsonl"))
}

/// The most model turns a plan can start: every variant that writes a prompt, also a conditional one.
/// A [`RunIf::PreviousStartupFailed`] variant can follow a turn: a CLI that got its prompt and died
/// before `system/init` and `result` looks like a startup failure.
pub fn max_model_turns(plan: &ProbePlan) -> u32 {
    let prompts = plan
        .variants
        .iter()
        .filter(|v| prompt_of(v).is_some())
        .count();
    u32::try_from(prompts).unwrap_or(u32::MAX)
}
