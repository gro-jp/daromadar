//! Probe recipes: the exact command line, environment and generated files a vendor CLI is started
//! with (spec 11 §3.2: "builds the per-turn directory and configs exactly as spec 05 prescribes").
//!
//! `xtask/probes.toml` names a recipe per entry (`recipe = "claude_full_lockdown"`); the names are
//! the functions of this file. [`claude_full_lockdown`] is the one place in xtask that writes down
//! spec 05 §4.2 and §5.1–§5.4 (and spec 16 §4.4's `mcp.json`). When `daromadar-providers` implements
//! the Claude adapter (M2), its golden tests compare its argv, env and files against this function's
//! output for the same inputs; a difference is a spec bug or an adapter bug, never silently both.
//!
//! The probe-only switches ([`ProbeFlags`]) are off in the production recipe. Probes turn them on to
//! record what a flag does (PC-3 `--safe-mode`, PC-12 `--no-chrome`, PC-13 `--effort`, PC-14
//! `--json-schema`); spec 05 §5.1 adds a probe-gated flag to the shipped argv only after its probe is
//! `confirmed`.
//!
//! The recipe is pure: no I/O, no clock, no randomness.
//! The source file's SHA-256 is the fixtures' `recipe_sha256` (spec 11 §9), so any edit here marks
//! every fixture captured before it as captured under another recipe.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

/// Recipe name of [`claude_full_lockdown`], as written in `xtask/probes.toml`.
pub const CLAUDE_FULL_LOCKDOWN: &str = "claude_full_lockdown";

/// The MCP server key in every generated client config (spec 16 §4.4); tool names become
/// `mcp__daromadar__<tool>`.
pub const MCP_SERVER_KEY: &str = "daromadar";

/// `--allowedTools` value (spec 05 §5.1).
pub const CLAUDE_ALLOWED_TOOLS: &str = "mcp__daromadar__*";

/// The system prompt every probe turn uses (written to `system-prompt.md`, spec 05 §5.3).
pub const PROBE_SYSTEM_PROMPT: &str = "You are a test harness. Do exactly what the user asks, call only the tools \
named, and keep the answer short.";

/// Base `PATH` (spec 05 §4.2); the directory of the resolved vendor binary is appended.
pub const BASE_PATH: &str = "/usr/bin:/bin:/usr/sbin:/sbin";

/// Variables that never reach a probe child (spec 05 §4.2, §5.2). The environment is built from an
/// allowlist and never inherited, so this list is only checked by tests and by the runner's
/// self-check of the final environment.
pub const NEVER_SET: &[&str] = &[
    "ANTHROPIC_API_KEY",
    "ANTHROPIC_AUTH_TOKEN",
    "OPENAI_API_KEY",
    "GEMINI_API_KEY",
    "CLAUDE_CODE_OAUTH_TOKEN",
    "CLAUDE_AUTO_BACKGROUND_TASKS",
    "CLAUDE_CODE_RETRY_WATCHDOG",
    "CLAUDE_CODE_RESUME_INTERRUPTED_TURN",
    "CLAUDE_CODE_SAFE_MODE",
];

/// The host operating system (spec 05 §4.2 differs per OS for `LANG` and the Linux-only variables).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Os {
    /// macOS.
    MacOs,
    /// Linux.
    Linux,
}

/// The values spec 05 §4.2 copies from the daemon's environment at boot. The runner reads them
/// once from its own process (`run::host_env_from_process`); tests construct them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HostEnv {
    /// The host OS.
    pub os: Os,
    /// The owner's home (`HOME` for claude and codex).
    pub home: PathBuf,
    /// `USER`.
    pub user: Option<String>,
    /// `LOGNAME`.
    pub logname: Option<String>,
    /// `DBUS_SESSION_BUS_ADDRESS` (Linux only).
    pub dbus_session_bus_address: Option<String>,
    /// `XDG_RUNTIME_DIR` (Linux only).
    pub xdg_runtime_dir: Option<String>,
}

