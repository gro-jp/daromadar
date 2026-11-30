//! Where a run reads and writes, and what it finds out before a turn is reserved. A temporary directory plays
//! the owner's home; nothing here starts a process.

use std::fs;
use std::os::unix::fs::symlink;

use super::flow_tests::{
    Env, FakeServer, NOW_MS, TOOL_USE, exit, init_line, registry, run_one, turn_child,
};
use super::spawn::fake::{FakeChild, FakeSpawner};
use super::*;

/// Files and directories below a directory.
fn below(dir: &Path) -> usize {
    walkdir::WalkDir::new(dir).min_depth(1).into_iter().count()
}

/// Runs a selection; what it returned, what was spawned and the turns counted.
fn select_and_run(
    ctx: &RunContext,
    env: &Env,
    ids: &[&str],
    children: Vec<FakeChild>,
) -> (anyhow::Result<Vec<Verdict>>, usize, u32) {
    let probes: Vec<&Probe> = ids.iter().map(|i| registry().resolve(i).unwrap()).collect();
    let mut spawner = FakeSpawner::new(children);
    let server = FakeServer::with_tool_call("probe_echo");
    let outcome = run_selection(ctx, &probes, &mut spawner, &server, &env.ledger());
    (
        outcome.map(|all| all.into_iter().map(|(_, verdict)| verdict).collect()),
        spawner.snapshot().spawned.len(),
        QuotaLedger::load(&env.ledger()).unwrap().used("P"),
    )
}

/// The same as a text of the error.
fn refused(ctx: &RunContext, env: &Env, ids: &[&str]) -> (String, usize, u32) {
    let (outcome, spawned, used) =
        select_and_run(ctx, env, ids, vec![turn_child("s"), turn_child("s")]);
    (format!("{:#}", outcome.unwrap_err()), spawned, used)
}

/// The owner's `~/.claude`, with something in it.
fn vendor(env: &Env) -> PathBuf {
    let dir = env.ctx.host.home.join(".claude/projects");
    fs::create_dir_all(&dir).unwrap();
    dir
}

#[test]
fn captures_never_land_behind_a_symlink_below_the_raw_directory() {
    let env = Env::new("place-raw-link");
    let vendor = vendor(&env);
    let raw = env.ctx.root.join(capture::RAW_ROOT);
    fs::create_dir_all(&raw).unwrap();
    symlink(&vendor, raw.join("PC-13")).unwrap();
    let (err, spawned, used) = refused(&env.ctx, &env, &["PC-13"]);
    assert!(err.contains("symlink"), "{err}");
    assert_eq!((spawned, used, below(&vendor)), (0, 0, 0));
}

#[test]
fn a_file_of_a_capture_that_is_a_symlink_is_not_read() {
    let env = Env::new("place-file-link");
    let mut spawner = FakeSpawner::new(vec![turn_child("sess-6")]);
    let server = FakeServer::new();
    let run = run_one(&env, "PC-6", &mut spawner, &server, &BTreeMap::new()).unwrap();
    let stdout = run.raw_dir.join("main/stdout.jsonl");
    let stash = vendor(&env).join("session.jsonl");
    fs::rename(&stdout, &stash).unwrap();
    symlink(&stash, &stdout).unwrap();
    assert!(capture::read_run(&run.raw_dir).is_err());
}

#[test]
fn a_resumed_turn_never_gets_a_tmpdir_that_leads_into_the_vendor_home() {
    let env = Env::new("place-tmp");
    let vendor = vendor(&env);
    let mut spawner = FakeSpawner::new(vec![turn_child("sess-6")]);
    let server = FakeServer::new();
    let pc6 = run_one(&env, "PC-6", &mut spawner, &server, &BTreeMap::new()).unwrap();
    let tmp = pc6.captures[0].turn_dir.join("tmp");
    fs::remove_dir(&tmp).unwrap();
    symlink(&vendor, &tmp).unwrap();
    let mut ctx = env.ctx.clone();
    ctx.clock = || NOW_MS + 86_400_000;
    let (err, spawned, used) = refused(&ctx, &env, &["PC-7"]);
    assert!(err.contains("symlink"), "{err}");
    assert_eq!((spawned, used), (0, 0));
}

