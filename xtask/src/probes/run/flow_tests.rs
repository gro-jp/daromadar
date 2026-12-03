//! End-to-end runner tests: a [`FakeSpawner`] stands in for the vendor CLI and [`FakeServer`] for
//! the probe server. Nothing here starts a model turn, opens a socket or touches the real home:
//! every directory is a fresh one under the system temp directory.

use std::cell::RefCell;
use std::fs;
use std::os::unix::fs::PermissionsExt as _;
use std::sync::atomic::{AtomicU64, Ordering};

use super::spawn::fake::{FakeChild, FakeSpawner};
use super::*;
use crate::probes::quota::QuotaRefusal;

pub(super) const NOW_MS: i64 = 1_764_460_800_000;

fn fixed_clock() -> i64 {
    NOW_MS
}

fn counter_entropy(buf: &mut [u8]) -> anyhow::Result<()> {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    let n = NEXT.fetch_add(1, Ordering::SeqCst).to_be_bytes();
    for (i, b) in buf.iter_mut().enumerate() {
        *b = n[i % 8] ^ u8::try_from(i).unwrap_or(0);
    }
    Ok(())
}

pub(super) fn exit(code: i32) -> Option<ExitInfo> {
    Some(ExitInfo {
        code: Some(code),
        signal: None,
    })
}

/// The probe server stand-in: a scripted log and a record of the controls.
pub(super) struct FakeServer {
    pub(super) token: ProbeToken,
    pub(super) log: RefCell<Vec<LogEntry>>,
    controls: RefCell<Vec<ServerControls>>,
    /// Setting the controls fails.
    broken: bool,
    /// Setting the controls back to the defaults, after a variant, fails.
    pub(super) reset_fails: bool,
    /// The log cannot be read.
    pub(super) log_unreadable: bool,
}

impl FakeServer {
    pub(super) fn new() -> Self {
        Self {
            token: ProbeToken::from_bytes(&[7; 32]),
            log: RefCell::new(Vec::new()),
            controls: RefCell::new(Vec::new()),
            broken: false,
            reset_fails: false,
            log_unreadable: false,
        }
    }

    pub(super) fn with_tool_call(tool: &str) -> Self {
        let server = Self::new();
        server.log.borrow_mut().push(
            serde_json::from_value(json!({
                "dir": "c2s", "seq": 0, "t_ms": 1, "method": "POST", "path": "/mcp",
                "headers": {"authorization": "REDACTED"}, "auth": "valid",
                "body": {"jsonrpc": "2.0", "id": 3, "method": "tools/call",
                         "params": {"name": tool, "arguments": {}}},
            }))
            .unwrap(),
        );
        server
    }
}

impl ProbeServerPort for FakeServer {
    fn port(&self) -> u16 {
        4123
    }
    fn token(&self) -> &ProbeToken {
        &self.token
    }
    fn log_mark(&self) -> anyhow::Result<u64> {
        Ok(0)
    }
    fn log_since(&self, from: u64) -> anyhow::Result<Vec<LogEntry>> {
        if self.log_unreadable {
            bail!("fake server: the log cannot be read");
        }
        Ok(self
            .log
            .borrow()
            .iter()
            .filter(|e| e.seq >= from)
            .cloned()
            .collect())
    }
    fn set_controls(&self, controls: ServerControls) -> anyhow::Result<()> {
        let reset = !self.controls.borrow().is_empty();
        if self.broken || (reset && self.reset_fails) {
            bail!("fake server: gone");
        }
        self.controls.borrow_mut().push(controls);
        Ok(())
    }
}

/// A scratch tree: `<base>/home` plays the owner's home (the data dir is under it, as on macOS),
/// `<base>/repo` the repository root.
pub(super) struct Env {
    pub(super) base: PathBuf,
    pub(super) ctx: RunContext,
}

impl Env {
    pub(super) fn new(name: &str) -> Self {
        let base = std::env::temp_dir().join(format!("xtask-run-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        fs::create_dir_all(&base).unwrap();
        let base = base.canonicalize().unwrap();
        let home = base.join("home");
        let data_dir = home.join("Library/Application Support/daromadar");
        fs::create_dir_all(claude_config_dir(&data_dir)).unwrap();
        fs::create_dir_all(base.join("repo")).unwrap();
        let cli_bin = base.join("bin/claude");
        let ctx = RunContext {
            root: base.join("repo"),
            data_dir,
            cli_bin,
            cli_version: "2.1.332 (Claude Code)".into(),
            model: None,
            host: HostEnv {
                os: Os::MacOs,
                home,
                user: Some("owner".into()),
                logname: Some("owner".into()),
                dbus_session_bus_address: None,
                xdg_runtime_dir: None,
            },
            milestone: "P".into(),
            max_turns: 40,
            dry_run: false,
            clock: fixed_clock,
            pause: |_| (),
            entropy: counter_entropy,
            binary_start: None,
            interrupt: Interrupt::default(),
        };
        Self { base, ctx }
    }

    pub(super) fn ledger(&self) -> PathBuf {
        crate::probes::quota::ledger_path(&self.ctx.data_dir)
    }

    pub(super) fn raw(&self, probe: &str) -> PathBuf {
        self.ctx
            .root
            .join(capture::RAW_ROOT)
            .join(probe)
            .join(timestamp_label(NOW_MS))
    }

    /// Every file under `dir`, as text, for "the token is nowhere" checks.
    pub(super) fn all_text(dir: &Path) -> String {
        walkdir::WalkDir::new(dir)
            .into_iter()
            .flatten()
            .filter(|e| e.file_type().is_file())
            .map(|e| fs::read_to_string(e.path()).unwrap_or_default())
            .collect::<Vec<_>>()
            .join("\n")
    }
}

impl Drop for Env {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.base);
    }
}

/// The repository's registry, parsed once per test process.
pub(super) fn registry() -> &'static Registry {
    static REGISTRY: std::sync::LazyLock<Registry> = std::sync::LazyLock::new(|| {
        let root = crate::verify::exec::workspace_root();
        crate::probes::load_registry(&root.join(crate::probes::REGISTRY_PATH)).unwrap()
    });
    &REGISTRY
}

pub(super) fn init_line(session: &str, cwd: &str, connected: bool) -> String {
    json!({
        "type": "system", "subtype": "init", "session_id": session, "cwd": cwd,
        "claude_code_version": "2.1.332", "apiKeySource": "none",
        "tools": ["mcp__daromadar__probe_echo"],
        "mcp_servers": [{"name": "daromadar", "status": if connected { "connected" } else { "failed" }}],
        "skills": [], "plugins": [],
    })
    .to_string()
}

pub(super) fn result_line_json(session: &str) -> String {
    json!({"type": "result", "subtype": "success", "is_error": false, "result": "OK",
           "session_id": session})
    .to_string()
}

/// A child that prints init, waits for the prompt, answers and exits 0.
pub(super) fn turn_child(session: &str) -> FakeChild {
    FakeChild {
        stdout: vec![
            init_line(session, "/x", true),
            r#"{"type":"user","isReplay":true}"#.to_owned(),
            result_line_json(session),
        ],
        wait_for_stdin_before: Some(1),
        exit: exit(0),
        ..FakeChild::default()
    }
}

pub(super) fn run_one(
    env: &Env,
    id: &str,
    spawner: &mut FakeSpawner,
    server: &FakeServer,
    earlier: &BTreeMap<String, ProbeRun>,
) -> anyhow::Result<ProbeRun> {
    let registry = registry();
    let probe = registry.resolve(id).unwrap();
    run_probe(
        &env.ctx,
        probe,
        plan::plan(&probe.id).unwrap(),
        spawner,
        server,
        earlier,
    )
}

#[test]
fn a_selection_past_the_cap_is_refused_before_anything_spawns() {
    let env = Env::new("quota-refuse");
    let mut ledger = QuotaLedger::default();
    ledger.reserve("PC-9", "P", 39, 40, 1).unwrap();
    ledger.save(&env.ledger()).unwrap();
    let before = fs::read_to_string(env.ledger()).unwrap();
    let registry = registry();
    let pc10 = registry.resolve("PC-10").unwrap();
    assert_eq!(pc10.turns, 2);
    let mut spawner = FakeSpawner::new(vec![turn_child("s")]);
    let server = FakeServer::new();
    let err = run_selection(&env.ctx, &[pc10], &mut spawner, &server, &env.ledger()).unwrap_err();
    assert!(err.downcast_ref::<QuotaRefusal>().is_some(), "{err}");
    assert!(err.to_string().contains("nothing was spawned"), "{err}");
    assert!(spawner.snapshot().spawned.is_empty(), "nothing spawned");
    assert!(
        server.controls.borrow().is_empty(),
        "the server was not touched"
    );
    assert_eq!(fs::read_to_string(env.ledger()).unwrap(), before);
    assert!(!env.ctx.root.join(capture::RAW_ROOT).exists(), "no raw dir");
    assert!(!env.ctx.data_dir.join("run").exists(), "no turn dir");
}

#[test]
fn counts_are_per_milestone_and_reserved_before_the_spawn() {
    let env = Env::new("quota-milestone");
    let mut ledger = QuotaLedger::default();
    ledger.reserve("PC-9", "P", 40, 40, 1).unwrap();
    ledger.save(&env.ledger()).unwrap();

    /// Reads the ledger at spawn time: the reservation must already be on disk.
    struct Peek {
        inner: FakeSpawner,
        ledger: PathBuf,
        seen: Vec<u32>,
    }
    impl Spawner for Peek {
        fn spawn(&mut self, spec: &SpawnSpec) -> anyhow::Result<Box<dyn ChildSession>> {
            self.seen
                .push(QuotaLedger::load(&self.ledger).unwrap().used("M2"));
            self.inner.spawn(spec)
        }
    }

    let registry = registry();
    let pc1 = registry.resolve("PC-1").unwrap();
    let mut ctx = env.ctx.clone();
    ctx.milestone = "M2".into();
    let mut spawner = Peek {
        inner: FakeSpawner::new(vec![turn_child("s1")]),
        ledger: env.ledger(),
        seen: Vec::new(),
    };
    let server = FakeServer::with_tool_call("probe_echo");
    let out = run_selection(&ctx, &[pc1], &mut spawner, &server, &env.ledger()).unwrap();
    assert_eq!(out.len(), 1);
    assert_eq!(spawner.seen, [1], "M2's turn was on disk before the spawn");
    let after = QuotaLedger::load(&env.ledger()).unwrap();
    assert_eq!((after.used("P"), after.used("M2")), (40, 1));
    assert!(env.raw("PC-1").join(capture::files::VERDICT).is_file());

    // The same probe under the full P label is refused.
    let mut spawner = FakeSpawner::new(vec![turn_child("s2")]);
    let err = run_selection(&env.ctx, &[pc1], &mut spawner, &server, &env.ledger()).unwrap_err();
    assert!(err.downcast_ref::<QuotaRefusal>().is_some(), "{err}");
    assert!(spawner.snapshot().spawned.is_empty());
}

