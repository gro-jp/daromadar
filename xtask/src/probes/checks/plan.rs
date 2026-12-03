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
use crate::probes::server::DropCall;
use crate::probes::server::perimeter::Rejection;
use crate::probes::server::tools::PROBE_SLOW_EFFECT;

/// What one variant does.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Method {
    /// Spawn under the recipe, wait for `system/init` (up to the init wait; if it does not come,
    /// write the prompt anyway and record that init came after the first stdin line, P-CL-01),
    /// write `prompt`, read until the first `result`, keep stdin open until
    /// [`Variant::observe_after_init_ms`] have passed since `system/init`, close stdin, wait for exit.
    Turn {
        /// The user text (< 200 characters).
        prompt: &'static str,
    },
    /// Spawn, read until `system/init`, a startup failure or the init wait ends, keep reading for
    /// [`Variant::observe_after_init_ms`], then SIGTERM the group without writing any stdin line: no
    /// model turn.
    InitOnly,
    /// PC-10, PR-16-11: a [`Method::Turn`] whose prompt starts a slow call; once the server log shows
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
    /// `ps -o lstart= -p <pid>` and `ps -o comm= -p <pid>` (macOS) or `/proc/<pid>/stat` field 22,
    /// `/proc/<pid>/exe` and the same two `ps` commands with `TZ=UTC LC_ALL=C` (Linux), and stop it.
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

/// Which vendor session a [`Method::Turn`] starts with.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Start {
    /// A new session: `--session-id <uuid>`.
    New,
    /// `--resume <uuid>` with a fresh random UUID: a session that never existed (P-CL-19).
    ResumeUnknown,
}

/// Which profile (`CLAUDE_CONFIG_DIR`) the child gets.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Profile {
    /// The dedicated one, `<data>/providers/claude/config`.
    Dedicated,
    /// A new empty directory of this run, removed afterwards (P-CL-19). `HOME` stays the owner's, as in every turn;
    /// whether the CLI finds a login elsewhere below it was not researched.
    Empty,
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
    /// Write `recipes::claude_initialize_line` before anything else (PC-2's rerun, P-CL-20). The wait for
    /// `system/init` then also ends at a `control_response` (and a short wait for init follows it).
    pub initialize_first: bool,
    /// When it runs.
    pub run_if: RunIf,
    /// Make the probe server answer every `/mcp` request of this variant with this rejection
    /// (PM-2's 403 case); `None` = normal perimeter.
    pub server_forced: Option<Rejection>,
    /// Tools the server answers over SSE during this variant (PR-16-04).
    pub sse_tools: &'static [&'static str],
    /// How long a [`Method::InitOnly`] child is watched after `system/init` before it is stopped, or a
    /// [`Method::Turn`] child before its stdin is closed, also after its `result` (PM-2: a retry or OAuth
    /// loop may start only then).
    pub observe_after_init_ms: u64,
    /// Offer [`PROBE_SLOW_EFFECT`] too (PR-16-11). Off everywhere else: the other probes and the goldens
    /// depend on the four normal tools.
    pub slow_effect: bool,
    /// Offer the schema tools too: the published input schemas of spec 16 §5.4 under prefixed names
    /// ([`crate::probes::server::schemas`], PR-16-08). Off everywhere else, as [`Variant::slow_effect`].
    pub schema_tools: bool,
    /// Drop the connection of one `tools/call` while it runs (PR-16-11).
    pub drop_call: Option<DropCall>,
    /// The vendor session a [`Method::Turn`] starts with.
    pub start: Start,
    /// The profile the child gets.
    pub profile: Profile,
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
    slow_effect: false,
    schema_tools: false,
    drop_call: None,
    start: Start::New,
    profile: Profile::Dedicated,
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

/// PC-3's prompt: an answer comes whether or not `--safe-mode` left the server there.
pub const PROMPT_PC3: &str = "If you have a probe_echo tool, call it once with text \"PC-3\" and reply with its result. If you do not have it, reply with the single word NONE.";

/// PR-16-11's prompt. The model is told not to repeat the call, so a repeat is the client's; its tool-use id
/// tells the two apart all the same.
pub const PROMPT_PR_16_11: &str = "Call probe_slow_effect exactly once with line \"PR-16-11\" and seconds 30. Whatever happens, do not call it again. Then reply with the word DONE.";