#[test]
fn a_probe_without_a_place_for_its_captures_reserves_nothing() {
    let env = Env::new("place-raw-file");
    let raw = env.ctx.root.join(capture::RAW_ROOT);
    fs::create_dir_all(&raw).unwrap();
    fs::write(raw.join("PC-4"), "a file").unwrap();
    for _ in 0..2 {
        let (_, spawned, used) = refused(&env.ctx, &env, &["PC-4"]);
        assert_eq!((spawned, used), (0, 0));
    }
}

#[test]
fn a_probe_whose_canaries_cannot_be_planted_reserves_nothing() {
    let env = Env::new("place-canary");
    let profile = claude_config_dir(&env.ctx.data_dir);
    symlink(&env.base, profile.join("skills")).unwrap();
    let (err, spawned, used) = refused(&env.ctx, &env, &["PC-4"]);
    assert!(err.contains("not a real directory"), "{err}");
    assert_eq!((spawned, used), (0, 0));
    assert_eq!(
        fs::read_dir(&profile).unwrap().count(),
        1,
        "nothing was planted"
    );
}

#[test]
fn a_path_that_a_capture_cannot_record_reserves_nothing() {
    use std::os::unix::ffi::OsStringExt as _;
    let env = Env::new("place-utf8");
    let mut ctx = env.ctx.clone();
    let name = OsString::from_vec(vec![b'd', 0xff]);
    ctx.root = env.base.join(PathBuf::from(name));
    let (err, spawned, used) = refused(&ctx, &env, &["PC-13"]);
    assert!(err.contains("UTF-8"), "{err}");
    assert_eq!((spawned, used), (0, 0));
}

/// A refused reservation leaves no directory behind that says something may have been started.
#[test]
fn a_probe_over_the_cap_leaves_no_raw_directory() {
    let env = Env::new("place-cap");
    QuotaLedger::reserve_on_disk(&env.ledger(), "PC-1", "P", 39, 40, 1).unwrap();
    let mut ctx = env.ctx.clone();
    ctx.max_turns = 40;
    // The check before the first probe sees 39; another run takes the last turn after it.
    thread_local! {
        static LEDGER: std::cell::RefCell<PathBuf> = const { std::cell::RefCell::new(PathBuf::new()) };
    }
    LEDGER.set(env.ledger());
    ctx.clock = || {
        LEDGER.with_borrow(|path| {
            let _ = QuotaLedger::reserve_on_disk(path, "PC-9", "P", 1, 40, 2);
        });
        NOW_MS
    };
    let (err, spawned, _) = refused(&ctx, &env, &["PC-13"]);
    assert!(err.contains("40 of 40"), "{err}");
    assert_eq!(spawned, 0);
    assert!(capture::raw_dirs(&ctx.root, "PC-13").unwrap().is_empty());
}

#[test]
fn a_run_that_would_not_be_the_newest_one_is_refused_before_anything_is_reserved() {
    let env = Env::new("place-clock");
    let (outcome, ..) = select_and_run(&env.ctx, &env, &["PC-13"], vec![turn_child("s")]);
    outcome.unwrap();
    for earlier in [|| NOW_MS, || NOW_MS - 2 * 86_400_000] {
        let mut ctx = env.ctx.clone();
        ctx.clock = earlier;
        let (err, spawned, used) = refused(&ctx, &env, &["PC-13"]);
        assert!(err.contains("clock"), "{err}");
        assert_eq!((spawned, used), (0, 1), "only the first run's turn");
    }
}

/// The CLI binary of `env` (created if it is missing), as observed now.
fn binary(env: &Env) -> BinaryIdentity {
    let path = env.ctx.cli_bin.clone();
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    if !path.exists() {
        fs::write(&path, "#!/bin/sh\n").unwrap();
    }
    let (size, mtime_ms) = file_stamp(&path).unwrap();
    BinaryIdentity {
        path,
        size,
        mtime_ms,
        sha256: "aa".to_owned(),
        version: "2.1.332".to_owned(),
    }
}

/// The context with another binary, and the one with another data directory.
fn others(env: &Env) -> Vec<RunContext> {
    let identity = |sha: &str| BinaryIdentity {
        sha256: sha.to_owned(),
        ..binary(env)
    };
    let mut binary = env.ctx.clone();
    binary.binary_start = Some(identity("aa"));
    let mut data = env.ctx.clone();
    data.binary_start = Some(identity("bb"));
    data.data_dir = env.base.join("home/other-data");
    fs::create_dir_all(claude_config_dir(&data.data_dir)).unwrap();
    vec![binary, data]
}