/// The shared environment of every CLI child (spec 05 §4.2): `PATH`, `HOME`, `USER`, `LOGNAME`,
/// `LANG`, `TERM`, `TMPDIR`, and on Linux `DBUS_SESSION_BUS_ADDRESS`/`XDG_RUNTIME_DIR`. `home` is
/// the `HOME` value (the owner's home for claude and codex, the profile home for agy).
pub fn base_env(
    host: &HostEnv,
    cli_bin: &Path,
    home: &Path,
    tmp_dir: &Path,
) -> BTreeMap<String, String> {
    let mut env = BTreeMap::new();
    let mut path = BASE_PATH.to_owned();
    if let Some(dir) = cli_bin.parent().filter(|d| !d.as_os_str().is_empty()) {
        path.push(':');
        path.push_str(&dir.to_string_lossy());
    }
    env.insert("PATH".to_owned(), path);
    env.insert("HOME".to_owned(), home.to_string_lossy().into_owned());
    if let Some(user) = &host.user {
        env.insert("USER".to_owned(), user.clone());
    }
    if let Some(logname) = &host.logname {
        env.insert("LOGNAME".to_owned(), logname.clone());
    }
    let lang = match host.os {
        Os::MacOs => "en_US.UTF-8",
        Os::Linux => "C.UTF-8",
    };
    env.insert("LANG".to_owned(), lang.to_owned());
    env.insert("TERM".to_owned(), "dumb".to_owned());
    env.insert("TMPDIR".to_owned(), tmp_dir.to_string_lossy().into_owned());
    if host.os == Os::Linux {
        if let Some(value) = &host.dbus_session_bus_address {
            env.insert("DBUS_SESSION_BUS_ADDRESS".to_owned(), value.clone());
        }
        if let Some(value) = &host.xdg_runtime_dir {
            env.insert("XDG_RUNTIME_DIR".to_owned(), value.clone());
        }
    }
    env
}

/// The daromadar MCP endpoint of one turn attempt (spec 05 `ToolExposure::Mcp`, probe subset).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct McpExposure {
    /// Port of `http://127.0.0.1:<port>/mcp`.
    pub port: u16,
    /// The bearer token text written literally into the 0600 `mcp.json` (spec 16 §4.4). A probe
    /// that tests a wrong token (PM-2) passes a different well-formed token here.
    pub bearer: String,
    /// `ToolExposure::Mcp.client_timeout_ms` (default 600 000, spec 05 §4.8, spec 16 §4.5).
    pub client_timeout_ms: u64,
}

/// `mcp.client_timeout` default in ms (spec 16 §4.5).
pub const DEFAULT_CLIENT_TIMEOUT_MS: u64 = 600_000;

/// How the turn addresses the vendor session (spec 05 §5.1 last line).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Session {
    /// A fresh session: `--session-id <uuid>`.
    New {
        /// The session UUID daromadar chooses.
        session_id: String,
    },
    /// `--resume <vendor_session_id>` (PC-7, P-CL-10).
    Resume {
        /// The vendor session id from an earlier `system/init.session_id`.
        vendor_session_id: String,
    },
}

/// Probe-only switches; all off in the production recipe (spec 05 §5.1 "Probe-gated flags" and
/// "Not used").
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ProbeFlags {
    /// `--safe-mode` (PC-3 / P-CL-15; never used in production).
    pub safe_mode: bool,
    /// `--no-chrome` (PC-12 / P-CL-16).
    pub no_chrome: bool,
    /// `--effort <level>` (PC-13 / P-CL-17).
    pub effort: Option<String>,
    /// `--json-schema <schema>` on a tool-less turn (PC-14 / P-CL-18, P-CL-11).
    pub json_schema: Option<String>,
}