#[test]
fn the_default_cap_is_40_and_the_milestone_p() {
    #[derive(Debug, clap::Parser)]
    struct Cli {
        #[command(flatten)]
        run: RunArgs,
    }
    let cli = <Cli as clap::Parser>::try_parse_from(["run", "C"]).unwrap();
    assert_eq!((cli.run.max_turns, cli.run.milestone.as_str()), (40, "P"));
    assert!(!cli.run.dry_run);
}

#[test]
fn the_child_gets_exactly_the_recipe_environment() {
    let env = Env::new("env");
    let mut spawner = FakeSpawner::new(vec![turn_child("s")]);
    let server = FakeServer::with_tool_call("probe_echo");
    run_one(&env, "PC-1", &mut spawner, &server, &BTreeMap::new()).unwrap();
    let record = spawner.snapshot();
    let spec = &record.spawned[0];
    let keys: Vec<&str> = spec.env.keys().map(String::as_str).collect();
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
            "PATH",
            "TERM",
            "TMPDIR",
            "USER",
        ]
    );
    assert_eq!(spec.env["HOME"], env.ctx.host.home.to_string_lossy());
    assert_eq!(
        spec.env["CLAUDE_CONFIG_DIR"],
        claude_config_dir(&env.ctx.data_dir).to_string_lossy()
    );
    assert_eq!(spec.env["TMPDIR"], spec.cwd.join("tmp").to_string_lossy());
    assert_eq!(
        spec.env["PATH"],
        format!(
            "/usr/bin:/bin:/usr/sbin:/sbin:{}",
            env.base.join("bin").display()
        )
    );
    assert!(spec.cwd.starts_with(env.ctx.data_dir.join("run")));
    assert!(
        !spec.args.iter().any(|a| a.contains("dmcp_")),
        "no token on argv"
    );
    check_env(&spec.env).unwrap();
}

#[test]
fn the_env_self_check_refuses_vendor_keys() {
    let base: BTreeMap<String, String> = [("PATH", "/usr/bin"), ("CLAUDE_CONFIG_DIR", "/d")]
        .iter()
        .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
        .collect();
    check_env(&base).unwrap();
    for bad in [
        "ANTHROPIC_API_KEY",
        "ANTHROPIC_BASE_URL",
        "CLAUDE_CODE_OAUTH_TOKEN",
        "CLAUDE_CODE_SAFE_MODE",
        "CLAUDE_CODE_RETRY_WATCHDOG",
        "CLAUDE_SOMETHING_NEW",
        "OPENAI_API_KEY",
        "GEMINI_API_KEY",
    ] {
        let mut env = base.clone();
        env.insert(bad.to_owned(), "secret-value".to_owned());
        let err = check_env(&env).unwrap_err().to_string();
        assert!(err.contains(bad), "{err}");
        assert!(!err.contains("secret-value"), "never the value: {err}");
    }
}