/// A rehearsal under the context `which` of [`others`], then the real thing.
fn reads_no_run_of_another(which: usize) {
    let env = Env::new(&format!("place-other-{which}"));
    let rehearsal = others(&env).swap_remove(which);
    let mut real = env.ctx.clone();
    real.binary_start = others(&env)[1].binary_start.clone();
    real.clock = || NOW_MS + 86_400_000;
    let server = FakeServer::with_tool_call("probe_echo");
    for id in ["PC-1", "PC-6"] {
        let probe = registry().resolve(id).unwrap();
        let plan = plan::plan(id).unwrap();
        let mut spawner = FakeSpawner::new(vec![turn_child("sess-x")]);
        let none = BTreeMap::new();
        run_probe(&rehearsal, probe, plan, &mut spawner, &server, &none).unwrap();
    }
    let (outcome, spawned, _) = select_and_run(&real, &env, &["PR-16-01"], Vec::new());
    let verdict = outcome.unwrap().remove(0);
    assert!(
        verdict.summary.contains("run PC-1 first"),
        "{}",
        verdict.summary
    );
    assert_eq!(spawned, 0);
    let (err, spawned, used) = refused(&real, &env, &["PC-7"]);
    assert!(err.contains("run PC-6 first"), "{err}");
    assert_eq!((spawned, used), (0, 0));
    // The same binary and data directory find them.
    for (id, need) in [("PC-1", Need::Whole), ("PC-6", Need::Session)] {
        let found = |ctx| find_run(ctx, &BTreeMap::new(), id, need).unwrap();
        assert!(found(&rehearsal).is_some(), "{id}");
        assert!(found(&real).is_none(), "{id}");
    }
}

#[test]
fn what_a_run_came_from_is_read_back_with_it() {
    let env = Env::new("place-source");
    let ctx = others(&env).swap_remove(0);
    let (outcome, ..) = select_and_run(&ctx, &env, &["PC-13"], vec![turn_child("s")]);
    outcome.unwrap();
    let run = capture::read_run(&env.raw("PC-13")).unwrap();
    let source = run.captures[0].source.clone().unwrap();
    assert_eq!(source.cli_sha256.as_deref(), Some("aa"));
    assert_eq!(source.data_dir, env.ctx.data_dir);
}

mod slow {
    use std::io::{Read as _, Write as _};

    #[test]
    fn a_dependent_probe_reads_no_run_of_another_binary() {
        reads_no_run_of_another(0);
    }

    #[test]
    fn a_session_is_never_read_from_behind_a_symlink() {
        for link in [
            "PC-6",
            "PC-6/20251130T000000Z",
            "PC-6/20251130T000000Z/main",
        ] {
            let env = Env::new("place-read-link");
            let mut spawner = FakeSpawner::new(vec![turn_child("sess-6")]);
            let server = FakeServer::new();
            let pc6 = run_one(&env, "PC-6", &mut spawner, &server, &BTreeMap::new()).unwrap();
            assert!(pc6.raw_dir.ends_with("20251130T000000Z"));
            // The capture is a whole one; it only lies somewhere else.
            let stash = vendor(&env).join("stash");
            let raw = env.ctx.root.join(capture::RAW_ROOT).join(link);
            fs::rename(&raw, &stash).unwrap();
            symlink(&stash, &raw).unwrap();
            let mut ctx = env.ctx.clone();
            ctx.clock = || NOW_MS + 86_400_000;
            let (_, spawned, used) = refused(&ctx, &env, &["PC-7"]);
            assert_eq!((spawned, used), (0, 0), "{link}");
        }
    }

    #[test]
    fn a_dependent_probe_reads_no_run_of_another_data_directory() {
        reads_no_run_of_another(1);
    }

    use super::*;
    use crate::probes::server::{ServerConfig, start};

    /// A CLI that sends one request to the probe server.
    struct Sends(FakeSpawner, u16);

    impl Spawner for Sends {
        fn spawn(&mut self, spec: &SpawnSpec) -> anyhow::Result<Box<dyn ChildSession>> {
            let mut stream = std::net::TcpStream::connect(("127.0.0.1", self.1)).unwrap();
            let request = "POST /mcp HTTP/1.1\r\nHost: 127.0.0.1\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";
            stream.write_all(request.as_bytes()).unwrap();
            let mut answer = Vec::new();
            stream.read_to_end(&mut answer).unwrap();
            self.0.spawn(spec)
        }
    }