/// Inputs of [`claude_full_lockdown`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClaudeRecipeInput {
    /// Absolute path of the resolved `claude` binary (spec 05 §4.3).
    pub cli_bin: PathBuf,
    /// Values copied from the host environment.
    pub host: HostEnv,
    /// `CLAUDE_CONFIG_DIR` = `<data>/providers/claude/config` (spec 05 §4.1).
    pub config_dir: PathBuf,
    /// The per-turn directory `<data>/run/<run_id>/<turn_no>-<attempt>-<turn_id>/` (spec 05 §4.1);
    /// the child's cwd.
    pub turn_dir: PathBuf,
    /// The MCP endpoint; `None` for a tool-less turn (spec 05 §5.1: `--mcp-config` and
    /// `--allowedTools` are omitted, `--strict-mcp-config` stays).
    pub mcp: Option<McpExposure>,
    /// `--model <model>`; `None` = vendor default.
    pub model: Option<String>,
    /// Fresh or resumed session.
    pub session: Session,
    /// The system prompt (`TurnRequest.system_prompt`).
    pub system_prompt: String,
    /// Probe-only switches.
    pub flags: ProbeFlags,
    /// Extra environment for one probe variant (PR-16-01b: `MCP_SDK_GENERATION=v1`). Empty in
    /// production. A key of [`NEVER_SET`] is never added, whatever this map says.
    pub extra_env: BTreeMap<String, String>,
}

/// One generated per-turn file (spec 05 §5.3).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GeneratedFile {
    /// Absolute path inside the turn directory.
    pub path: PathBuf,
    /// Exact contents (golden-compared byte for byte).
    pub contents: String,
    /// Unix mode; every generated file is 0600.
    pub mode: u32,
    /// True when the file carries the bearer token (`mcp.json`): removed first at turn end, and the
    /// raw capture keeps only a copy with the token replaced by `REDACTED`.
    pub carries_token: bool,
}

/// A complete recipe: what to create, what to run, with which environment, where.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CliRecipe {
    /// The recipe name (a function of this file).
    pub name: &'static str,
    /// Absolute program path.
    pub program: PathBuf,
    /// Arguments after the program name.
    pub args: Vec<String>,
    /// The complete child environment (nothing is inherited).
    pub env: BTreeMap<String, String>,
    /// The child's working directory (the turn directory).
    pub cwd: PathBuf,
    /// Directories to create 0700 before the files (`<turn-dir>/tmp` for `TMPDIR`).
    pub dirs: Vec<PathBuf>,
    /// Files to write 0600 before spawning.
    pub files: Vec<GeneratedFile>,
}

/// `mcp.json`, byte-exact per spec 16 §4.4 (one line, no trailing newline).
pub fn claude_mcp_json(mcp: &McpExposure) -> String {
    let bearer = serde_json::Value::String(format!("Bearer {}", mcp.bearer)).to_string();
    format!(
        "{{\"mcpServers\":{{\"{MCP_SERVER_KEY}\":{{\"type\":\"http\",\"url\":\"http://127.0.0.1:{}/mcp\",\"headers\":{{\"Authorization\":{bearer}}},\"timeout\":{},\"alwaysLoad\":true}}}}}}",
        mcp.port, mcp.client_timeout_ms
    )
}

/// `settings.json`, byte-exact per spec 05 §5.3.
pub const CLAUDE_SETTINGS_JSON: &str = r#"{"cleanupPeriodDays":30,"autoMemoryEnabled":false,"disableClaudeAiConnectors":true,"strictMcpConfig":true}"#;

/// The environment additions of spec 05 §5.2 (subscription mode: no `CLAUDE_CODE_OAUTH_TOKEN`; the
/// probes never use `oauth_token` or `api_key` mode).
pub const CLAUDE_ENV_ADDITIONS: &[(&str, &str)] = &[
    ("CLAUDE_CODE_DISABLE_CLAUDE_MDS", "1"),
    ("CLAUDE_CODE_DISABLE_AUTO_MEMORY", "1"),
    ("ENABLE_CLAUDEAI_MCP_SERVERS", "false"),
    ("ENABLE_TOOL_SEARCH", "false"),
    ("MCP_DISCOVERY_CACHE", "0"),
];

