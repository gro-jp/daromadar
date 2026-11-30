//! A paid turn's capture reaches the disk whatever else goes wrong, and nothing unscrubbed does.

use std::fs;
use std::os::unix::fs::PermissionsExt as _;

use super::flow_tests::{
    Env, FakeServer, TOOL_USE, exit, init_line, registry, run_one, turn_child,
};
use super::spawn::fake::{FakeChild, FakeSpawner};
use super::*;

/// Does something to the file system at the moment the CLI starts.
struct Meddler<F: FnMut(&SpawnSpec)> {
    inner: FakeSpawner,
    meddle: F,
}

impl<F: FnMut(&SpawnSpec)> Spawner for Meddler<F> {
    fn spawn(&mut self, spec: &SpawnSpec) -> anyhow::Result<Box<dyn ChildSession>> {
        (self.meddle)(spec);
        self.inner.spawn(spec)
    }
}

/// Runs `probe`, calling `meddle` at each spawn.
fn run_meddling(
    env: &Env,
    probe: &str,
    server: &FakeServer,
    children: Vec<FakeChild>,
    meddle: impl FnMut(&SpawnSpec),
) -> (anyhow::Result<ProbeRun>, usize) {
    let mut spawner = Meddler {
        inner: FakeSpawner::new(children),
        meddle,
    };
    let probe = registry().resolve(probe).unwrap();
    let plan = plan::plan(&probe.id).unwrap();
    let outcome = run_probe(
        &env.ctx,
        probe,
        plan,
        &mut spawner,
        server,
        &BTreeMap::new(),
    );
    (outcome, spawner.inner.snapshot().spawned.len())
}

/// A turn that says something on every stream.
fn talking_child(server: &FakeServer) -> FakeChild {
    FakeChild {
        stderr: format!("warn {}\n", server.token.expose()),
        ..turn_child("s")
    }
}

/// In the place of the token file there is something that `remove_file` cannot remove.
fn block_the_token_file(spec: &SpawnSpec) {
    let path = spec.cwd.join("mcp.json");
    if path.is_file() {
        fs::remove_file(&path).unwrap();
    }
    fs::create_dir(&path).unwrap();
    fs::write(path.join("x"), "").unwrap();
}