    /// With a real server whose log can be written, and with one whose log cannot.
    fn run_with_log(broken: bool) -> (anyhow::Result<usize>, usize, Vec<String>, Env) {
        let env = Env::new(&format!("place-log-{broken}"));
        let dir = env.base.join("server");
        fs::create_dir(&dir).unwrap();
        let handle = start(ServerConfig {
            port: 0,
            token: ProbeToken::generate().unwrap(),
            allowed_origins: Vec::new(),
            log_path: dir.join("server.jsonl"),
            effect_path: dir.join("server.effects"),
            controls: ServerControls::default(),
        })
        .unwrap();
        if broken {
            handle.break_log_for_test();
        }
        let server = HandlePort::new(handle);
        let mut spawner = Sends(
            FakeSpawner::new(vec![turn_child("s"), turn_child("s")]),
            server.port(),
        );
        let probes: Vec<&Probe> = ["PC-13", "PC-9"]
            .map(|id| registry().resolve(id).unwrap())
            .to_vec();
        let outcome = run_selection(&env.ctx, &probes, &mut spawner, &server, &env.ledger());
        let _ = server.shutdown();
        let incomplete = capture::read_run(&env.raw("PC-13"))
            .unwrap()
            .captures
            .remove(0)
            .incomplete;
        let spawned = spawner.0.snapshot().spawned.len();
        (outcome.map(|all| all.len()), spawned, incomplete, env)
    }

    #[test]
    fn a_log_line_that_is_lost_ends_the_run_and_is_named_in_the_capture() {
        let (outcome, spawned, incomplete, _) = run_with_log(false);
        assert_eq!((outcome.unwrap(), spawned), (2, 2));
        assert!(incomplete.is_empty(), "{incomplete:?}");
        let (outcome, spawned, incomplete, env) = run_with_log(true);
        let err = format!("{:#}", outcome.unwrap_err());
        assert!(err.contains("lost a request-log line"), "{err}");
        assert_eq!(spawned, 1, "the next turn was not started");
        assert!(
            incomplete[0].contains("lost a request-log line"),
            "{incomplete:?}"
        );
        assert!(!env.raw("PC-13").join(capture::files::VERDICT).exists());
        assert_eq!(QuotaLedger::load(&env.ledger()).unwrap().used("P"), 1);
    }

    /// A session whose `signal` takes a while, as `/bin/kill` does on a busy machine.
    struct SlowSignal(Box<dyn ChildSession>);

    const PAUSE: Duration = Duration::from_millis(50);

    impl ChildSession for SlowSignal {
        fn pid(&self) -> u32 {
            self.0.pid()
        }
        fn write_stdin(&mut self, line: &str) -> anyhow::Result<()> {
            self.0.write_stdin(line)
        }
        fn close_stdin(&mut self) -> anyhow::Result<()> {
            self.0.close_stdin()
        }
        fn read_stdout(&mut self, timeout: Duration) -> anyhow::Result<StdoutRead> {
            self.0.read_stdout(timeout)
        }
        fn take_stderr(&mut self) -> String {
            self.0.take_stderr()
        }
        fn finish_stderr(&mut self, wait: Duration) -> (String, bool) {
            self.0.finish_stderr(wait)
        }
        fn signal(&mut self, signal: Signal) -> anyhow::Result<()> {
            std::thread::sleep(PAUSE);
            self.0.signal(signal)
        }
        fn wait(&mut self, timeout: Duration) -> anyhow::Result<Option<ExitInfo>> {
            self.0.wait(timeout)
        }
        fn kill_group(&mut self) -> anyhow::Result<bool> {
            self.0.kill_group()
        }
    }

    /// An answer that the signal caused must not look older than the signal, so the time is taken before it.
    #[test]
    fn a_signal_is_recorded_with_the_time_before_it_was_sent() {
        let child = FakeChild {
            stdout: vec![
                init_line("s", "/x", true),
                TOOL_USE.to_owned(),
                super::super::flow_tests::result_line_json("s"),
            ],
            wait_for_signal_before: Some(2),
            exit: exit(130),
            ..FakeChild::default()
        };
        let mut spawner = FakeSpawner::new(vec![child]);
        let child = spawner
            .spawn(&SpawnSpec {
                program: PathBuf::from("/fake"),
                args: Vec::new(),
                env: BTreeMap::new(),
                cwd: PathBuf::from("/"),
            })
            .unwrap();
        let mut driver = Driver::new(
            Box::new(SlowSignal(child)),
            Vec::new(),
            0,
            Interrupt::default(),
        );
        driver.await_init().unwrap();
        driver.send(Signal::Int).unwrap();
        driver.signal_outcome(Signal::Int).unwrap();
        let result_ms = driver.timings.result_ms.unwrap();
        assert!(
            result_ms >= driver.signals[0].at_ms + millis(PAUSE),
            "result {result_ms}, signal {:?}",
            driver.signals
        );
    }