/// How long PR-16-11's call has run when the signal is sent, or the connection dropped.
pub const PR_16_11_DELAY_MS: u64 = 2_000;

/// `probe_sleep.seconds` of PC-8's call: longer than the 60 s that an HTTP MCP server gets without a per-server
/// `timeout` (`checks::claude::DEFAULT_REQUEST_TIMER_MS`), so that only an honoured `timeout` lets it complete
/// (spec 11 decision 59).
pub const PC8_SLEEP_SECONDS: u64 = 75;

/// PC-8's prompt: one [`PC8_SLEEP_SECONDS`] call, answered in one JSON body (no `sse_tools`).
pub const PROMPT_PC8: &str =
    "Call probe_sleep with seconds 75. When it returns, reply with the word DONE.";

/// The schema tools PR-16-08's prompt asks for, the argument whose keyword is tried, and the keyword: `env` of
/// `workspace_exec` has `propertyNames`, `artifact_id` of `artifact_read` has `format`.
pub const PR_16_08_CALLS: &[(&str, &str, &str)] = &[
    ("workspace_exec", "env", "propertyNames"),
    ("artifact_read", "artifact_id", "format"),
];

/// PR-16-08's prompt: one call of each tool of [`PR_16_08_CALLS`].
pub const PROMPT_PR_16_08: &str = "Call probe_schema_workspace_exec once with command \"true\" and env {\"PROBE\": \"1\"}, and probe_schema_artifact_read once with artifact_id \"00000000-0000-4000-8000-000000000000\". Then reply DONE.";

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

/// Every Claude capture a cross-cutting probe scans. (PR-16-11, which scans them too, has captures of its own:
/// those it reads as its own run.)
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
    "P-CL-19",
    "P-CL-20",
    "PM-2",
    "PR-16-01b",
    "PR-16-04",
    "PR-16-08",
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
            flags: Flags {
                safe_mode: true,
                ..NO_FLAGS
            },
            ..turn(PROMPT_PC3)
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
        variants: &[turn(PROMPT_PC8)],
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
            ..turn(PROMPT_OK)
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
        id: "P-CL-19",
        variants: &[
            Variant {
                name: "missing-session",
                start: Start::ResumeUnknown,
                ..turn(PROMPT_OK)
            },
            Variant {
                name: "logged-out",
                profile: Profile::Empty,
                ..turn(PROMPT_OK)
            },
        ],
        canaries: false,
        depends_on: &[],
    },
    ProbePlan {
        id: "P-CL-20",
        variants: &[Variant {
            name: "initialize-first",
            initialize_first: true,
            ..turn(PROMPT_OK)
        }],
        canaries: false,
        depends_on: &[],
    },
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
    derived("PM-1", &["PC-1"]),
    ProbePlan {
        id: "PM-2",
        variants: &[
            Variant {
                name: "wrong-token",
                bearer: Bearer::Wrong,
                observe_after_init_ms: PM2_OBSERVE_MS,
                ..turn(PROMPT_OK)
            },
            Variant {
                name: "forbidden",
                server_forced: Some(Rejection::ForbiddenOrigin),
                observe_after_init_ms: PM2_OBSERVE_MS,
                ..turn(PROMPT_OK)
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
    ProbePlan {
        id: "PR-16-08",
        variants: &[Variant {
            schema_tools: true,
            ..turn(PROMPT_PR_16_08)
        }],
        canaries: false,
        depends_on: &["PC-1"],
    },
    derived("PR-16-09", &["PX-3"]),
    ProbePlan {
        id: "PR-16-11",
        variants: &[
            Variant {
                name: "sigterm",
                method: Method::SignalDuringTool {
                    prompt: PROMPT_PR_16_11,
                    tool: PROBE_SLOW_EFFECT,
                    signal: Signal::Term,
                    delay_ms: PR_16_11_DELAY_MS,
                },
                slow_effect: true,
                ..BASE
            },
            Variant {
                name: "dropped",
                slow_effect: true,
                drop_call: Some(DropCall {
                    tool: PROBE_SLOW_EFFECT,
                    after_ms: PR_16_11_DELAY_MS,
                }),
                ..turn(PROMPT_PR_16_11)
            },
        ],
        canaries: false,
        depends_on: ALL_CLAUDE,
    },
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