/// The capture of [`talking_child`] is on disk, whole and scrubbed. Returns its `exit.toml`.
fn assert_kept(env: &Env, probe: &str, server: &FakeServer) -> String {
    let main = env.raw(probe).join("main");
    let read = |name: &str| {
        fs::read_to_string(main.join(name)).unwrap_or_else(|err| panic!("{name}: {err}"))
    };
    let stdout = read("stdout.jsonl");
    assert_eq!(stdout.lines().count(), 3, "{stdout}");
    assert!(stdout.contains(r#""type":"result""#), "{stdout}");
    assert_eq!(read("stderr.log"), "warn REDACTED\n");
    assert_eq!(read("stdin.jsonl").lines().count(), 1);
    let exit_toml = read("exit.toml");
    assert!(exit_toml.contains("code = 0"), "{exit_toml}");
    assert!(!Env::all_text(&env.raw(probe)).contains(server.token.expose()));
    exit_toml
}

/// Runs PC-13 with a server that fails after the turn, saying `what`.
fn keeps_the_turn(name: &str, server: &FakeServer, what: &str) {
    let env = Env::new(name);
    let children = vec![talking_child(server)];
    let (outcome, _) = run_meddling(&env, "PC-13", server, children, |_| {});
    let exit_toml = assert_kept(&env, "PC-13", server);
    let err = format!("{:#}", outcome.unwrap_err());
    assert!(err.contains(what), "the run fails with it: {err}");
    assert!(err.contains("PC-13"), "{err}");
    // What is missing from the capture is in it, so that no other probe takes it for the whole.
    assert!(exit_toml.contains(what), "{exit_toml}");
    assert!(exit_toml.contains("incomplete = ["), "{exit_toml}");
    assert!(!Env::all_text(&env.ctx.data_dir).contains("dmcp_"));
}

#[test]
fn a_turn_is_kept_when_the_server_log_cannot_be_read() {
    let mut server = FakeServer::new();
    server.log_unreadable = true;
    keeps_the_turn("keep-log", &server, "the log cannot be read");
}

#[test]
fn a_turn_is_kept_when_the_server_is_gone() {
    let mut server = FakeServer::new();
    server.reset_fails = true;
    keeps_the_turn("keep-reset", &server, "fake server: gone");
}

#[test]
fn a_turn_is_kept_when_its_token_file_cannot_be_removed() {
    let env = Env::new("keep-token");
    let server = FakeServer::new();
    let children = vec![talking_child(&server)];
    let (outcome, _) = run_meddling(&env, "PC-13", &server, children, block_the_token_file);
    let exit_toml = assert_kept(&env, "PC-13", &server);
    let err = format!("{:#}", outcome.unwrap_err());
    assert!(
        err.contains("token-bearing file") && err.contains("mcp.json"),
        "{err}"
    );
    assert!(exit_toml.contains("token-bearing file"), "{exit_toml}");
    // Nothing is missing from the capture itself.
    assert!(!exit_toml.contains("incomplete"), "{exit_toml}");
}

#[test]
fn a_token_file_that_stays_ends_the_run_and_removes_the_canaries() {
    let env = Env::new("keep-token-stops");
    let server = FakeServer::with_tool_call("probe_echo");
    let (pc1, pc13) = (
        registry().resolve("PC-1").unwrap(),
        registry().resolve("PC-13").unwrap(),
    );
    let mut spawner = Meddler {
        inner: FakeSpawner::new(vec![talking_child(&server), talking_child(&server)]),
        meddle: block_the_token_file,
    };
    let outcome = run_selection(&env.ctx, &[pc1, pc13], &mut spawner, &server, &env.ledger());
    assert_kept(&env, "PC-1", &server);
    let err = format!("{:#}", outcome.unwrap_err());
    assert!(err.contains("token-bearing file"), "{err}");
    assert_eq!(
        spawner.inner.snapshot().spawned.len(),
        1,
        "PC-13 was not started"
    );
    let profile = claude_config_dir(&env.ctx.data_dir);
    assert_eq!(fs::read_dir(profile).unwrap().count(), 0, "the canaries");
}

#[test]
fn a_token_file_that_stays_after_a_failed_spawn_is_reported_too() {
    let env = Env::new("keep-token-spawn");
    let failing = FakeChild {
        fail_spawn: true,
        ..FakeChild::default()
    };
    let server = FakeServer::new();
    let (outcome, _) = run_meddling(&env, "PC-13", &server, vec![failing], block_the_token_file);
    let err = format!("{:#}", outcome.unwrap_err());
    assert!(err.contains("cannot be started"), "{err}");
    assert!(
        err.contains("token-bearing file") && err.contains("mcp.json"),
        "{err}"
    );
}

#[test]
fn an_interrupted_turn_with_a_failing_clean_up_says_both() {
    let env = Env::new("keep-interrupt");
    let server = FakeServer::new();
    let interrupt = env.ctx.interrupt.clone();
    let (outcome, _) = run_meddling(
        &env,
        "PC-13",
        &server,
        vec![talking_child(&server)],
        |spec| {
            block_the_token_file(spec);
            interrupt.request();
        },
    );
    let err = outcome.unwrap_err();
    assert!(is_interrupted(&err), "exit 130: {err:#}");
    assert!(format!("{err:#}").contains("token-bearing file"), "{err:#}");
    let exit_toml = fs::read_to_string(env.raw("PC-13").join("main/exit.toml")).unwrap();
    assert!(exit_toml.contains("interrupted"), "{exit_toml}");
}

#[test]
fn a_turn_is_kept_when_the_raw_directory_was_deleted_meanwhile() {
    // `cargo clean` in another terminal.
    let env = Env::new("keep-clean");
    let server = FakeServer::new();
    let target = env.ctx.root.join("target");
    let children = vec![talking_child(&server)];
    let (outcome, _) = run_meddling(&env, "PC-13", &server, children, |_| {
        fs::remove_dir_all(&target).unwrap();
    });
    assert_kept(&env, "PC-13", &server);
    let run = outcome.unwrap();
    assert_eq!(capture::read_run(&run.raw_dir).unwrap(), run);
}

/// Runs PC-13 whose raw directory takes nothing any more once the CLI has started; `how` does that to the variant's
/// directory. Returns the error, and the directory the capture was kept in.
fn no_place_in_the_raw_directory(name: &str, how: impl Fn(&Path)) -> (Env, String, Vec<PathBuf>) {
    let env = Env::new(name);
    let server = FakeServer::new();
    let main = env.raw("PC-13").join("main");
    let children = vec![talking_child(&server)];
    let (outcome, _) = run_meddling(&env, "PC-13", &server, children, |_| how(&main));
    let _ = fs::set_permissions(&main, fs::Permissions::from_mode(0o700));
    let err = format!("{:#}", outcome.unwrap_err());
    let kept = walkdir::WalkDir::new(&env.ctx.data_dir)
        .into_iter()
        .flatten()
        .filter(|e| e.file_name() == "stdout.jsonl")
        .map(|e| e.path().parent().unwrap().to_path_buf())
        .collect();
    (env, err, kept)
}

fn assert_kept_elsewhere((env, err, kept): (Env, String, Vec<PathBuf>)) {
    assert_eq!(kept.len(), 1, "{err}");
    let read = |name: &str| fs::read_to_string(kept[0].join(name)).unwrap();
    assert_eq!(read("stdout.jsonl").lines().count(), 3);
    assert!(read("stdout.jsonl").contains(r#""type":"result""#));
    assert_eq!(read("stderr.log"), "warn REDACTED\n");
    assert!(
        read("exit.toml").contains("code = 0"),
        "{}",
        read("exit.toml")
    );
    assert!(
        err.contains(kept[0].to_str().unwrap()),
        "it names the place: {err}"
    );
    let token = FakeServer::new().token.expose().to_owned();
    assert!(!Env::all_text(&env.ctx.data_dir).contains(&token));
    for entry in walkdir::WalkDir::new(kept[0].parent().unwrap())
        .into_iter()
        .flatten()
    {
        let mode = entry.metadata().unwrap().permissions().mode() & 0o077;
        assert_eq!(mode, 0, "{}", entry.path().display());
    }
}

#[test]
fn a_turn_whose_raw_directory_became_read_only_is_kept_next_to_its_turn_directory() {
    assert_kept_elsewhere(no_place_in_the_raw_directory("keep-readonly", |main| {
        fs::set_permissions(main, fs::Permissions::from_mode(0o500)).unwrap();
    }));
}

/// Runs PC-13 with something in the place of a file without which there is no capture.
fn is_kept_although_blocked(file: &str) {
    let name = format!("keep-blocked-{file}");
    assert_kept_elsewhere(no_place_in_the_raw_directory(&name, |main| {
        fs::write(main.join(file), "in the way").unwrap();
    }));
}

#[test]
fn a_turn_whose_stdout_file_is_blocked_is_kept_next_to_its_turn_directory() {
    is_kept_although_blocked("stdout.jsonl");
}

#[test]
fn a_turn_whose_stderr_file_is_blocked_is_kept_next_to_its_turn_directory() {
    is_kept_although_blocked("stderr.log");
}

#[test]
fn a_turn_whose_exit_file_is_blocked_is_kept_next_to_its_turn_directory() {
    is_kept_although_blocked("exit.toml");
}

/// Runs PC-13 with a file in the place of `blocked` in the variant's raw directory.
fn one_file_is_in_the_way(blocked: &str) {
    let env = Env::new(&format!("keep-file-{blocked}"));
    let server = FakeServer::new();
    let main = env.raw("PC-13").join("main");
    let children = vec![talking_child(&server)];
    let (outcome, _) = run_meddling(&env, "PC-13", &server, children, |_| {
        fs::create_dir_all(&main).unwrap();
        fs::write(main.join(blocked), "in the way").unwrap();
    });
    let exit_toml = assert_kept(&env, "PC-13", &server);
    let err = format!("{:#}", outcome.unwrap_err());
    assert!(err.contains(blocked), "{blocked}: {err}");
    assert!(
        exit_toml.contains("incomplete = ["),
        "{blocked}: {exit_toml}"
    );
}

#[test]
fn a_log_slice_that_cannot_be_written_does_not_take_the_others_with_it() {
    one_file_is_in_the_way("server.jsonl");
}

#[test]
fn a_meta_file_that_cannot_be_written_does_not_take_the_others_with_it() {
    one_file_is_in_the_way("meta.toml");
}

#[test]
fn file_copies_that_cannot_be_written_do_not_take_the_others_with_them() {
    one_file_is_in_the_way("turn-files");
}

#[test]
fn a_witness_directory_that_is_gone_is_not_a_hook_that_did_not_run() {
    let env = Env::new("keep-witness");
    let server = FakeServer::with_tool_call("probe_echo");
    let witness = env.raw("PC-4").join(capture::files::WITNESS);
    let children = vec![talking_child(&server)];
    let (outcome, _) = run_meddling(&env, "PC-4", &server, children, |_| {
        fs::remove_dir(&witness).unwrap();
    });
    let exit_toml = assert_kept(&env, "PC-4", &server);
    assert!(exit_toml.contains("incomplete = ["), "{exit_toml}");
    let err = format!("{:#}", outcome.unwrap_err());
    assert!(err.contains(capture::files::WITNESS), "{err}");
}

#[test]
fn a_canary_that_cannot_be_removed_fails_the_run_after_its_turn_is_kept() {
    let env = Env::new("keep-canary");
    let server = FakeServer::with_tool_call("probe_echo");
    let canary = claude_config_dir(&env.ctx.data_dir).join("CLAUDE.md");
    let children = vec![talking_child(&server)];
    let (outcome, _) = run_meddling(&env, "PC-4", &server, children, |_| {
        fs::remove_file(&canary).unwrap();
        fs::create_dir(&canary).unwrap();
    });
    assert_kept(&env, "PC-4", &server);
    let err = format!("{:#}", outcome.unwrap_err());
    assert!(
        err.contains("canary: could not remove") && err.contains("CLAUDE.md"),
        "{err}"
    );
}

#[test]
fn the_signal_probe_keeps_its_turn_when_the_log_cannot_be_read() {
    // PC-10 reads the log while the turn runs, so the driver itself fails.
    let env = Env::new("keep-pc10");
    let mut server = FakeServer::new();
    server.log_unreadable = true;
    let child = FakeChild {
        stdout: vec![init_line("s", "/x", true), TOOL_USE.to_owned()],
        wait_for_stdin_before: Some(1),
        exit: exit(0),
        ..FakeChild::default()
    };
    let (outcome, spawned) =
        run_meddling(&env, "PC-10", &server, vec![child.clone(), child], |_| {});
    assert!(outcome.is_err());
    assert_eq!(spawned, 1, "the second turn was not started");
    let exit_toml = fs::read_to_string(env.raw("PC-10").join("sigint/exit.toml")).unwrap();
    assert!(exit_toml.contains("prompt_written_ms"), "{exit_toml}");
    let stdout = fs::read_to_string(env.raw("PC-10").join("sigint/stdout.jsonl")).unwrap();
    assert!(stdout.contains(r#""subtype":"init""#), "{stdout}");
}

#[test]
fn pc_7_keeps_its_turn_when_the_joined_stream_cannot_be_written() {
    let env = Env::new("keep-joined");
    let server = FakeServer::new();
    let mut spawner = FakeSpawner::new(vec![turn_child("sess-6")]);
    let pc6 = run_one(&env, "PC-6", &mut spawner, &server, &BTreeMap::new()).unwrap();
    let earlier = BTreeMap::from([("PC-6".to_owned(), pc6)]);
    let joined = env.raw("PC-7").join("claude_resume_cumulative_usage.jsonl");
    let mut spawner = Meddler {
        inner: FakeSpawner::new(vec![talking_child(&server)]),
        meddle: |_: &SpawnSpec| fs::write(&joined, "in the way").unwrap(),
    };
    let probe = registry().resolve("PC-7").unwrap();
    let plan = plan::plan("PC-7").unwrap();
    let outcome = run_probe(&env.ctx, probe, plan, &mut spawner, &server, &earlier);
    assert_kept(&env, "PC-7", &server);
    let err = format!("{:#}", outcome.unwrap_err());
    assert!(err.contains("claude_resume_cumulative_usage"), "{err}");
}

#[test]
fn what_could_not_be_written_afterwards_is_refused_before_the_spawn() {
    use std::os::unix::ffi::OsStringExt as _;
    let env = Env::new("keep-names");
    let pc13 = registry().resolve("PC-13").unwrap();
    let mut spawner = FakeSpawner::new(vec![turn_child("s"), turn_child("s")]);
    let server = FakeServer::new();
    // `exit.toml` and `canaries.toml` hold paths, and TOML is UTF-8.
    let mut ctx = env.ctx.clone();
    ctx.data_dir = env
        .base
        .join(PathBuf::from(OsString::from_vec(vec![b'd', 0xff])));
    let plan = *plan::plan("PC-13").unwrap();
    let outcome = run_probe(&ctx, pc13, &plan, &mut spawner, &server, &BTreeMap::new());
    let err = format!("{:#}", outcome.unwrap_err());
    assert!(err.contains("UTF-8"), "{err}");
    // A variant name that is no directory name.
    let variants: &'static [Variant] = Box::leak(Box::new([Variant {
        name: "../main",
        ..plan.variants[0]
    }]));
    let bad = ProbePlan { variants, ..plan };
    let outcome = run_probe(
        &env.ctx,
        pc13,
        &bad,
        &mut spawner,
        &server,
        &BTreeMap::new(),
    );
    assert!(outcome.is_err());
    assert!(spawner.snapshot().spawned.is_empty(), "nothing was spawned");
}

#[test]
fn a_turn_without_a_place_for_its_capture_is_not_started() {
    // While PC-10's first turn runs, something takes the place of the second one's directory.
    let env = Env::new("keep-place");
    let server = FakeServer::new();
    let place = env.raw("PC-10").join("sigterm");
    let children = vec![talking_child(&server), talking_child(&server)];
    let (outcome, spawned) = run_meddling(&env, "PC-10", &server, children, |_| {
        fs::write(&place, "in the way").unwrap();
    });
    let err = format!("{:#}", outcome.unwrap_err());
    assert!(err.contains("sigterm"), "{err}");
    assert_eq!(spawned, 1, "the second turn would have been paid for");
    let first = env.raw("PC-10").join("sigint/stdout.jsonl");
    assert_eq!(fs::read_to_string(first).unwrap().lines().count(), 3);
}

#[test]
fn no_fixture_is_joined_from_a_turn_that_was_cut_short() {
    let env = Env::new("keep-no-join");
    let mut server = FakeServer::new();
    let mut spawner = FakeSpawner::new(vec![turn_child("sess-6")]);
    let pc6 = run_one(&env, "PC-6", &mut spawner, &server, &BTreeMap::new()).unwrap();
    let earlier = BTreeMap::from([("PC-6".to_owned(), pc6)]);
    server.log_unreadable = true;
    let mut spawner = FakeSpawner::new(vec![talking_child(&server)]);
    assert!(run_one(&env, "PC-7", &mut spawner, &server, &earlier).is_err());
    assert_kept(&env, "PC-7", &server);
    let joined = env.raw("PC-7").join("claude_resume_cumulative_usage.jsonl");
    assert!(!joined.exists());
}

#[test]
fn a_token_file_that_could_not_be_removed_is_tried_again() {
    let env = Env::new("keep-token-again");
    let path = env.base.join("mcp.json");
    fs::create_dir_all(path.join("x")).unwrap();
    let mut files = TokenFiles(vec![path.clone()]);
    let err = files.finish().unwrap_err().to_string();
    assert!(err.contains("mcp.json"), "{err}");
    fs::remove_dir_all(&path).unwrap();
    fs::write(&path, "token").unwrap();
    drop(files);
    assert!(!path.exists());
}

#[test]
fn a_log_entry_that_cannot_be_scrubbed_is_left_out() {
    let server = FakeServer::with_tool_call("probe_echo");
    let mut log = server.log.borrow().clone();
    log.push(LogEntry {
        seq: 1,
        path: Some("/dir/x".to_owned()),
        ..log[0].clone()
    });
    // A secret whose replacement breaks the first entry's JSON and not the second one's.
    let secrets = vec!["\"path\":\"/mcp".to_owned()];
    let mut lost = Vec::new();
    let kept = scrub_log(log.clone(), &secrets, &mut lost);
    assert_eq!(kept, log[1..]);
    assert_eq!(lost.len(), 1, "{lost:?}");
    assert!(lost[0].contains("entry 0"), "{lost:?}");
    assert!(!lost[0].contains("/mcp"), "nothing of the entry: {lost:?}");
}

#[test]
fn a_token_in_a_note_is_scrubbed() {
    let env = Env::new("keep-note");
    let server = FakeServer::new();
    let token = server.token.expose().to_owned();
    let child = FakeChild {
        read_error_text: Some(format!("line with {token}")),
        read_error_before: Some(1),
        ..turn_child("s")
    };
    let mut spawner = FakeSpawner::new(vec![child]);
    let run = run_one(&env, "PC-13", &mut spawner, &server, &BTreeMap::new()).unwrap();
    assert!(run.captures[0].incomplete[0].contains("line with REDACTED"));
    assert!(!Env::all_text(&run.raw_dir).contains(&token));
}