    /// The server of a run during which the CLI updates itself: while the log of its first variant is read.
    struct Updating<'a> {
        inner: FakeServer,
        cli: &'a Path,
    }

    impl ProbeServerPort for Updating<'_> {
        fn port(&self) -> u16 {
            self.inner.port()
        }
        fn token(&self) -> &ProbeToken {
            self.inner.token()
        }
        fn log_mark(&self) -> anyhow::Result<u64> {
            self.inner.log_mark()
        }
        fn log_since(&self, from: u64) -> anyhow::Result<Vec<LogEntry>> {
            fs::write(self.cli, "#!/bin/sh\n# another version\n").unwrap();
            self.inner.log_since(from)
        }
        fn set_controls(&self, controls: ServerControls) -> anyhow::Result<()> {
            self.inner.set_controls(controls)
        }
    }

    fn version_child() -> FakeChild {
        FakeChild {
            stdout: vec!["2.1.400 (Claude Code)".to_owned()],
            exit: exit(0),
            ..FakeChild::default()
        }
    }

    /// The verdict that P-CL-12 wrote, if it ran.
    fn p_cl_12(env: &Env) -> Option<String> {
        let dir = capture::latest_raw_dir(&env.ctx.root, "P-CL-12").unwrap()?;
        Some(fs::read_to_string(dir.join(capture::files::VERDICT)).unwrap())
    }

    /// A CLI that updated itself before a probe: nothing is reserved, deleted or started for it, and P-CL-12, which
    /// is there to see that, still runs.
    #[test]
    fn a_binary_that_changed_ends_the_run_before_the_next_turn() {
        for ids in [["PC-13", "P-CL-12"], ["PC-11", "P-CL-12"]] {
            let env = Env::new(&format!("place-binary-before-{}", ids[0]));
            let mut ctx = env.ctx.clone();
            ctx.binary_start = Some(binary(&env));
            fs::write(&ctx.cli_bin, "#!/bin/sh\n# another version\n").unwrap();
            let (outcome, spawned, used) = select_and_run(&ctx, &env, &ids, vec![version_child()]);
            let err = format!("{:#}", outcome.unwrap_err());
            assert!(err.contains("changed during the run"), "{err}");
            assert_eq!((spawned, used), (1, 0), "only P-CL-12's --version");
            assert!(capture::raw_dirs(&ctx.root, ids[0]).unwrap().is_empty());
            let verdict = p_cl_12(&env).unwrap();
            assert!(
                verdict.contains("the binary changed during the run"),
                "{verdict}"
            );
        }
    }

    /// P-CL-12 alone, after the CLI updated itself: it ran, so the run says what it found and nothing was left out.
    #[test]
    fn the_observation_of_the_binary_is_not_stopped_by_what_it_observes() {
        let env = Env::new("place-binary-alone");
        let mut ctx = env.ctx.clone();
        ctx.binary_start = Some(binary(&env));
        fs::write(&ctx.cli_bin, "#!/bin/sh\n# another version\n").unwrap();
        let (outcome, ..) = select_and_run(&ctx, &env, &["P-CL-12"], vec![version_child()]);
        let verdicts = outcome.unwrap();
        assert_eq!(verdicts.len(), 1);
        assert!(
            verdicts[0]
                .summary
                .contains("the binary changed during the run")
        );
    }

    /// The same when the CLI updates itself during a turn: the turn's capture is kept and says that it is not whole.
    #[test]
    fn a_binary_that_changes_during_a_turn_marks_its_capture() {
        let env = Env::new("place-binary-during");
        let mut ctx = env.ctx.clone();
        ctx.binary_start = Some(binary(&env));
        let server = Updating {
            inner: FakeServer::with_tool_call("probe_echo"),
            cli: &env.ctx.cli_bin,
        };
        let probes: Vec<&Probe> = ["PC-14", "PC-13", "P-CL-12"]
            .iter()
            .map(|i| registry().resolve(i).unwrap())
            .collect();
        let mut spawner = FakeSpawner::new(vec![turn_child("s"), version_child()]);
        let err = run_selection(&ctx, &probes, &mut spawner, &server, &env.ledger()).unwrap_err();
        assert!(
            format!("{err:#}").contains("changed during the run"),
            "{err:#}"
        );
        let dirs = capture::raw_dirs(&ctx.root, "PC-13").unwrap();
        let first = capture::raw_dirs(&ctx.root, "PC-14").unwrap();
        let run = capture::read_run(dirs.first().or(first.first()).unwrap()).unwrap();
        assert!(!run.captures[0].incomplete.is_empty());
        assert!(
            dirs.is_empty() || first.is_empty(),
            "only the first probe ran"
        );
        assert!(
            p_cl_12(&env)
                .unwrap()
                .contains("the binary changed during the run")
        );
    }

    thread_local! {
        /// The CLI that [`updating_clock`] replaces, and at which of its calls.
        static UPDATE: std::cell::RefCell<(PathBuf, u32)> = const { std::cell::RefCell::new((PathBuf::new(), 0)) };
    }

    /// A clock at whose `n`-th call the CLI updates itself.
    fn updating_clock() -> i64 {
        UPDATE.with_borrow_mut(|(cli, calls)| {
            *calls = calls.wrapping_sub(1);
            if *calls == 0 {
                fs::write(cli, "#!/bin/sh\n# another version\n").unwrap();
            }
        });
        NOW_MS
    }

    /// Whenever the CLI updates itself around a command of its own (PC-11), no capture of it looks whole.
    #[test]
    fn a_command_of_a_binary_that_changed_is_no_whole_capture() {
        let mut seen = (0, 0);
        // Before the turn is reserved, when it is, and when the command starts. Later it has ended.
        for at in 1..=3 {
            let env = Env::new(&format!("place-binary-command-{at}"));
            let mut ctx = env.ctx.clone();
            ctx.binary_start = Some(binary(&env));
            ctx.clock = updating_clock;
            UPDATE.set((env.ctx.cli_bin.clone(), at));
            let (outcome, ..) = select_and_run(&ctx, &env, &["PC-11"], vec![version_child()]);
            assert!(binary_changed(&ctx).is_some(), "call {at}");
            let err = outcome.err().map(|err| format!("{err:#}"));
            for dir in capture::raw_dirs(&ctx.root, "PC-11").unwrap() {
                for capture in capture::read_run(&dir).map_or(Vec::new(), |run| run.captures) {
                    assert!(!capture.incomplete.is_empty(), "call {at}");
                    seen.0 += 1;
                }
            }
            assert!(err.unwrap().contains("changed during the run"), "call {at}");
            seen.1 += 1;
        }
        assert_eq!(seen, (1, 3));
    }

    /// PC-7 compares the totals of PC-6's turn with those of its own, so nothing may have been added to that session.
    #[test]
    fn a_session_that_was_resumed_before_is_not_pc_7s() {
        let server = FakeServer::with_tool_call("probe_echo");
        let resumed = |env: &Env, ids: &[&str], n: usize| {
            let children = (0..n).map(|_| turn_child("sess-6")).collect();
            let mut ctx = env.ctx.clone();
            ctx.clock = || NOW_MS + 86_400_000;
            let probes: Vec<&Probe> = ids.iter().map(|i| registry().resolve(i).unwrap()).collect();
            let mut spawner = FakeSpawner::new(children);
            let out = run_selection(&ctx, &probes, &mut spawner, &server, &env.ledger());
            out.map(|_| spawner.snapshot().spawned.len())
        };
        for between in ["P-CL-10", "PC-7"] {
            let env = Env::new(&format!("place-resumed-{between}"));
            run_one(
                &env,
                "PC-6",
                &mut FakeSpawner::new(vec![turn_child("sess-6")]),
                &server,
                &BTreeMap::new(),
            )
            .unwrap();
            assert_eq!(resumed(&env, &[between], 1).unwrap(), 1, "{between}");
            let used = QuotaLedger::load(&env.ledger()).unwrap().used("P");
            let mut later = env.ctx.clone();
            later.clock = || NOW_MS + 2 * 86_400_000;
            let (err, spawned, after) = refused(&later, &env, &["PC-7"]);
            assert!(err.contains("run PC-6 again"), "{between}: {err}");
            assert_eq!((spawned, after), (0, used), "{between}");
        }
        // The clock was set back between the runs: what a run says it did counts, whatever its label.
        let env = Env::new("place-resumed-clock");
        run_one(
            &env,
            "PC-6",
            &mut FakeSpawner::new(vec![turn_child("sess-6")]),
            &server,
            &BTreeMap::new(),
        )
        .unwrap();
        let mut back = env.ctx.clone();
        back.clock = || NOW_MS - 60_000;
        let cl_10 = [registry().resolve("P-CL-10").unwrap()];
        let mut spawner = FakeSpawner::new(vec![turn_child("sess-6")]);
        run_selection(&back, &cl_10, &mut spawner, &server, &env.ledger()).unwrap();
        let mut later = env.ctx.clone();
        later.clock = || NOW_MS + 86_400_000;
        let (err, spawned, _) = refused(&later, &env, &["PC-7"]);
        assert!(err.contains("run PC-6 again"), "{err}");
        assert_eq!(spawned, 0);
        // A resuming run of which nobody knows whether it added a turn is taken for one that did.
        for lost in ["empty", "unreadable", "kept elsewhere"] {
            let env = Env::new(&format!("place-resumed-{}", lost.replace(' ', "-")));
            run_one(
                &env,
                "PC-6",
                &mut FakeSpawner::new(vec![turn_child("sess-6")]),
                &server,
                &BTreeMap::new(),
            )
            .unwrap();
            let label = timestamp_label(NOW_MS + 86_400_000);
            let raw = env
                .ctx
                .root
                .join(capture::RAW_ROOT)
                .join("P-CL-10")
                .join(&label);
            match lost {
                "empty" => fs::create_dir_all(&raw).unwrap(),
                "unreadable" => {
                    fs::create_dir_all(raw.join("main")).unwrap();
                    fs::write(raw.join("main/exit.toml"), "not toml").unwrap();
                }
                _ => {
                    let dir = format!("run/probe-P-CL-10-{label}/capture/main");
                    fs::create_dir_all(env.ctx.data_dir.join(dir)).unwrap();
                }
            }
            let mut later = env.ctx.clone();
            later.clock = || NOW_MS + 2 * 86_400_000;
            let used = QuotaLedger::load(&env.ledger()).unwrap().used("P");
            let (err, spawned, after) = refused(&later, &env, &["PC-7"]);
            assert!(err.contains("run PC-6 again"), "{lost}: {err}");
            assert_eq!((spawned, after), (0, used), "{lost}");
        }
        // A resuming run that never wrote its prompt added none, and one before PC-6's run was of another session.
        let env = Env::new("place-resumed-unprompted");
        let failed = FakeChild {
            exit: exit(1),
            ..FakeChild::default()
        };
        run_one(
            &env,
            "PC-6",
            &mut FakeSpawner::new(vec![turn_child("sess-6")]),
            &server,
            &BTreeMap::new(),
        )
        .unwrap();
        let older = timestamp_label(NOW_MS - 86_400_000);
        let raw = env.ctx.root.join(capture::RAW_ROOT);
        fs::create_dir_all(raw.join("P-CL-10").join(older)).unwrap();
        let mut spawner = FakeSpawner::new(vec![failed]);
        let mut ctx = env.ctx.clone();
        ctx.clock = || NOW_MS + 86_400_000;
        let pc_7 = [registry().resolve("PC-7").unwrap()];
        run_selection(&ctx, &pc_7, &mut spawner, &server, &env.ledger()).unwrap();
        ctx.clock = || NOW_MS + 2 * 86_400_000;
        let mut spawner = FakeSpawner::new(vec![turn_child("sess-6")]);
        run_selection(&ctx, &pc_7, &mut spawner, &server, &env.ledger()).unwrap();
        assert_eq!(spawner.snapshot().spawned.len(), 1);
        // P-CL-10 does not compare totals, so an earlier resume does not matter to it.
        let env = Env::new("place-resumed-cl10");
        run_one(
            &env,
            "PC-6",
            &mut FakeSpawner::new(vec![turn_child("sess-6")]),
            &server,
            &BTreeMap::new(),
        )
        .unwrap();
        assert_eq!(resumed(&env, &["PC-7", "P-CL-10"], 2).unwrap(), 2);
    }
}