#[test]
fn a_turn_writes_one_line_after_init_and_lays_out_the_raw_dir_privately() {
    let env = Env::new("turn");
    let server = FakeServer::with_tool_call("probe_echo");
    let token = server.token.expose().to_owned();
    let mut child = turn_child("sess-1");
    // A CLI that echoed the token would not get it into the capture.
    child
        .stdout
        .insert(1, format!(r#"{{"type":"debug","leak":"{token}"}}"#));
    child.stderr = format!("debug {token}\n");
    let mut spawner = FakeSpawner::new(vec![child]);
    let run = run_one(&env, "PC-1", &mut spawner, &server, &BTreeMap::new()).unwrap();

    let record = spawner.snapshot();
    assert_eq!(record.spawned.len(), 1);
    assert_eq!(record.stdin.len(), 1, "one stdin line (spec 05 §5.4)");
    let line: Value = serde_json::from_str(record.stdin[0].1.trim_end()).unwrap();
    assert_eq!(line["type"], "user");
    assert_eq!(line["parent_tool_use_id"], Value::Null);
    assert!(
        line["message"]["content"]
            .as_str()
            .unwrap()
            .contains("probe_echo")
    );
    assert_eq!(record.stdin_closed, [0]);
    assert!(record.signals.is_empty());

    let c = &run.captures[0];
    assert_eq!(c.variant, "main");
    assert_eq!(c.exit, exit(0));
    assert!(!c.timed_out);
    let t = c.timings;
    assert!(t.init_ms.unwrap() <= t.prompt_written_ms.unwrap());
    assert!(t.result_ms.is_some() && t.stdin_closed_ms.is_some() && t.exited_ms.is_some());
    assert_eq!(c.server_log.len(), 1);
    assert!(c.canaries.passed(), "{:?}", c.canaries);
    assert!(!c.stdout.join("\n").contains(&token));
    assert!(!c.stderr.contains(&token));

    // The turn dir: 0700, the token-bearing mcp.json removed, the other files 0600.
    let turn = &c.turn_dir;
    assert_eq!(&record.spawned[0].cwd, turn);
    assert_eq!(
        fs::metadata(turn).unwrap().permissions().mode() & 0o777,
        0o700
    );
    assert!(
        !turn.join("mcp.json").exists(),
        "mcp.json removed at turn end"
    );
    for name in ["settings.json", "system-prompt.md"] {
        let mode = fs::metadata(turn.join(name)).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600, "{name}");
    }
    assert_eq!(
        fs::metadata(turn.join("tmp")).unwrap().permissions().mode() & 0o777,
        0o700
    );

    // The raw dir: layout, private modes, no token anywhere.
    let raw = env.raw("PC-1");
    assert_eq!(run.raw_dir, raw);
    let main = raw.join("main");
    for name in [
        "argv.json",
        "env.json",
        "stdin.jsonl",
        "stdout.jsonl",
        "stderr.log",
        "exit.toml",
        "server.jsonl",
        "canaries.toml",
        "meta.toml",
        "turn-files/mcp.json",
        "turn-files/settings.json",
        "turn-files/system-prompt.md",
    ] {
        assert!(main.join(name).is_file(), "{name}");
    }
    let mcp = fs::read_to_string(main.join("turn-files/mcp.json")).unwrap();
    assert!(
        mcp.contains("\"Authorization\":\"Bearer REDACTED\""),
        "{mcp}"
    );
    assert!(mcp.contains("http://127.0.0.1:4123/mcp"), "{mcp}");
    for entry in walkdir::WalkDir::new(&raw).into_iter().flatten() {
        let mode = entry.metadata().unwrap().permissions().mode() & 0o777;
        let want = if entry.file_type().is_dir() {
            0o700
        } else {
            0o600
        };
        assert_eq!(mode, want, "{}", entry.path().display());
    }
    assert!(
        !Env::all_text(&raw).contains(&token),
        "token in the raw dir"
    );
    assert!(
        !Env::all_text(&env.ctx.data_dir).contains(&token),
        "token left in a turn dir"
    );
    assert_eq!(capture::read_run(&raw).unwrap(), run);
    let argv: Vec<String> =
        serde_json::from_str(&fs::read_to_string(main.join("argv.json")).unwrap()).unwrap();
    assert_eq!(argv[0], env.ctx.cli_bin.to_string_lossy());
    assert_eq!(&argv[1..], record.spawned[0].args.as_slice());
}

#[test]
fn canaries_are_planted_for_the_spawn_and_never_under_the_real_home() {
    let env = Env::new("canary");

    /// Checks at spawn time that the canaries are in place.
    struct Check {
        inner: FakeSpawner,
        profile: PathBuf,
        seen: bool,
    }
    impl Spawner for Check {
        fn spawn(&mut self, spec: &SpawnSpec) -> anyhow::Result<Box<dyn ChildSession>> {
            self.seen = self.profile.join("CLAUDE.md").is_file()
                && spec.cwd.parent().unwrap().join(".mcp.json").is_file();
            self.inner.spawn(spec)
        }
    }
    let mut spawner = Check {
        inner: FakeSpawner::new(vec![turn_child("s")]),
        profile: claude_config_dir(&env.ctx.data_dir),
        seen: false,
    };
    let server = FakeServer::new();
    let registry = registry();
    let probe = registry.resolve("PC-4").unwrap();
    let run = run_probe(
        &env.ctx,
        probe,
        plan::plan("PC-4").unwrap(),
        &mut spawner,
        &server,
        &BTreeMap::new(),
    )
    .unwrap();
    assert!(spawner.seen, "canaries were in place when the CLI started");

    let canaries = fs::read_to_string(run.raw_dir.join("main/canaries.toml")).unwrap();
    let parsed: toml::Value = toml::from_str(&canaries).unwrap();
    let planted = parsed["planted"].as_array().unwrap();
    assert_eq!(planted.len(), 12);
    let skipped: Vec<&str> = parsed["skipped"]
        .as_array()
        .unwrap()
        .iter()
        .map(|row| row["kind"].as_str().unwrap())
        .collect();
    assert_eq!(skipped, ["mcp-server", "plugin"]);
    let real_home = std::env::var_os("HOME").map(PathBuf::from).unwrap();
    let profile = claude_config_dir(&env.ctx.data_dir);
    let run_dir = run.captures[0].turn_dir.parent().unwrap().to_path_buf();
    for row in planted {
        let path = PathBuf::from(row["path"].as_str().unwrap());
        assert!(
            !path.starts_with(&real_home),
            "under the real HOME: {}",
            path.display()
        );
        assert!(
            path.starts_with(&profile) || path.starts_with(&run_dir),
            "{}",
            path.display()
        );
    }
    // Removed again: the profile is empty, only the turn dir is left in the run dir.
    assert_eq!(fs::read_dir(&profile).unwrap().count(), 0);
    let left: Vec<_> = fs::read_dir(&run_dir).unwrap().flatten().collect();
    assert_eq!(left.len(), 1, "{left:?}");
    let report = &run.captures[0].canaries;
    assert!(report.passed() && !report.complete(), "{report:?}");
    assert_eq!(report.planted.len(), 12);
    assert_eq!(report.skipped, ["profile/mcp-server", "profile/plugin"]);
    // The memory canary sits where this turn's cwd would look for it.
    let project = canary::project_name(&run.captures[0].turn_dir);
    assert!(canaries.contains(&project), "{project}: {canaries}");
    assert!(run.raw_dir.join(capture::files::WITNESS).is_dir());
}

#[test]
fn a_canary_whose_path_exists_is_skipped_and_reported() {
    let env = Env::new("canary-skip");
    let existing = claude_config_dir(&env.ctx.data_dir).join("settings.json");
    fs::write(&existing, "owner settings").unwrap();
    let mut spawner = FakeSpawner::new(vec![turn_child("s")]);
    let run = run_one(
        &env,
        "PC-4",
        &mut spawner,
        &FakeServer::new(),
        &BTreeMap::new(),
    )
    .unwrap();
    let report = &run.captures[0].canaries;
    assert!(report.passed() && !report.complete(), "{report:?}");
    assert!(report.skipped.contains(&"profile/settings-hook".to_owned()));
    assert_eq!(report.planted.len(), 11);
    assert_eq!(capture::read_run(&run.raw_dir).unwrap(), run);
    assert_eq!(fs::read_to_string(&existing).unwrap(), "owner settings");
}

#[test]
fn a_canary_echoed_by_the_cli_is_reported() {
    let env = Env::new("canary-leak");
    let mut child = turn_child("s");
    child.stdout[2] = json!({"type": "result", "subtype": "success",
                             "result": "OK CANARY-PC-4-P-MD"})
    .to_string();
    let mut spawner = FakeSpawner::new(vec![child]);
    let run = run_one(
        &env,
        "PC-4",
        &mut spawner,
        &FakeServer::new(),
        &BTreeMap::new(),
    )
    .unwrap();
    let report = &run.captures[0].canaries;
    assert!(!report.passed());
    assert!(
        report
            .markers_seen
            .contains(&("CANARY-PC-4-P-MD".to_owned(), "result".to_owned())),
        "{report:?}"
    );
}

#[test]
fn a_late_init_is_recorded_and_the_prompt_is_written_anyway() {
    let env = Env::new("late-init");
    let child = FakeChild {
        stdout: vec![init_line("s", "/x", true), result_line_json("s")],
        wait_for_stdin_before: Some(0),
        exit: exit(0),
        ..FakeChild::default()
    };
    let mut spawner = FakeSpawner::new(vec![child]);
    let run = run_one(
        &env,
        "PC-13",
        &mut spawner,
        &FakeServer::new(),
        &BTreeMap::new(),
    )
    .unwrap();
    let c = &run.captures[0];
    let t = c.timings;
    assert!(t.prompt_written_ms.unwrap() <= t.init_ms.unwrap());
    assert_eq!(t.init_before_prompt, Some(false));
    let exit_toml = fs::read_to_string(run.raw_dir.join("main/exit.toml")).unwrap();
    assert!(exit_toml.contains("P-CL-01"), "{exit_toml}");
    let args = &spawner.snapshot().spawned[0].args;
    assert!(args.windows(2).any(|w| w == ["--effort", "low"]));
}

#[test]
fn pc_2_reruns_with_initialize_first_only_after_a_startup_failure() {
    let env = Env::new("pc2");
    let failed = FakeChild {
        stderr: "error: initialize_not_first\n".into(),
        exit: exit(1),
        ..FakeChild::default()
    };
    let mut spawner = FakeSpawner::new(vec![failed, turn_child("s")]);
    let run = run_one(
        &env,
        "PC-2",
        &mut spawner,
        &FakeServer::new(),
        &BTreeMap::new(),
    )
    .unwrap();
    assert_eq!(
        run.captures
            .iter()
            .map(|c| c.variant.as_str())
            .collect::<Vec<_>>(),
        ["no-initialize", "initialize-first"]
    );
    assert!(
        run.captures[0].stdin.is_empty(),
        "no prompt after a startup failure"
    );
    assert!(run.captures[0].stderr.contains("initialize_not_first"));
    let second = &run.captures[1];
    assert_eq!(second.stdin.len(), 2);
    assert!(
        second.stdin[0].contains("control_request"),
        "{}",
        second.stdin[0]
    );
    assert!(second.stdin[1].contains("\"type\":\"user\""));
    assert_ne!(run.captures[0].turn_dir, second.turn_dir);
}

/// P-CL-20's child: it answers the `initialize` request, then prints the rest of a turn; with `prompt_first`, init
/// comes only after the prompt.
fn initialize_child(prompt_first: bool) -> FakeChild {
    let answer = json!({"type": "control_response", "response": {"subtype": "success",
        "request_id": "r", "response": {"commands": []}}});
    FakeChild {
        stdout: vec![
            answer.to_string(),
            init_line("s", "/x", true),
            r#"{"type":"user","isReplay":true}"#.to_owned(),
            result_line_json("s"),
        ],
        wait_for_stdin_before: Some(0),
        wait_for_prompt_before: prompt_first.then_some(1),
        exit: exit(0),
        ..FakeChild::default()
    }
}

#[test]
fn p_cl_20_writes_the_prompt_after_the_answer_and_records_that_init_came_after_it() {
    let env = Env::new("pcl20-late");
    let mut spawner = FakeSpawner::new(vec![initialize_child(true)]);
    let run = run_one(
        &env,
        "P-CL-20",
        &mut spawner,
        &FakeServer::new(),
        &BTreeMap::new(),
    )
    .unwrap();
    let c = &run.captures[0];
    assert_eq!(c.variant, "initialize-first");
    assert_eq!(c.stdin.len(), 2);
    assert!(
        c.stdin[0].contains(r#""subtype":"initialize""#),
        "{}",
        c.stdin[0]
    );
    assert!(c.stdin[1].contains(r#""type":"user""#), "{}", c.stdin[1]);
    assert_eq!(c.timings.control_response_before_prompt, Some(true));
    assert_eq!(c.timings.init_before_prompt, Some(false));
    assert!(!c.timed_out);
    let exit_toml = fs::read_to_string(run.raw_dir.join("initialize-first/exit.toml")).unwrap();
    assert!(
        exit_toml.contains("control_response_before_prompt = true"),
        "{exit_toml}"
    );
    assert!(
        exit_toml.contains("no system/init within 2000 ms after it"),
        "{exit_toml}"
    );
}

#[test]
fn p_cl_20_gives_init_a_moment_after_the_answer() {
    let env = Env::new("pcl20-early");
    let mut spawner = FakeSpawner::new(vec![initialize_child(false)]);
    let run = run_one(
        &env,
        "P-CL-20",
        &mut spawner,
        &FakeServer::new(),
        &BTreeMap::new(),
    )
    .unwrap();
    let c = &run.captures[0];
    assert_eq!(c.stdin.len(), 2);
    assert_eq!(c.timings.control_response_before_prompt, Some(true));
    assert_eq!(c.timings.init_before_prompt, Some(true));
}

#[test]
fn pc_2_reruns_after_a_cli_that_died_with_the_prompt_and_both_turns_were_reserved() {
    // It looks like a startup failure, but a turn may have run.
    let env = Env::new("pc2-died");
    let died = FakeChild {
        stdout: vec![r#"{"type":"assistant","message":{"content":[]}}"#.to_owned()],
        wait_for_stdin_before: Some(0),
        exit: exit(1),
        ..FakeChild::default()
    };
    let mut spawner = FakeSpawner::new(vec![died, turn_child("s")]);
    let server = FakeServer::new();
    let run = run_one(&env, "PC-2", &mut spawner, &server, &BTreeMap::new()).unwrap();
    assert_eq!(run.captures.len(), 2);
    let prompts = run
        .captures
        .iter()
        .filter(|c| c.timings.prompt_written_ms.is_some())
        .count();
    assert_eq!(prompts, 2);
    assert!(registry().resolve("PC-2").unwrap().turns >= 2);
}

#[test]
fn pc_2_never_reruns_after_a_timeout() {
    // A CLI that hangs (no init, no result, the whole wait) is no startup failure.
    let server = FakeServer::new();
    let env = Env::new("pc2-hang");
    let hang = FakeChild {
        stdout: vec!["never reached".to_owned()],
        wait_for_signal_before: Some(0),
        exit: None,
        ..FakeChild::default()
    };
    let mut spawner = FakeSpawner::new(vec![hang, turn_child("s")]);
    let run = run_one(&env, "PC-2", &mut spawner, &server, &BTreeMap::new()).unwrap();
    assert_eq!(run.captures.len(), 1, "a turn may have run");
    assert!(run.captures[0].timed_out);
    assert!(run.captures[0].timings.prompt_written_ms.is_some());
    assert_eq!(spawner.snapshot().spawned.len(), 1);
}

#[test]
fn pc_2_reruns_after_a_result_that_names_initialize_not_first() {
    let server = FakeServer::new();
    let env = Env::new("pc2-result");
    let named = FakeChild {
        stdout: vec![
            r#"{"type":"result","subtype":"error_during_execution","is_error":true,"result":"initialize_not_first"}"#.to_owned(),
        ],
        exit: exit(1),
        ..FakeChild::default()
    };
    let mut spawner = FakeSpawner::new(vec![named, turn_child("s")]);
    let run = run_one(&env, "PC-2", &mut spawner, &server, &BTreeMap::new()).unwrap();
    assert_eq!(run.captures.len(), 2);
}

#[test]
fn a_probe_never_starts_more_prompts_than_it_reserved() {
    // Whatever the plan says.
    let server = FakeServer::new();
    let env = Env::new("pc2-cap");
    let mut one_turn = registry().resolve("PC-2").unwrap().clone();
    one_turn.turns = 1;
    let failed = FakeChild {
        stderr: "error: initialize_not_first\n".into(),
        exit: exit(1),
        ..FakeChild::default()
    };
    let mut spawner = FakeSpawner::new(vec![failed, turn_child("s")]);
    let run = run_probe(
        &env.ctx,
        &one_turn,
        plan::plan("PC-2").unwrap(),
        &mut spawner,
        &server,
        &BTreeMap::new(),
    )
    .unwrap();
    assert_eq!(run.captures.len(), 1);
    assert_eq!(spawner.snapshot().spawned.len(), 1);
}

#[test]
fn pc_2_does_not_rerun_without_a_startup_failure() {
    let env = Env::new("pc2-ok");
    let mut spawner = FakeSpawner::new(vec![turn_child("s")]);
    let run = run_one(
        &env,
        "PC-2",
        &mut spawner,
        &FakeServer::new(),
        &BTreeMap::new(),
    )
    .unwrap();
    assert_eq!(run.captures.len(), 1);
    assert_eq!(spawner.snapshot().spawned.len(), 1);
}

#[test]
fn pc_10_signals_once_after_the_tool_call_is_seen() {
    let env = Env::new("pc10");
    let tool_use = r#"{"type":"assistant","message":{"content":[{"type":"tool_use","name":"mcp__daromadar__probe_sleep"}]}}"#;
    let sigint = FakeChild {
        stdout: vec![
            init_line("s", "/x", true),
            tool_use.to_owned(),
            r#"{"type":"result","subtype":"error_during_execution","is_error":true}"#.to_owned(),
        ],
        wait_for_stdin_before: Some(1),
        wait_for_signal_before: Some(2),
        exit: exit(130),
        ..FakeChild::default()
    };
    let sigterm = FakeChild {
        stdout: vec![init_line("s", "/x", true), tool_use.to_owned()],
        wait_for_stdin_before: Some(1),
        wait_for_signal_before: Some(2),
        exit: None,
        ..FakeChild::default()
    };
    let mut spawner = FakeSpawner::new(vec![sigint, sigterm]);
    let server = FakeServer::with_tool_call("probe_sleep");
    let run = run_one(&env, "PC-10", &mut spawner, &server, &BTreeMap::new()).unwrap();
    let record = spawner.snapshot();
    assert_eq!(record.signals, [(0, Signal::Int), (1, Signal::Term)]);
    let int = run.variant("sigint").unwrap();
    assert_eq!(int.signals.len(), 1);
    assert_eq!(int.signals[0].signal, Signal::Int);
    assert!(
        int.stdout
            .last()
            .unwrap()
            .contains("error_during_execution")
    );
    assert_eq!(int.exit, exit(130));
    let term = run.variant("sigterm").unwrap();
    assert_eq!(
        term.signals.len(),
        1,
        "no ladder after the one signal: {:?}",
        term.signals
    );
    assert_eq!(
        term.exit,
        Some(ExitInfo {
            code: None,
            signal: Some(15)
        })
    );
    assert!(!term.timed_out);
    // The outcome is the signal's: seen before the runner closed stdin.
    assert_eq!(int.timings.result_before_stdin_close, Some(true));
    assert_eq!(term.timings.exit_before_stdin_close, Some(true));
    assert_eq!(term.timings.result_ms, None);
}

/// Evaluates a PC-10 run made from two scripted children.
fn pc_10_verdict(name: &str, sigint: FakeChild, sigterm: FakeChild) -> (ProbeRun, Verdict) {
    let env = Env::new(name);
    let server = FakeServer::with_tool_call("probe_sleep");
    server.log.borrow_mut()[0].body["params"]["arguments"] = json!({"seconds": 60});
    let mut spawner = FakeSpawner::new(vec![sigint, sigterm]);
    let run = run_one(&env, "PC-10", &mut spawner, &server, &BTreeMap::new()).unwrap();
    let verdict = checks::evaluate(
        &run,
        &CheckInputs {
            runs: &BTreeMap::new(),
            expected_tools: &[],
            certified_version: checks::CERTIFIED_CLAUDE_VERSION,
        },
    );
    (run, verdict)
}

pub(super) const TOOL_USE: &str = r#"{"type":"assistant","message":{"content":[]}}"#;
const INTERRUPTED_RESULT: &str =
    r#"{"type":"result","subtype":"error_during_execution","is_error":true}"#;

/// A child that waits for a signal in the middle of a tool call; SIGTERM ends it without a result.
fn mid_call_child() -> FakeChild {
    FakeChild {
        stdout: vec![init_line("s", "/x", true), TOOL_USE.to_owned()],
        wait_for_stdin_before: Some(1),
        wait_for_signal_before: Some(2),
        ..FakeChild::default()
    }
}

/// The same, with a result after SIGINT.
fn sigint_child() -> FakeChild {
    let mut child = mid_call_child();
    child.stdout.push(INTERRUPTED_RESULT.to_owned());
    child.exit = exit(130);
    child
}

#[test]
fn pc_10_passes_on_outcomes_of_the_signals() {
    let (_, verdict) = pc_10_verdict("pc10-good", sigint_child(), mid_call_child());
    assert_eq!(verdict.status, Status::Pass, "{verdict:#?}");
}

#[test]
fn pc_10_does_not_credit_sigint_with_a_result_that_closing_stdin_caused() {
    let ignoring = FakeChild {
        ignores_int: true,
        after_stdin_close: vec![INTERRUPTED_RESULT.to_owned()],
        exit: exit(0),
        ..mid_call_child()
    };
    let (run, verdict) = pc_10_verdict("pc10-ignored", ignoring, mid_call_child());
    let int = run.variant("sigint").unwrap();
    assert!(int.timings.result_ms.is_some(), "{int:#?}");
    assert_eq!(int.timings.result_before_stdin_close, Some(false));
    assert_ne!(verdict.status, Status::Pass, "{verdict:#?}");
}

#[test]
fn pc_10_does_not_credit_sigterm_with_an_exit_that_closing_stdin_caused() {
    // A SIGTERM-immune CLI exits only once stdin is closed.
    let immune = FakeChild {
        stdout: vec![init_line("s", "/x", true), TOOL_USE.to_owned()],
        wait_for_stdin_before: Some(1),
        after_stdin_close: vec![r#"{"type":"system"}"#.to_owned()],
        ignores_term: true,
        exit: exit(143),
        ..FakeChild::default()
    };
    let (run, verdict) = pc_10_verdict("pc10-immune", sigint_child(), immune);
    let term = run.variant("sigterm").unwrap();
    assert_eq!(term.timings.exit_before_stdin_close, Some(false));
    assert_ne!(verdict.status, Status::Pass, "{verdict:#?}");
}

#[test]
fn a_runner_side_error_mid_turn_keeps_the_capture_and_stops_the_cli() {
    let env = Env::new("driver-error");
    let child = FakeChild {
        read_error_before: Some(2),
        survivors: true,
        exit: None,
        ..turn_child("s")
    };
    let mut spawner = FakeSpawner::new(vec![child]);
    let server = FakeServer::new();
    let run = run_one(&env, "PC-13", &mut spawner, &server, &BTreeMap::new()).unwrap();
    let c = &run.captures[0];
    assert!(c.timed_out && c.timings.prompt_written_ms.is_some());
    assert_eq!(c.stdout.len(), 2, "what was read is kept");
    let record = spawner.snapshot();
    assert_eq!(record.signals, [(0, Signal::Term)]);
    assert_eq!(
        record.group_kills,
        [0],
        "the group is killed once it is reaped"
    );
    let exit_toml = fs::read_to_string(run.raw_dir.join("main/exit.toml")).unwrap();
    assert!(exit_toml.contains("fake read error"), "{exit_toml}");
    assert!(
        exit_toml.contains("still running after it exited"),
        "{exit_toml}"
    );
    assert!(!c.turn_dir.join("mcp.json").exists());
}

#[test]
fn the_server_log_slice_never_carries_a_bearer() {
    let env = Env::new("log-secret");
    let server = FakeServer::with_tool_call("probe_echo");
    let token = server.token.expose().to_owned();
    server.log.borrow_mut()[0].body["params"]["arguments"] = json!({"text": token});
    server.log.borrow_mut()[0].path = Some(format!("/mcp?x={token}"));
    let mut spawner = FakeSpawner::new(vec![turn_child("s")]);
    let run = run_one(&env, "PC-1", &mut spawner, &server, &BTreeMap::new()).unwrap();
    let entry = &run.captures[0].server_log[0];
    assert_eq!(entry.path.as_deref(), Some("/mcp?x=REDACTED"));
    assert_eq!(entry.body["params"]["arguments"]["text"], REDACTED);
    assert!(!Env::all_text(&run.raw_dir).contains(&token));
}

#[test]
fn an_interruption_stops_the_cli_and_removes_the_token_file_and_the_canaries() {
    /// Asks the run to stop as soon as the CLI has started.
    struct StopAfterSpawn {
        inner: FakeSpawner,
        interrupt: Interrupt,
        mcp_at_spawn: bool,
    }
    impl Spawner for StopAfterSpawn {
        fn spawn(&mut self, spec: &SpawnSpec) -> anyhow::Result<Box<dyn ChildSession>> {
            self.mcp_at_spawn = spec.cwd.join("mcp.json").is_file();
            self.interrupt.request();
            self.inner.spawn(spec)
        }
    }
    let env = Env::new("interrupt");
    let mut spawner = StopAfterSpawn {
        inner: FakeSpawner::new(vec![turn_child("s"), turn_child("s")]),
        interrupt: env.ctx.interrupt.clone(),
        mcp_at_spawn: false,
    };
    let server = FakeServer::new();
    let registry = registry();
    let (pc1, pc4) = (
        registry.resolve("PC-1").unwrap(),
        registry.resolve("PC-4").unwrap(),
    );
    let err =
        run_selection(&env.ctx, &[pc1, pc4], &mut spawner, &server, &env.ledger()).unwrap_err();
    assert!(is_interrupted(&err), "{err:#}");
    assert!(spawner.mcp_at_spawn);
    let record = spawner.inner.snapshot();
    assert_eq!(record.spawned.len(), 1, "PC-4 was not started");
    assert!(record.stdin.is_empty(), "no prompt after the interruption");
    assert_eq!(record.signals, [(0, Signal::Term)], "the Kill ladder");
    let main = env.raw("PC-1").join("main");
    let exit_toml = fs::read_to_string(main.join("exit.toml")).unwrap();
    assert!(exit_toml.contains("interrupted"), "{exit_toml}");
    assert!(!Env::all_text(&env.ctx.data_dir).contains("dmcp_"));
    assert_eq!(
        fs::read_dir(claude_config_dir(&env.ctx.data_dir))
            .unwrap()
            .count(),
        0
    );
    // The turn stays counted.
    assert_eq!(QuotaLedger::load(&env.ledger()).unwrap().used("P"), 1);
}

#[test]
fn an_init_only_variant_writes_no_stdin_and_stops_the_group() {
    let env = Env::new("init-only");
    let child = FakeChild {
        stdout: vec![init_line("s", "/x", true)],
        exit: None,
        ..FakeChild::default()
    };
    let mut spawner = FakeSpawner::new(vec![child]);
    let run = run_one(
        &env,
        "PR-16-01b",
        &mut spawner,
        &FakeServer::new(),
        &BTreeMap::new(),
    )
    .unwrap();
    let record = spawner.snapshot();
    assert!(record.stdin.is_empty(), "no model turn");
    assert_eq!(record.signals, [(0, Signal::Term)]);
    assert_eq!(record.spawned[0].env["MCP_SDK_GENERATION"], "v1");
    let c = &run.captures[0];
    assert_eq!(c.timings.prompt_written_ms, None);
    assert_eq!(c.exit.unwrap().signal, Some(15));
}

/// `--model` of the spawned CLI is the run's.
fn model_on_the_command_line(model: Option<&str>) {
    let mut env = Env::new("model");
    env.ctx.model = model.map(str::to_owned);
    let mut spawner = FakeSpawner::new(vec![turn_child("s")]);
    let server = FakeServer::new();
    run_one(&env, "PC-12", &mut spawner, &server, &BTreeMap::new()).unwrap();
    let record = spawner.snapshot();
    let args = &record.spawned[0].args;
    let at = args.iter().position(|a| a == "--model");
    assert_eq!(at.map(|at| args[at + 1].as_str()), model);
}

#[test]
fn the_model_of_the_run_is_on_the_command_line() {
    model_on_the_command_line(Some("claude-sonnet-5-5"));
}

#[test]
fn without_a_model_of_the_run_the_vendor_chooses() {
    model_on_the_command_line(None);
}

#[test]
fn pc_12_is_one_short_turn_with_the_flag() {
    let env = Env::new("pc12");
    let mut spawner = FakeSpawner::new(vec![turn_child("s")]);
    let server = FakeServer::new();
    let run = run_one(&env, "PC-12", &mut spawner, &server, &BTreeMap::new()).unwrap();
    let record = spawner.snapshot();
    assert_eq!(record.stdin.len(), 1);
    assert!(record.stdin[0].1.contains(plan::PROMPT_OK));
    assert!(record.signals.is_empty());
    assert!(record.spawned[0].args.iter().any(|a| a == "--no-chrome"));
    assert!(run.captures[0].timings.result_ms.is_some());
}

#[test]
fn pm_2_uses_a_wrong_token_and_then_a_forced_403() {
    let env = Env::new("pm2");

    /// Reads the generated `mcp.json` at spawn time (it is removed at turn end).
    struct Peek {
        inner: FakeSpawner,
        mcp: Vec<String>,
    }
    impl Spawner for Peek {
        fn spawn(&mut self, spec: &SpawnSpec) -> anyhow::Result<Box<dyn ChildSession>> {
            self.mcp
                .push(fs::read_to_string(spec.cwd.join("mcp.json")).unwrap());
            self.inner.spawn(spec)
        }
    }
    // The CLI ends once its stdin is closed, as a real one does.
    let child = || FakeChild {
        stdout: vec![init_line("s", "/x", false), result_line_json("s")],
        wait_for_stdin_before: Some(0),
        after_stdin_close: vec![r#"{"type":"system","subtype":"late"}"#.to_owned()],
        exit: exit(0),
        ..FakeChild::default()
    };
    let mut spawner = Peek {
        inner: FakeSpawner::new(vec![child(), child()]),
        mcp: Vec::new(),
    };
    let server = FakeServer::new();
    let registry = registry();
    let probe = registry.resolve("PM-2").unwrap();
    let run = run_probe(
        &env.ctx,
        probe,
        plan::plan("PM-2").unwrap(),
        &mut spawner,
        &server,
        &BTreeMap::new(),
    )
    .unwrap();
    assert_eq!(run.captures.len(), 2);
    let controls = server.controls.borrow();
    let forced: Vec<_> = controls.iter().map(|c| c.forced_rejection).collect();
    assert_eq!(
        forced,
        [
            None,
            None,
            Some(crate::probes::server::perimeter::Rejection::ForbiddenOrigin),
            None
        ]
    );
    let valid = format!("Bearer {}", server.token.expose());
    assert!(!spawner.mcp[0].contains(&valid), "the wrong-token variant");
    assert!(
        spawner.mcp[0].contains("\"Bearer dmcp_"),
        "{}",
        spawner.mcp[0]
    );
    assert!(spawner.mcp[1].contains(&valid), "the forced-403 variant");
    for variant in ["wrong-token", "forbidden"] {
        let copy =
            fs::read_to_string(run.raw_dir.join(variant).join("turn-files/mcp.json")).unwrap();
        assert!(copy.contains("Bearer REDACTED"), "{copy}");
    }
    let record = spawner.inner.snapshot();
    assert_eq!(
        record.stdin.len(),
        2,
        "one short prompt each: init follows it"
    );
    assert!(
        record
            .stdin
            .iter()
            .all(|(_, l)| l.contains(plan::PROMPT_OK))
    );
    assert!(record.signals.is_empty());
    // The client is watched for a while after init, also after its result: a loop may start only then.
    for variant in ["wrong-token", "forbidden"] {
        let notes = fs::read_to_string(run.raw_dir.join(variant).join("exit.toml")).unwrap();
        assert!(
            notes.contains("observed for 15 s after system/init"),
            "{notes}"
        );
        let c = run.variant(variant).unwrap();
        assert!(!c.timed_out);
        assert_eq!(c.timings.watch_complete, Some(true));
        let read = capture::read_run(&run.raw_dir).unwrap();
        assert_eq!(read.variant(variant).unwrap().timings, c.timings, "on disk");
        assert_eq!(c.timings.result_before_stdin_close, Some(true));
        assert_eq!(c.timings.exit_before_stdin_close, Some(false));
        assert!(c.stdout.last().unwrap().contains("late"));
    }
}

/// PM-2 with a CLI that exits after its result, or (`None`) closes its stdout and runs on.
fn pm_2_watch_cut_short(exit: Option<ExitInfo>) {
    let env = Env::new("pm2-cut");
    let child = || FakeChild {
        stdout: vec![init_line("s", "/x", false), result_line_json("s")],
        wait_for_stdin_before: Some(0),
        exit,
        ..FakeChild::default()
    };
    let mut spawner = FakeSpawner::new(vec![child(), child()]);
    let server = FakeServer::new();
    let run = run_one(&env, "PM-2", &mut spawner, &server, &BTreeMap::new()).unwrap();
    assert_eq!(run.captures.len(), 2);
    for c in &run.captures {
        assert_eq!(c.timings.watch_complete, Some(false), "{exit:?}");
    }
}

#[test]
fn pm_2_a_watch_cut_short_by_a_clean_exit_is_recorded_as_one() {
    pm_2_watch_cut_short(exit(0));
}

#[test]
fn pm_2_a_watch_cut_short_by_a_failed_exit_is_recorded_as_one() {
    pm_2_watch_cut_short(exit(1));
}

#[test]
fn pm_2_a_watch_cut_short_by_a_closed_stdout_is_recorded_as_one() {
    pm_2_watch_cut_short(None);
}

#[test]
fn a_turn_without_a_watch_records_none() {
    let env = Env::new("no-watch");
    let mut spawner = FakeSpawner::new(vec![turn_child("s")]);
    let server = FakeServer::new();
    let run = run_one(&env, "PC-12", &mut spawner, &server, &BTreeMap::new()).unwrap();
    assert_eq!(run.captures[0].timings.watch_complete, None);
}

/// A `result` that comes before init ends the wait for it.
fn result_before_init(success: bool, prompts: usize) {
    let env = Env::new("early-result");
    let early =
        json!({"type": "result", "subtype": "success", "is_error": !success, "result": "x"});
    let child = FakeChild {
        // Were the wait not over, the stop before the next line would cost the whole init wait.
        stdout: vec![
            early.to_string(),
            init_line("s", "/x", true),
            result_line_json("s"),
        ],
        wait_for_stdin_before: Some(1),
        after_stdin_close: vec![r#"{"type":"system","subtype":"late"}"#.to_owned()],
        exit: exit(1),
        ..FakeChild::default()
    };
    let mut spawner = FakeSpawner::new(vec![child]);
    let server = FakeServer::new();
    let run = run_one(&env, "PC-12", &mut spawner, &server, &BTreeMap::new()).unwrap();
    assert_eq!(
        spawner.snapshot().stdin.len(),
        prompts,
        "success: {success}"
    );
    let c = &run.captures[0];
    assert_eq!(c.timings.prompt_written_ms.is_some(), success);
    let notes = fs::read_to_string(run.raw_dir.join("main/exit.toml")).unwrap();
    assert!(
        notes.contains("result came before system/init and before the prompt"),
        "{notes}"
    );
    assert!(!notes.contains("no system/init within"), "{notes}");
    assert_eq!(
        notes.contains("no prompt written: the CLI had reported an error"),
        !success
    );
}

#[test]
fn an_error_result_before_init_ends_the_wait_and_gets_no_prompt() {
    result_before_init(false, 0);
}

#[test]
fn a_successful_result_before_init_ends_the_wait_and_gets_the_prompt() {
    result_before_init(true, 1);
}

/// A server with a `probe_slow_effect` call that was answered, and `running` more that were not.
fn slow_effect_server(running: u64) -> FakeServer {
    let server = FakeServer::with_tool_call("probe_slow_effect");
    let call = server.log.borrow()[0].clone();
    let answer = LogEntry {
        dir: Direction::S2c,
        seq: 1,
        request_seq: Some(0),
        status: Some(200),
        ..call.clone()
    };
    server.log.borrow_mut().push(answer);
    server
        .log
        .borrow_mut()
        .extend((0..running).map(|n| LogEntry {
            seq: 2 + n,
            ..call.clone()
        }));
    server
}

#[test]
fn the_signal_is_for_a_call_that_still_runs() {
    for (running, signals) in [(0, 0), (1, 1)] {
        let env = Env::new("signal-running");
        let term = FakeChild {
            stdout: vec![
                init_line("s", "/x", true),
                TOOL_USE.to_owned(),
                result_line_json("s"),
            ],
            wait_for_stdin_before: Some(1),
            wait_for_signal_before: (running > 0).then_some(2),
            exit: exit(0),
            ..FakeChild::default()
        };
        let mut spawner = FakeSpawner::new(vec![term, turn_child("s")]);
        let server = slow_effect_server(running);
        run_one(&env, "PR-16-11", &mut spawner, &server, &BTreeMap::new()).unwrap();
        assert_eq!(
            spawner.snapshot().signals.len(),
            signals,
            "{running} running"
        );
    }
}

/// The removal of the empty profile fails for good: a verdict is still possible.
#[test]
fn an_empty_profile_that_cannot_be_removed_is_a_note_and_no_failed_run() {
    struct Lock(FakeSpawner, Option<PathBuf>);
    impl Spawner for Lock {
        fn spawn(&mut self, spec: &SpawnSpec) -> anyhow::Result<Box<dyn ChildSession>> {
            let dir = PathBuf::from(&spec.env["CLAUDE_CONFIG_DIR"]);
            if dir.starts_with(spec.cwd.parent().unwrap()) {
                fs::create_dir(dir.join("locked")).unwrap();
                fs::write(dir.join("locked/x"), "x").unwrap();
                fs::set_permissions(dir.join("locked"), fs::Permissions::from_mode(0o000)).unwrap();
                self.1 = Some(dir);
            }
            self.0.spawn(spec)
        }
    }
    let env = Env::new("profile-stays");
    let mut spawner = Lock(
        FakeSpawner::new(vec![failing_start(), failing_start()]),
        None,
    );
    let run = run_p_cl_19(&env, &mut spawner).unwrap();
    let dir = spawner.1.unwrap();
    assert!(dir.exists());
    let notes = fs::read_to_string(run.raw_dir.join("logged-out/exit.toml")).unwrap();
    assert!(notes.contains(&dir.display().to_string()), "{notes}");
    assert!(run.captures.iter().all(|c| c.incomplete.is_empty()));
    fs::set_permissions(dir.join("locked"), fs::Permissions::from_mode(0o700)).unwrap();
}

#[test]
fn the_removal_of_an_empty_profile_is_tried_again_for_a_while() {
    let env = Env::new("profile-retry");
    let dirs = turn_dirs(&env.ctx.data_dir, "probe-P-CL-19-y", 2, 1, "t");
    ensure_run_dir(&dirs.run_dir).unwrap();
    let path = empty_profile_dir(&dirs);
    let locked = path.join("locked");
    let mode = |mode| fs::set_permissions(&locked, fs::Permissions::from_mode(mode)).unwrap();
    let new = || {
        let profile = EmptyProfile::create(&env.ctx, &dirs).unwrap();
        fs::create_dir(&locked).unwrap();
        fs::write(locked.join("x"), "x").unwrap();
        mode(0o000);
        profile
    };
    let mut profile = new();
    let mut waits = Vec::new();
    profile
        .finish(|wait| {
            waits.push(wait);
            if waits.len() == 2 {
                mode(0o700);
            }
        })
        .unwrap();
    assert!(!path.exists());
    assert_eq!(waits, [REMOVE_PAUSE; 2]);

    let mut profile = new();
    let mut tries = 1;
    let err = profile.finish(|_| tries += 1).unwrap_err();
    assert_eq!(tries, REMOVE_TRIES, "bounded");
    assert!(
        format!("{err:#}").contains(&path.display().to_string()),
        "{err:#}"
    );
    drop(profile);
    mode(0o700);
}

#[test]
fn pc_3_is_one_short_turn_whether_or_not_the_server_is_there() {
    for (name, connected) in [("pc3", false), ("pc3-connected", true)] {
        let env = Env::new(name);
        let child = FakeChild {
            stdout: vec![init_line("s", "/x", connected), result_line_json("s")],
            wait_for_stdin_before: Some(0),
            exit: exit(0),
            ..FakeChild::default()
        };
        let mut spawner = FakeSpawner::new(vec![child]);
        let server = FakeServer::new();
        run_one(&env, "PC-3", &mut spawner, &server, &BTreeMap::new()).unwrap();
        let record = spawner.snapshot();
        assert_eq!(record.stdin.len(), 1, "{name}");
        assert!(record.signals.is_empty(), "{name}");
        assert!(record.spawned[0].args.iter().any(|a| a == "--safe-mode"));
    }
}

#[test]
fn pr_16_11_switches_its_tool_and_the_drop_on_for_its_variants_only() {
    let env = Env::new("pr1611");
    let term = FakeChild {
        stdout: vec![init_line("s", "/x", true), TOOL_USE.to_owned()],
        wait_for_stdin_before: Some(1),
        wait_for_signal_before: Some(2),
        ..FakeChild::default()
    };
    let mut spawner = FakeSpawner::new(vec![term, turn_child("s")]);
    let server = FakeServer::with_tool_call("probe_slow_effect");
    let run = run_one(&env, "PR-16-11", &mut spawner, &server, &BTreeMap::new()).unwrap();
    let record = spawner.snapshot();
    assert_eq!(record.signals, [(0, Signal::Term)]);
    assert_eq!(record.stdin.len(), 2);
    assert_eq!(run.captures[0].signals.len(), 1);
    let controls = server.controls.borrow();
    let seen: Vec<(bool, bool)> = controls
        .iter()
        .map(|c| (c.slow_effect, c.drop_call.is_some()))
        .collect();
    assert_eq!(
        seen,
        [(true, false), (false, false), (true, true), (false, false)]
    );
    for p in plan::PLANS.iter().filter(|p| p.id != "PR-16-11") {
        assert!(
            p.variants
                .iter()
                .all(|v| !v.slow_effect && v.drop_call.is_none()),
            "{}",
            p.id
        );
    }
}

/// A spawner that looks at the profile directory of each child, and can do something to the one that is spawned.
struct ProfilePeek {
    inner: FakeSpawner,
    /// Per child: `CLAUDE_CONFIG_DIR`, its mode, and how many entries it had.
    seen: Vec<(PathBuf, u32, usize)>,
}

impl Spawner for ProfilePeek {
    fn spawn(&mut self, spec: &SpawnSpec) -> anyhow::Result<Box<dyn ChildSession>> {
        let dir = PathBuf::from(&spec.env["CLAUDE_CONFIG_DIR"]);
        let mode = fs::symlink_metadata(&dir).unwrap().permissions().mode() & 0o777;
        self.seen
            .push((dir.clone(), mode, fs::read_dir(&dir).unwrap().count()));
        if dir.starts_with(spec.cwd.parent().unwrap()) {
            // What a CLI would leave there.
            fs::create_dir(dir.join("projects")).unwrap();
            fs::write(dir.join("projects/session.jsonl"), "{}").unwrap();
        }
        self.inner.spawn(spec)
    }
}

/// P-CL-19's children: a CLI that prints its error result at once, and one that cannot log in.
fn failing_start() -> FakeChild {
    FakeChild {
        stdout: vec![
            json!({"type": "result", "subtype": "error_during_execution", "is_error": true})
                .to_string(),
        ],
        wait_for_stdin_before: Some(0),
        exit: exit(1),
        ..FakeChild::default()
    }
}

fn run_p_cl_19(env: &Env, spawner: &mut dyn Spawner) -> anyhow::Result<ProbeRun> {
    run_probe(
        &env.ctx,
        registry().resolve("P-CL-19").unwrap(),
        plan::plan("P-CL-19").unwrap(),
        spawner,
        &FakeServer::new(),
        &BTreeMap::new(),
    )
}

#[test]
fn p_cl_19_resumes_a_made_up_session_and_then_starts_in_an_empty_profile() {
    let env = Env::new("pcl19");
    let dedicated = claude_config_dir(&env.ctx.data_dir);
    let mut spawner = ProfilePeek {
        inner: FakeSpawner::new(vec![failing_start(), failing_start()]),
        seen: Vec::new(),
    };
    let run = run_p_cl_19(&env, &mut spawner).unwrap();
    let record = spawner.inner.snapshot();
    assert_eq!(record.stdin.len(), 2, "both write the prompt");
    assert!(
        record
            .stdin
            .iter()
            .all(|(_, l)| l.contains(plan::PROMPT_OK))
    );

    let has = |child: usize, flag: &str| record.spawned[child].args.iter().any(|a| a == flag);
    assert!(has(0, "--resume") && !has(0, "--session-id"));
    assert!(has(1, "--session-id") && !has(1, "--resume"));
    let id = record.spawned[0].args.last().unwrap();
    assert_eq!((id.len(), id.matches('-').count()), (36, 4), "{id}");

    assert_eq!(spawner.seen[0].0, dedicated);
    let (empty, mode, entries) = &spawner.seen[1];
    assert_ne!(*empty, dedicated);
    assert!(
        empty.starts_with(env.ctx.data_dir.join("run")),
        "{}",
        empty.display()
    );
    assert_eq!((*mode, *entries), (0o700, 0));
    assert!(!empty.exists(), "removed with what was in it");
    assert!(dedicated.is_dir());
    assert_eq!(
        fs::read_dir(&dedicated).unwrap().count(),
        0,
        "the dedicated profile is as it was"
    );
    // Otherwise the normal recipe: the two environments differ in the profile and the turn directory only.
    let keys = |child: usize| {
        record.spawned[child]
            .env
            .keys()
            .cloned()
            .collect::<Vec<_>>()
    };
    assert_eq!(keys(0), keys(1));
    assert_eq!(run.captures.len(), 2);
}

#[test]
fn a_profile_that_is_not_new_and_empty_is_refused_before_the_spawn() {
    let env = Env::new("profile-checks");
    let dirs = turn_dirs(&env.ctx.data_dir, "probe-P-CL-19-x", 2, 1, "t");
    ensure_run_dir(&dirs.run_dir).unwrap();
    let path = empty_profile_dir(&dirs);

    // Something is there already: a directory, also an empty one, or a symlink.
    fs::create_dir(&path).unwrap();
    assert!(EmptyProfile::create(&env.ctx, &dirs).is_err());
    assert!(path.is_dir(), "what is not ours is not removed");
    fs::remove_dir(&path).unwrap();
    let elsewhere = env.base.join("elsewhere");
    fs::create_dir(&elsewhere).unwrap();
    std::os::unix::fs::symlink(&elsewhere, &path).unwrap();
    assert!(EmptyProfile::create(&env.ctx, &dirs).is_err());
    fs::remove_file(&path).unwrap();

    // It is not empty any more.
    let profile = EmptyProfile::create(&env.ctx, &dirs).unwrap();
    profile.check().unwrap();
    fs::write(path.join("settings.json"), "{}").unwrap();
    let err = profile.check().unwrap_err().to_string();
    assert!(err.contains("not empty"), "{err}");
    drop(profile);
    assert!(
        !path.exists(),
        "removed when the variant ends without a spawn"
    );

    // Others may enter it.
    let profile = EmptyProfile::create(&env.ctx, &dirs).unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
    let err = profile.check().unwrap_err().to_string();
    assert!(err.contains("0700"), "{err}");
    drop(profile);

    // Another directory, or a symlink, took its place.
    let mut profile = EmptyProfile::create(&env.ctx, &dirs).unwrap();
    fs::rename(&path, env.base.join("moved")).unwrap();
    std::os::unix::fs::symlink(&elsewhere, &path).unwrap();
    assert!(profile.check().is_err());
    let err = profile.finish(|_| panic!("not tried again")).unwrap_err();
    assert!(err.to_string().contains("not the directory of this run"));
    drop(profile);
    assert!(elsewhere.is_dir(), "a symlink is never followed");
    assert!(fs::symlink_metadata(&path).unwrap().is_symlink());
}

#[test]
fn no_variable_besides_the_recipes_reaches_a_logged_out_cli() {
    let env = Env::new("logged-out-env");
    let dirs = turn_dirs(&env.ctx.data_dir, "r", 1, 1, "t");
    let variant = plan::plan("P-CL-19").unwrap().variants[1];
    let mut host = env.ctx.clone();
    host.host.os = Os::Linux;
    host.host.dbus_session_bus_address = Some("unix:path=/x".into());
    host.host.xdg_runtime_dir = Some("/x".into());
    for ctx in [&env.ctx, &host] {
        let session = Session::New {
            session_id: "s".into(),
        };
        let recipe = recipes::claude_full_lockdown(&recipe_input(
            ctx, &variant, &dirs, 1, "dmcp_x", session,
        ));
        check_logged_out_env(&recipe.env).unwrap();
        for name in NEVER_SET.iter().copied().chain([
            "ANTHROPIC_BASE_URL",
            "CLAUDE_CODE_USE_BEDROCK",
            "AWS_BEARER_TOKEN_BEDROCK",
            "AWS_PROFILE",
            "GOOGLE_APPLICATION_CREDENTIALS",
            "MCP_SDK_GENERATION",
            "SOMETHING_NEW",
        ]) {
            let mut env = recipe.env.clone();
            env.insert(name.to_owned(), "never-shown".to_owned());
            let err = check_logged_out_env(&env).unwrap_err().to_string();
            assert!(err.contains(name) && !err.contains("never-shown"), "{err}");
        }
    }
}

/// A finished PC-6 run whose session is `sess-6`, as the runs a resume reads.
fn pc6_run(env: &Env) -> (PathBuf, BTreeMap<String, ProbeRun>) {
    let mut spawner = FakeSpawner::new(vec![turn_child("sess-6")]);
    let run = run_one(
        env,
        "PC-6",
        &mut spawner,
        &FakeServer::new(),
        &BTreeMap::new(),
    )
    .unwrap();
    let dir = run.captures[0].turn_dir.clone();
    (dir, BTreeMap::from([("PC-6".to_owned(), run)]))
}

/// Resumes PC-6 under `probe` and returns what was spawned.
fn resume(env: &Env, probe: &str, earlier: &BTreeMap<String, ProbeRun>) -> SpawnSpec {
    let mut spawner = FakeSpawner::new(vec![turn_child("sess-6")]);
    run_one(env, probe, &mut spawner, &FakeServer::new(), earlier).unwrap();
    spawner.snapshot().spawned.remove(0)
}

#[test]
fn pc_7_resumes_the_session_in_the_same_turn_dir() {
    let env = Env::new("resume");
    let (pc6_dir, earlier) = pc6_run(&env);
    let spec = resume(&env, "PC-7", &earlier);
    // The fixture of spec 11 §3.2 row PC-7: both streams in one file, PC-6's first.
    let joined =
        fs::read_to_string(env.raw("PC-7").join("claude_resume_cumulative_usage.jsonl")).unwrap();
    let lines: Vec<Value> = joined
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    let kinds: Vec<&str> = lines.iter().map(|v| v["type"].as_str().unwrap()).collect();
    assert_eq!(
        kinds,
        ["system", "user", "result", "system", "user", "result"]
    );
    let pc6: String = fs::read_to_string(env.raw("PC-6").join("main/stdout.jsonl")).unwrap();
    assert!(joined.starts_with(&pc6));
    assert_eq!(lines[0]["session_id"], lines[3]["session_id"]);
    assert_eq!(&spec.args[spec.args.len() - 2..], ["--resume", "sess-6"]);
    assert_eq!(spec.cwd, pc6_dir, "PC-7 resumes from the same cwd");
}

#[test]
fn p_cl_10_resumes_from_a_new_turn_dir_after_deleting_the_old_one() {
    let env = Env::new("resume-new-dir");
    let (pc6_dir, earlier) = pc6_run(&env);
    let spec = resume(&env, "P-CL-10", &earlier);
    assert_eq!(&spec.args[spec.args.len() - 2..], ["--resume", "sess-6"]);
    assert_ne!(spec.cwd, pc6_dir, "P-CL-10 resumes from a new cwd");
    assert!(!pc6_dir.exists(), "the original turn dir was deleted first");

    // A recorded turn dir outside <data>/run/ is never deleted.
    let outside = env.base.join("elsewhere/1-1-x");
    fs::create_dir_all(&outside).unwrap();
    assert!(remove_turn_dir(&env.ctx, &outside).is_err());
    assert!(outside.exists());
    assert!(remove_turn_dir(&env.ctx, &env.ctx.data_dir.join("run")).is_err());
}

/// The turn directory of a resume comes from a capture on disk.
#[test]
fn a_recorded_turn_dir_that_leads_out_of_the_run_directory_is_never_used_or_deleted() {
    use std::os::unix::fs::symlink;
    let env = Env::new("resume-out");
    let (pc6_dir, mut earlier) = pc6_run(&env);
    let vendor = env.ctx.host.home.join(".claude");
    let settings = vendor.join("1-1-x/settings.json");
    fs::create_dir_all(vendor.join("1-1-x")).unwrap();
    fs::write(&settings, "owner data").unwrap();
    let run_root = env.ctx.data_dir.join("run");
    symlink(&vendor, run_root.join("link")).unwrap();
    symlink(vendor.join("1-1-x"), run_root.join("last")).unwrap();
    let dotdot = run_root.join("../../../../.claude/1-1-x");
    assert!(dotdot.join("settings.json").is_file());
    check_turn_dir(&env.ctx, &pc6_dir).unwrap();
    for bad in ["link/1-1-x", "last", "../../../../.claude/1-1-x", ""] {
        let dir = run_root.join(bad);
        assert!(check_turn_dir(&env.ctx, &dir).is_err(), "{bad}");
        assert!(remove_turn_dir(&env.ctx, &dir).is_err(), "{bad}");
    }
    for (probe, recorded) in [("PC-7", dotdot), ("P-CL-10", run_root.join("link/1-1-x"))] {
        earlier.get_mut("PC-6").unwrap().captures[0].turn_dir = recorded;
        let mut spawner = FakeSpawner::new(vec![turn_child("sess-6")]);
        let outcome = run_one(&env, probe, &mut spawner, &FakeServer::new(), &earlier);
        let err = format!("{:#}", outcome.unwrap_err());
        assert!(err.contains("refusing"), "{probe}: {err}");
        assert!(spawner.snapshot().spawned.is_empty(), "{probe}");
    }
    assert_eq!(fs::read_to_string(&settings).unwrap(), "owner data");
    assert_eq!(fs::read_dir(vendor.join("1-1-x")).unwrap().count(), 1);
}

#[test]
fn a_resume_without_a_pc_6_capture_is_an_error_not_a_fresh_session() {
    let env = Env::new("resume-missing");
    let mut spawner = FakeSpawner::new(vec![turn_child("x")]);
    let server = FakeServer::new();
    assert!(run_one(&env, "PC-7", &mut spawner, &server, &BTreeMap::new()).is_err());
    assert!(spawner.snapshot().spawned.is_empty());
}

#[test]
fn a_child_that_does_not_exit_after_stdin_close_gets_the_kill_ladder() {
    let env = Env::new("ladder");
    let mut child = turn_child("s");
    child.exit = None;
    let mut spawner = FakeSpawner::new(vec![child]);
    let run = run_one(
        &env,
        "PC-13",
        &mut spawner,
        &FakeServer::new(),
        &BTreeMap::new(),
    )
    .unwrap();
    let c = &run.captures[0];
    assert!(c.timed_out);
    assert_eq!(
        c.signals.iter().map(|s| s.signal).collect::<Vec<_>>(),
        [Signal::Term]
    );
    assert_eq!(c.exit.unwrap().signal, Some(15));
}

#[test]
fn a_derived_probe_spawns_nothing() {
    let env = Env::new("derived");
    let mut spawner = FakeSpawner::new(Vec::new());
    let run = run_one(
        &env,
        "PC-5",
        &mut spawner,
        &FakeServer::new(),
        &BTreeMap::new(),
    )
    .unwrap();
    assert!(run.captures.is_empty());
    assert!(spawner.snapshot().spawned.is_empty());
    assert!(run.raw_dir.is_dir());
    assert!(!env.ctx.data_dir.join("run").exists());
}

#[test]
fn the_vendor_command_and_the_binary_observation_run_without_a_model_turn() {
    let env = Env::new("commands");
    let mut ctx = env.ctx.clone();
    ctx.cli_bin =
        crate::verify::exec::workspace_root().join("xtask/testdata/probes-fake-cli/claude");
    let version = || FakeChild::lines(&["2.1.332 (Claude Code)"]);
    let registry = registry();

    let mut spawner = FakeSpawner::new(vec![FakeChild::lines(&[r#"{"authMethod":"x"}"#])]);
    let pc11 = registry.resolve("PC-11").unwrap();
    let run = run_probe(
        &ctx,
        pc11,
        plan::plan("PC-11").unwrap(),
        &mut spawner,
        &FakeServer::new(),
        &BTreeMap::new(),
    )
    .unwrap();
    let record = spawner.snapshot();
    assert_eq!(record.spawned[0].args, ["auth", "status", "--json"]);
    assert!(record.stdin.is_empty());
    check_env(&record.spawned[0].env).unwrap();
    assert!(record.spawned[0].env.contains_key("CLAUDE_CONFIG_DIR"));
    assert_eq!(run.captures[0].stdout, [r#"{"authMethod":"x"}"#]);

    let mut spawner = FakeSpawner::new(vec![version(), version()]);
    ctx.binary_start = Some(observe_binary(&mut spawner, &ctx, &env.base).unwrap());
    let pcl12 = registry.resolve("P-CL-12").unwrap();
    let run = run_probe(
        &ctx,
        pcl12,
        plan::plan("P-CL-12").unwrap(),
        &mut spawner,
        &FakeServer::new(),
        &BTreeMap::new(),
    )
    .unwrap();
    let records: Vec<Value> = run.captures[0].stdout_json();
    assert_eq!(records.len(), 2);
    assert_eq!(records[0]["when"], "start");
    assert_eq!(records[1]["when"], "end");
    assert_eq!(records[1]["version"], "2.1.332 (Claude Code)");
    assert_eq!(records[0]["sha256"], records[1]["sha256"]);
    assert_eq!(records[1]["sha256"].as_str().unwrap().len(), 64);
    assert!(
        spawner
            .snapshot()
            .spawned
            .iter()
            .all(|s| s.args == ["--version"])
    );
}

#[test]
fn p_sys_01_records_the_process_formats_of_a_sleeping_wrapper() {
    let env = Env::new("psys");
    let wrapper = FakeChild {
        exit: None,
        ..FakeChild::default()
    };
    let mut spawner = FakeSpawner::new(vec![
        wrapper,
        FakeChild::lines(&["{ sec = 1, usec = 0 } Mon Nov 30 00:00:00 2026"]),
        FakeChild::lines(&["Mon Nov 30 00:00:01 2026"]),
        FakeChild::lines(&["/bin/sh"]),
    ]);
    let run = run_one(
        &env,
        "P-SYS-01",
        &mut spawner,
        &FakeServer::new(),
        &BTreeMap::new(),
    )
    .unwrap();
    let record = spawner.snapshot();
    let programs: Vec<String> = record
        .spawned
        .iter()
        .map(|s| {
            s.program
                .file_name()
                .unwrap()
                .to_string_lossy()
                .into_owned()
        })
        .collect();
    assert_eq!(programs, ["wrapper.sh", "sysctl", "ps", "ps"]);
    assert_eq!(record.spawned[2].args, ["-o", "lstart=", "-p", "4242"]);
    assert_eq!(
        record.signals,
        [(0, Signal::Term)],
        "the wrapper is stopped"
    );
    let wrapper_path = &record.spawned[0].program;
    assert_eq!(fs::read_to_string(wrapper_path).unwrap(), WRAPPER_SCRIPT);
    let records = run.captures[0].stdout_json();
    assert_eq!(records[0]["record"], "wrapper");
    assert_eq!(records[3]["stdout"], "/bin/sh");
}

#[test]
fn bearer_for_a_wrong_token_is_well_formed_and_different() {
    let server_token = ProbeToken::from_bytes(&[7; 32]);
    let valid = plan::BASE;
    assert_eq!(
        bearer_for(&valid, &server_token).unwrap(),
        server_token.expose()
    );
    let wrong = Variant {
        bearer: Bearer::Wrong,
        ..plan::BASE
    };
    let bearer = bearer_for(&wrong, &server_token).unwrap();
    assert_ne!(bearer, server_token.expose());
    assert!(bearer.starts_with("dmcp_") && bearer.len() == ProbeToken::LEN);
}

#[test]
fn dry_run_prints_the_recipe_and_writes_nothing() {
    let env = Env::new("dry");
    let registry = registry();
    let selection = select(registry, Some("C"), &[]).unwrap();
    let ordered = run_order(&selection);
    assert_eq!(
        ordered.last().unwrap().id,
        "P-CL-12",
        "the binary observer goes last"
    );
    let before = Env::all_text(&env.base);
    let lines = dry_run_lines(&env.ctx, &ordered);
    let text = lines.join("\n");
    assert!(text.contains("--mcp-config"), "{text}");
    assert!(text.contains("env: CLAUDE_CONFIG_DIR="), "{text}");
    assert!(
        text.contains("\"Authorization\":\"Bearer REDACTED\""),
        "{text}"
    );
    assert!(
        !text.contains("dmcp_"),
        "no token, not even the placeholder"
    );
    assert!(text.contains("--resume '<session of PC-6>'"), "{text}");
    assert!(text.contains("--resume '<made-up session-uuid>'"), "{text}");
    assert!(
        text.contains("empty-profile-2-1-<turn-id> (0700, new and empty"),
        "{text}"
    );
    assert!(text.contains("PC-5 (0 turn(s) reserved)"));
    assert!(text.contains("auth status --json"), "{text}");
    assert!(
        text.contains("providers/claude/config/CLAUDE.md"),
        "canary files are listed: {text}"
    );
    assert!(
        text.contains("not planted: profile/mcp-server:")
            && text.contains("not planted: profile/plugin:"),
        "{text}"
    );
    let summary = dry_run_summary(&ordered, "P", 0, DEFAULT_MAX_TURNS);
    assert!(
        summary.starts_with("dry run: 21 probe(s), 20 turn(s) to reserve under milestone P"),
        "{summary}"
    );
    assert!(
        summary.contains("would fit; nothing was spawned"),
        "{summary}"
    );
    assert!(dry_run_summary(&ordered, "P", 26, 40).contains("would be refused"));
    assert!(!text.contains("REFUSED"), "{text}");
    assert_eq!(Env::all_text(&env.base), before);
    assert!(!env.ctx.data_dir.join("run").exists());
    assert!(!env.ctx.root.join("target").exists());
}

#[test]
fn cli_resolution_skips_relative_and_non_executable_entries() {
    let env = Env::new("resolve");
    let rel = env.base.join("rel");
    let noexec = env.base.join("noexec");
    let good = env.base.join("good");
    for dir in [&rel, &noexec, &good] {
        fs::create_dir_all(dir).unwrap();
    }
    fs::write(noexec.join("claude"), "x").unwrap();
    fs::write(good.join("claude"), "#!/bin/sh\n").unwrap();
    fs::set_permissions(good.join("claude"), fs::Permissions::from_mode(0o755)).unwrap();
    let path =
        std::env::join_paths(["rel", noexec.to_str().unwrap(), good.to_str().unwrap()]).unwrap();
    assert_eq!(
        resolve_cli("claude", Some(&path)).unwrap(),
        good.join("claude")
    );
    assert!(resolve_cli("missing", Some(&path)).is_err());
    assert!(resolve_cli("a/claude", Some(&path)).is_err());
    assert!(resolve_cli("claude", None).is_err());
}

#[test]
fn host_values_come_from_the_injected_environment() {
    let get = |k: &str| match k {
        "HOME" => Some(OsString::from("/h")),
        "USER" => Some(OsString::from("u")),
        "ANTHROPIC_API_KEY" => Some(OsString::from("never-read")),
        _ => None,
    };
    let host = host_env_from(Os::Linux, &get).unwrap();
    assert_eq!(host.home, PathBuf::from("/h"));
    assert_eq!(host.user.as_deref(), Some("u"));
    assert_eq!(host.logname, None);
    assert!(host_env_from(Os::MacOs, &|_| None).is_err());
    assert!(host_env_from(Os::MacOs, &|_| Some(OsString::from("rel"))).is_err());
}

#[test]
fn result_lines_name_the_status() {
    let verdict = Verdict::needs_human("PC-5", "none seen");
    assert_eq!(result_line(&verdict), "PC-5 needs-human none seen");
}

#[test]
fn a_dry_run_reports_the_count_of_the_data_directory_and_creates_nothing() {
    let env = Env::new("dry-count");
    let pc10 = registry().resolve("PC-10").unwrap();
    let ledger = env.ctx.data_dir.join("probes/turns.toml");
    let last = || {
        let lines = dry_run_report(&env.ctx, &[pc10]).unwrap();
        lines.last().unwrap().clone()
    };
    // No ledger is an empty ledger, and stays absent.
    assert!(last().contains("0 of 40 used: would fit"), "{}", last());
    assert!(!env.ctx.data_dir.join("probes").exists());
    fs::create_dir(env.ctx.data_dir.join("probes")).unwrap();
    fs::write(&ledger, "[counts]\nP = 39\nM2 = 1\n").unwrap();
    assert!(
        last().contains("39 of 40 used: would be refused"),
        "{}",
        last()
    );
    assert_eq!(
        fs::read_dir(env.ctx.data_dir.join("probes"))
            .unwrap()
            .count(),
        1,
        "no lock"
    );
    // A ledger that cannot be read is an error, not a count of 0.
    fs::write(&ledger, "counts = 3\n").unwrap();
    assert!(dry_run_report(&env.ctx, &[pc10]).is_err());
}

/// The observation window is for what a client does after init: without one there is nothing to observe.
#[test]
fn an_init_only_variant_without_init_is_not_said_to_have_been_observed() {
    let env = Env::new("init-only-none");
    // A CLI that prints system/init only after its first line of stdin, which this method never writes.
    let silent = || FakeChild {
        stdout: vec![init_line("s", "/x", true)],
        wait_for_stdin_before: Some(0),
        ..FakeChild::default()
    };
    let mut spawner = FakeSpawner::new(vec![silent(), silent()]);
    let run = run_one(
        &env,
        "PM-2",
        &mut spawner,
        &FakeServer::new(),
        &BTreeMap::new(),
    )
    .unwrap();
    for capture in &run.captures {
        let text =
            fs::read_to_string(run.raw_dir.join(&capture.variant).join("exit.toml")).unwrap();
        assert!(text.contains("no system/init"), "{text}");
        assert!(!text.contains("observed for"), "{text}");
    }
}

/// Tests that write many files: what they cost depends on how busy the disk is.
mod slow {
    use super::*;

    /// The record of one kind (`file`, `link`, `command`) whose path or argv contains `what`.
    fn record_with<'a>(records: &'a [Value], kind: &str, what: &str) -> &'a Value {
        records
            .iter()
            .find(|r| r["record"] == kind && r.to_string().contains(what))
            .unwrap_or_else(|| panic!("no {kind} record with {what}"))
    }

    /// `HH:MM` of an epoch-millisecond time in UTC.
    fn utc_minute(ms: i64) -> (i64, i64) {
        let minutes = ms.div_euclid(60_000);
        (
            minutes.div_euclid(60).rem_euclid(24),
            minutes.rem_euclid(60),
        )
    }

    /// P-SYS-01's Linux half (spec 11 decision 59): the recipe, through the real runner and spawner, on the machine
    /// that runs the test. The nightly slow tier runs it on Linux; on another system it returns at once (the macOS
    /// half has its recording of 2026-11-30). It fails, with every record in the message, when a format is not the one
    /// that spec 05 §3.2 relies on: field 22 of `/proc/<pid>/stat` a number, `/proc/<pid>/exe` the resolved
    /// interpreter of the script wrapper, the boot id a UUID; and `ps` with `TZ=UTC LC_ALL=C` prints the start as
    /// `Www Mmm dd hh:mm:ss yyyy` in UTC and the wrapper's file name as its command. No vendor CLI runs.
    #[test]
    fn p_sys_01_records_the_linux_formats() {
        if !cfg!(target_os = "linux") {
            return;
        }
        let mut env = Env::new("psys-linux");
        env.ctx.host.os = Os::Linux;
        env.ctx.clock = wall_clock_ms;
        let registry = registry();
        let probe = registry.resolve("P-SYS-01").unwrap();
        let plan = plan::plan("P-SYS-01").unwrap();
        let server = FakeServer::new();
        let run = run_probe(
            &env.ctx,
            probe,
            plan,
            &mut spawn::SystemSpawner,
            &server,
            &BTreeMap::new(),
        )
        .unwrap();
        let c = &run.captures[0];
        let shown = c.stdout.join("\n");
        let verdict = checks::evaluate(
            &run,
            &checks::CheckInputs {
                runs: &BTreeMap::new(),
                expected_tools: &[],
                certified_version: checks::CERTIFIED_CLAUDE_VERSION,
            },
        );
        assert!(
            verdict.status == checks::Status::NeedsHuman
                && verdict.summary.contains("format(s) recorded"),
            "{verdict:#?}\n{shown}"
        );
        let records = c.stdout_json();
        let stat = record_with(&records, "file", "/stat")["content"]
            .as_str()
            .unwrap();
        let after_comm = &stat[stat.rfind(')').unwrap() + 1..];
        let field_22 = after_comm.split_whitespace().nth(19).unwrap_or("");
        assert!(
            !field_22.is_empty() && field_22.bytes().all(|b| b.is_ascii_digit()),
            "field 22 of /proc/<pid>/stat: {field_22:?}\n{shown}"
        );
        let boot_id = record_with(&records, "file", "boot_id")["content"]
            .as_str()
            .unwrap()
            .trim();
        let uuid =
            regex::Regex::new("^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$")
                .unwrap();
        assert!(uuid.is_match(boot_id), "boot_id: {boot_id:?}\n{shown}");
        let exe = record_with(&records, "link", "/exe")["target"]
            .as_str()
            .unwrap();
        let interpreter = fs::canonicalize("/bin/sh").unwrap();
        assert_eq!(Path::new(exe), interpreter, "/proc/<pid>/exe\n{shown}");
        let ps = |field: &str| -> String {
            let record = record_with(&records, "command", field);
            assert_eq!(
                record["env"],
                json!({"LC_ALL": "C", "TZ": "UTC"}),
                "{shown}"
            );
            assert_eq!(record["exit"]["code"], 0, "{shown}");
            record["stdout"].as_str().unwrap().trim().to_owned()
        };
        let lstart = ps("lstart=");
        let shape = regex::Regex::new(
            r"^[A-Z][a-z]{2} [A-Z][a-z]{2} [ 0-9][0-9] ([0-9]{2}):([0-9]{2}):[0-9]{2} [0-9]{4}$",
        )
        .unwrap();
        let caps = shape
            .captures(&lstart)
            .unwrap_or_else(|| panic!("ps -o lstart=: {lstart:?}\n{shown}"));
        let printed: (i64, i64) = (caps[1].parse().unwrap(), caps[2].parse().unwrap());
        let spawned = c.spawned_at_ms.unwrap();
        let near: Vec<(i64, i64)> = [-60_000, 0, 60_000]
            .iter()
            .map(|d| utc_minute(spawned + d))
            .collect();
        assert!(
            near.contains(&printed),
            "ps -o lstart= is not in UTC: {lstart:?} vs {near:?}\n{shown}"
        );
        assert_eq!(ps("comm="), "wrapper.sh", "ps -o comm=\n{shown}");
    }

    #[test]
    fn the_token_file_is_removed_when_the_spawn_or_the_server_fails() {
        let failing_spawn = FakeChild {
            fail_spawn: true,
            ..FakeChild::default()
        };
        for (name, child, broken) in [
            ("token-spawn", failing_spawn, false),
            ("token-server", turn_child("s"), true),
        ] {
            let env = Env::new(name);
            let mut server = FakeServer::new();
            server.broken = broken;
            let mut spawner = FakeSpawner::new(vec![child]);
            assert!(run_one(&env, "PC-1", &mut spawner, &server, &BTreeMap::new()).is_err());
            assert!(
                !Env::all_text(&env.ctx.data_dir).contains("dmcp_"),
                "{name}: a token was left behind"
            );
            assert_eq!(
                fs::read_dir(claude_config_dir(&env.ctx.data_dir))
                    .unwrap()
                    .count(),
                0,
                "{name}: canaries were left behind"
            );
        }
    }
}