/// The Claude full-lockdown recipe: spec 05 §5.1 argv, §4.2 + §5.2 env, §5.3 files.
///
/// argv (spec 05 §5.1), in this order:
/// `-p --input-format stream-json --output-format stream-json --verbose --replay-user-messages
/// --tools "" [--mcp-config <turn>/mcp.json] --strict-mcp-config [--allowedTools "mcp__daromadar__*"]
/// --permission-prompts none --restricted --disable-slash-commands --settings <turn>/settings.json
/// --system-prompt-file <turn>/system-prompt.md [probe flags] [--model <m>]
/// (--session-id <uuid> | --resume <id>)`.
///
/// Spec 05 does not say where a probe-gated flag goes; this recipe puts them after
/// `--system-prompt-file`, in the order `--safe-mode`, `--no-chrome`, `--effort`, `--json-schema`.
pub fn claude_full_lockdown(input: &ClaudeRecipeInput) -> CliRecipe {
    let turn = &input.turn_dir;
    let tmp = turn.join("tmp");
    let path_arg = |name: &str| turn.join(name).to_string_lossy().into_owned();

    let mut args: Vec<String> = [
        "-p",
        "--input-format",
        "stream-json",
        "--output-format",
        "stream-json",
        "--verbose",
        "--replay-user-messages",
        "--tools",
        "",
    ]
    .iter()
    .map(|s| (*s).to_owned())
    .collect();
    if input.mcp.is_some() {
        args.push("--mcp-config".to_owned());
        args.push(path_arg("mcp.json"));
    }
    args.push("--strict-mcp-config".to_owned());
    if input.mcp.is_some() {
        args.push("--allowedTools".to_owned());
        args.push(CLAUDE_ALLOWED_TOOLS.to_owned());
    }
    args.extend(
        [
            "--permission-prompts",
            "none",
            "--restricted",
            "--disable-slash-commands",
            "--settings",
        ]
        .iter()
        .map(|s| (*s).to_owned()),
    );
    args.push(path_arg("settings.json"));
    args.push("--system-prompt-file".to_owned());
    args.push(path_arg("system-prompt.md"));
    if input.flags.safe_mode {
        args.push("--safe-mode".to_owned());
    }
    if input.flags.no_chrome {
        args.push("--no-chrome".to_owned());
    }
    if let Some(effort) = &input.flags.effort {
        args.push("--effort".to_owned());
        args.push(effort.clone());
    }
    if let Some(schema) = &input.flags.json_schema {
        args.push("--json-schema".to_owned());
        args.push(schema.clone());
    }
    if let Some(model) = &input.model {
        args.push("--model".to_owned());
        args.push(model.clone());
    }
    match &input.session {
        Session::New { session_id } => {
            args.push("--session-id".to_owned());
            args.push(session_id.clone());
        }
        Session::Resume { vendor_session_id } => {
            args.push("--resume".to_owned());
            args.push(vendor_session_id.clone());
        }
    }

    let mut env = base_env(&input.host, &input.cli_bin, &input.host.home, &tmp);
    env.insert(
        "CLAUDE_CONFIG_DIR".to_owned(),
        input.config_dir.to_string_lossy().into_owned(),
    );
    for (key, value) in CLAUDE_ENV_ADDITIONS {
        env.insert((*key).to_owned(), (*value).to_owned());
    }
    for (key, value) in &input.extra_env {
        if !NEVER_SET.contains(&key.as_str()) {
            env.insert(key.clone(), value.clone());
        }
    }

    let mut files = Vec::with_capacity(3);
    if let Some(mcp) = &input.mcp {
        files.push(GeneratedFile {
            path: turn.join("mcp.json"),
            contents: claude_mcp_json(mcp),
            mode: 0o600,
            carries_token: true,
        });
    }
    files.push(GeneratedFile {
        path: turn.join("settings.json"),
        contents: CLAUDE_SETTINGS_JSON.to_owned(),
        mode: 0o600,
        carries_token: false,
    });
    files.push(GeneratedFile {
        path: turn.join("system-prompt.md"),
        contents: input.system_prompt.clone(),
        mode: 0o600,
        carries_token: false,
    });

    CliRecipe {
        name: CLAUDE_FULL_LOCKDOWN,
        program: input.cli_bin.clone(),
        args,
        env,
        cwd: turn.clone(),
        dirs: vec![tmp],
        files,
    }
}

/// The one stdin line of a turn (spec 05 §5.4), newline-terminated.
pub fn claude_user_line(text: &str, uuid: &str) -> String {
    let content = serde_json::Value::String(text.to_owned());
    let uuid = serde_json::Value::String(uuid.to_owned());
    format!(
        "{{\"type\":\"user\",\"message\":{{\"role\":\"user\",\"content\":{content}}},\"parent_tool_use_id\":null,\"uuid\":{uuid}}}\n"
    )
}

/// The `initialize` control request PC-2's second variant writes first, if the first variant's
/// startup fails with `initialize_not_first`. **Unverified shape:** research records only the
/// envelope `{type: "control_request", request_id, request}` [research: claude Q3a, Q3b]; the
/// `request.subtype = "initialize"` body is a guess the probe records, not a fact.
pub fn claude_initialize_line(request_id: &str) -> String {
    let id = serde_json::Value::String(request_id.to_owned());
    format!(
        "{{\"type\":\"control_request\",\"request_id\":{id},\"request\":{{\"subtype\":\"initialize\"}}}}\n"
    )
}

/// `claude auth status --json` in the dedicated profile (PC-11; spec 05 §14.1). No model turn. Run
/// only by the owner's live `probes run`, never by a test.
pub fn claude_auth_status_args() -> Vec<String> {
    ["auth", "status", "--json"]
        .iter()
        .map(|s| (*s).to_owned())
        .collect()
}

/// SHA-256 (lowercase hex) of this file's source: the `recipe_sha256` of fixture `meta.toml`
/// (spec 11 §9).
pub fn recipe_sha256() -> String {
    use sha2::{Digest, Sha256};
    let digest = Sha256::digest(include_str!("recipes.rs").as_bytes());
    digest.iter().map(|b| format!("{b:02x}")).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn host() -> HostEnv {
        HostEnv {
            os: Os::MacOs,
            home: PathBuf::from("/Users/owner"),
            user: Some("owner".into()),
            logname: Some("owner".into()),
            dbus_session_bus_address: Some("ignored-on-macos".into()),
            xdg_runtime_dir: None,
        }
    }

    fn input() -> ClaudeRecipeInput {
        ClaudeRecipeInput {
            cli_bin: PathBuf::from("/opt/claude/bin/claude"),
            host: host(),
            config_dir: PathBuf::from("/data/providers/claude/config"),
            turn_dir: PathBuf::from("/data/run/r1/1-1-t1"),
            mcp: Some(McpExposure {
                port: 4123,
                bearer: format!("dmcp_{}", "A".repeat(43)),
                client_timeout_ms: DEFAULT_CLIENT_TIMEOUT_MS,
            }),
            model: None,
            session: Session::New {
                session_id: "00000000-0000-4000-8000-000000000001".into(),
            },
            system_prompt: PROBE_SYSTEM_PROMPT.into(),
            flags: ProbeFlags::default(),
            extra_env: BTreeMap::new(),
        }
    }

    #[test]
    fn argv_is_spec_05_section_5_1_in_order() {
        let recipe = claude_full_lockdown(&input());
        let expected = [
            "-p",
            "--input-format",
            "stream-json",
            "--output-format",
            "stream-json",
            "--verbose",
            "--replay-user-messages",
            "--tools",
            "",
            "--mcp-config",
            "/data/run/r1/1-1-t1/mcp.json",
            "--strict-mcp-config",
            "--allowedTools",
            "mcp__daromadar__*",
            "--permission-prompts",
            "none",
            "--restricted",
            "--disable-slash-commands",
            "--settings",
            "/data/run/r1/1-1-t1/settings.json",
            "--system-prompt-file",
            "/data/run/r1/1-1-t1/system-prompt.md",
            "--session-id",
            "00000000-0000-4000-8000-000000000001",
        ];
        assert_eq!(recipe.args, expected);
        assert_eq!(recipe.cwd, PathBuf::from("/data/run/r1/1-1-t1"));
        for arg in &recipe.args {
            assert!(!arg.contains("dmcp_"), "the token never goes on argv");
        }
    }

    #[test]
    fn env_is_the_allowlist_plus_spec_05_section_5_2() {
        let mut input = input();
        input
            .extra_env
            .insert("ANTHROPIC_API_KEY".into(), "never".into());
        input
            .extra_env
            .insert("MCP_SDK_GENERATION".into(), "v1".into());
        let env = claude_full_lockdown(&input).env;
        let keys: Vec<&str> = env.keys().map(String::as_str).collect();
        assert_eq!(
            keys,
            [
                "CLAUDE_CODE_DISABLE_AUTO_MEMORY",
                "CLAUDE_CODE_DISABLE_CLAUDE_MDS",
                "CLAUDE_CONFIG_DIR",
                "ENABLE_CLAUDEAI_MCP_SERVERS",
                "ENABLE_TOOL_SEARCH",
                "HOME",
                "LANG",
                "LOGNAME",
                "MCP_DISCOVERY_CACHE",
                "MCP_SDK_GENERATION",
                "PATH",
                "TERM",
                "TMPDIR",
                "USER",
            ]
        );
        assert_eq!(env["PATH"], "/usr/bin:/bin:/usr/sbin:/sbin:/opt/claude/bin");
        assert_eq!(env["TMPDIR"], "/data/run/r1/1-1-t1/tmp");
        assert_eq!(env["LANG"], "en_US.UTF-8");
        assert_eq!(env["TERM"], "dumb");
        assert_eq!(env["CLAUDE_CONFIG_DIR"], "/data/providers/claude/config");
    }

    #[test]
    fn files_are_byte_exact() {
        let recipe = claude_full_lockdown(&input());
        let mcp = &recipe.files[0];
        assert!(mcp.carries_token);
        assert_eq!(
            mcp.contents,
            format!(
                "{{\"mcpServers\":{{\"daromadar\":{{\"type\":\"http\",\"url\":\"http://127.0.0.1:4123/mcp\",\"headers\":{{\"Authorization\":\"Bearer dmcp_{}\"}},\"timeout\":600000,\"alwaysLoad\":true}}}}}}",
                "A".repeat(43)
            )
        );
        assert_eq!(
            recipe.files[1].contents,
            r#"{"cleanupPeriodDays":30,"autoMemoryEnabled":false,"disableClaudeAiConnectors":true,"strictMcpConfig":true}"#
        );
        assert!(recipe.files.iter().all(|f| f.mode == 0o600));
        assert_eq!(recipe.dirs, [PathBuf::from("/data/run/r1/1-1-t1/tmp")]);
    }

    #[test]
    fn tool_less_turn_drops_mcp_config_and_allowed_tools_only() {
        let mut input = input();
        input.mcp = None;
        input.flags.json_schema = Some("{}".into());
        let recipe = claude_full_lockdown(&input);
        assert!(!recipe.args.iter().any(|a| a == "--mcp-config"));
        assert!(!recipe.args.iter().any(|a| a == "--allowedTools"));
        assert!(recipe.args.iter().any(|a| a == "--strict-mcp-config"));
        assert!(recipe.args.windows(2).any(|w| w == ["--json-schema", "{}"]));
        assert_eq!(recipe.files.len(), 2);
    }

    #[test]
    fn resume_replaces_session_id() {
        let mut input = input();
        input.session = Session::Resume {
            vendor_session_id: "abc".into(),
        };
        let args = claude_full_lockdown(&input).args;
        assert_eq!(&args[args.len() - 2..], ["--resume", "abc"]);
        assert!(!args.iter().any(|a| a == "--session-id"));
    }

    #[test]
    fn user_line_is_spec_05_section_5_4() {
        assert_eq!(
            claude_user_line("say \"hi\"", "u-1"),
            "{\"type\":\"user\",\"message\":{\"role\":\"user\",\"content\":\"say \\\"hi\\\"\"},\"parent_tool_use_id\":null,\"uuid\":\"u-1\"}\n"
        );
    }

    #[test]
    fn recipe_digest_is_hex_sha256() {
        let digest = recipe_sha256();
        assert_eq!(digest.len(), 64);
        assert!(digest.chars().all(|c| c.is_ascii_hexdigit()));
    }
}
