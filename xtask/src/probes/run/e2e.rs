//! `probes run` end to end: [`run_in`] with the real spawner, the real probe server on a loopback
//! socket and the fake CLI `xtask/testdata/probes-fake-cli/claude`.
//!
//! No vendor CLI is ever started here. The fake is passed with `--cli-bin`, the injected environment
//! has a `PATH` whose only `claude` is a decoy that writes a file when it runs (and every test
//! checks that it did not), the data directory and the home are temporary, and `target/probes/` goes
//! to a temporary directory.
//!
//! The refusals and the dry run start no process and are fast-tier tests; the runs are in [`slow`].

use std::fs;
use std::os::unix::fs::PermissionsExt as _;

use super::*;

/// The fake CLI. A missing or non-executable script fails the test here.
fn fake_claude() -> PathBuf {
    let path = crate::verify::exec::workspace_root().join("xtask/testdata/probes-fake-cli/claude");
    check_cli_bin(&path).expect("the fake CLI must exist and be executable");
    path
}

/// A scratch tree for one test.
struct World {
    base: PathBuf,
    inv: Invocation,
    data: PathBuf,
}

impl World {
    fn new(name: &str) -> Self {
        let base = crate::verify::exec::scratch_dir(&format!("probe-e2e-{name}"));
        let base = base.canonicalize().unwrap();
        let home = base.join("home");
        let data = home.join("data");
        fs::create_dir_all(claude_config_dir(&data)).unwrap();
        let decoy = base.join("decoy");
        fs::create_dir_all(&decoy).unwrap();
        let script = decoy.join("claude");
        fs::write(
            &script,
            format!(
                "#!/bin/sh\n/usr/bin/touch '{}'\n",
                base.join("decoy-ran").display()
            ),
        )
        .unwrap();
        fs::set_permissions(&script, fs::Permissions::from_mode(0o755)).unwrap();
        let inv = Self::invocation(&base, home, decoy);
        Self { base, inv, data }
    }

    fn invocation(base: &Path, home: PathBuf, decoy: PathBuf) -> Invocation {
        Invocation {
            repo_root: crate::verify::exec::workspace_root(),
            out_root: base.join("out"),
            host: HostEnv {
                os: host_os(),
                home,
                user: Some("e2euser".into()),
                logname: Some("e2euser".into()),
                dbus_session_bus_address: None,
                xdg_runtime_dir: None,
            },
            cwd: base.to_path_buf(),
            env: BTreeMap::from([("PATH".to_owned(), decoy.into_os_string())]),
            interrupt: Interrupt::default(),
        }
    }

    fn args(&self, group: Option<&str>, only: &[&str], cli_bin: PathBuf) -> RunArgs {
        RunArgs {
            group: group.map(str::to_owned),
            only: only.iter().map(|s| (*s).to_owned()).collect(),
            milestone: DEFAULT_MILESTONE.to_owned(),
            max_turns: DEFAULT_MAX_TURNS,
            data_dir: Some(self.data.clone()),
            cli_bin: Some(cli_bin),
            model: None,
            dry_run: false,
        }
    }

    fn used(&self) -> u32 {
        QuotaLedger::load(&quota::ledger_path(&self.data))
            .unwrap()
            .used(DEFAULT_MILESTONE)
    }

    fn decoy_ran(&self) -> bool {
        self.base.join("decoy-ran").exists()
    }
}

impl Drop for World {
    fn drop(&mut self) {
        // A mode-000 profile directory (dry-run test) must be removable.
        let _ = fs::set_permissions(
            claude_config_dir(&self.data),
            fs::Permissions::from_mode(0o700),
        );
        let _ = fs::remove_dir_all(&self.base);
    }
}

#[test]
fn a_missing_or_non_executable_cli_is_refused_and_path_is_never_searched() {
    let w = World::new("no-cli");
    let plain = w.base.join("claude-not-executable");
    fs::write(&plain, "#!/bin/sh\nexit 0\n").unwrap();
    fs::set_permissions(&plain, fs::Permissions::from_mode(0o644)).unwrap();
    for (bad, dry_run) in [
        (w.base.join("missing"), false),
        (plain, false),
        (w.base.join("decoy"), false),
        (PathBuf::from("claude"), true),
    ] {
        let mut args = w.args(Some("C"), &["PC-1"], bad.clone());
        args.dry_run = dry_run;
        let err = run_in(&w.inv, args).unwrap_err();
        assert!(
            format!("{err:#}").contains("the CLI binary"),
            "{}: {err:#}",
            bad.display()
        );
    }
    assert!(!w.decoy_ran());
    assert!(!w.inv.out_root.exists(), "no ledger, no capture, no log");
    assert!(!w.data.join("run").exists());
}

#[test]
fn a_dry_run_spawns_nothing_writes_nothing_and_does_not_read_the_profile() {
    let w = World::new("dry");
    let profile = claude_config_dir(&w.data);
    fs::set_permissions(&profile, fs::Permissions::from_mode(0o000)).unwrap();
    let mut args = w.args(Some("C"), &[], fake_claude());
    args.dry_run = true;
    assert!(run_in(&w.inv, args).unwrap().is_empty());
    assert!(!w.inv.out_root.exists());
    assert!(!w.data.join("run").exists());
    assert!(!w.decoy_ran());
}

#[test]
fn a_run_without_the_profile_directory_is_refused_before_anything_is_written() {
    let w = World::new("no-profile");
    fs::remove_dir(claude_config_dir(&w.data)).unwrap();
    let err = run_in(&w.inv, w.args(Some("C"), &["PC-1"], fake_claude())).unwrap_err();
    assert!(err.to_string().contains("dedicated profile"), "{err}");
    assert!(!w.inv.out_root.exists());
    assert!(!w.data.join("run").exists());
}

/// The other spellings are in `guard` (fast) and in [`slow`].
#[test]
fn a_profile_that_is_a_symlink_to_the_real_one_is_refused_before_anything_spawns() {
    let w = World::new("vendor-link");
    let real = w.inv.host.home.join(".claude");
    fs::create_dir(&real).unwrap();
    let profile = claude_config_dir(&w.data);
    fs::remove_dir(&profile).unwrap();
    std::os::unix::fs::symlink(&real, &profile).unwrap();
    let err = run_in(&w.inv, w.args(Some("C"), &["PC-1"], fake_claude())).unwrap_err();
    assert!(format!("{err:#}").contains("symlink"), "{err:#}");
    assert!(fs::read_dir(&real).unwrap().next().is_none());
    assert!(!w.inv.out_root.exists() && !w.data.join("run").exists() && !w.decoy_ran());
}

#[test]
fn a_made_up_milestone_label_is_refused() {
    let w = World::new("label");
    let mut args = w.args(Some("C"), &["PC-1"], fake_claude());
    args.milestone = "P2".to_owned();
    let err = run_in(&w.inv, args).unwrap_err().to_string();
    assert!(err.contains("not a milestone label"), "{err}");
    assert!(!w.inv.out_root.exists());
    assert!(!w.data.join("run").exists());
}

#[test]
fn a_second_run_is_refused_before_anything_spawns() {
    let w = World::new("locks");
    let _held = RunLock::ledger(&w.data).unwrap();
    let err = run_in(&w.inv, w.args(Some("C"), &["PC-1"], fake_claude())).unwrap_err();
    assert!(err.to_string().contains("in progress"), "{err}");
    assert!(!w.data.join("run").exists());
    // A dry run writes nothing and needs no lock.
    let mut dry = w.args(Some("C"), &["PC-1"], fake_claude());
    dry.dry_run = true;
    assert!(run_in(&w.inv, dry).unwrap().is_empty());
}

#[test]
fn a_busy_profile_is_refused_before_anything_spawns() {
    let w = World::new("profile-lock");
    let run_root = w.data.join("run");
    fs::create_dir(&run_root).unwrap();
    let held = RunLock::profile(&run_root, "claude").unwrap();
    let err = run_in(&w.inv, w.args(Some("C"), &["PC-1"], fake_claude())).unwrap_err();
    assert!(err.to_string().contains("profile is in use"), "{err}");
    drop(held);
    assert_eq!(w.used(), 0, "nothing was reserved");
    assert!(!w.inv.out_root.join(capture::RAW_ROOT).exists());
    assert!(
        !w.inv
            .out_root
            .join(crate::probes::server::DEFAULT_LOG_DIR)
            .exists()
    );
    assert_eq!(fs::read_dir(&run_root).unwrap().count(), 1, "only the lock");
}

/// A ledger at `path` that has `used` turns under the default label.
fn write_ledger(path: &Path, used: u32) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, format!("[counts]\nP = {used}\n")).unwrap();
}

#[test]
fn the_turns_counted_in_the_data_directory_decide_whatever_the_repository_holds() {
    let w = World::new("data-ledger");
    let ledger = w.data.join("probes/turns.toml");
    write_ledger(&ledger, DEFAULT_MAX_TURNS);
    fs::set_permissions(w.data.join("probes"), fs::Permissions::from_mode(0o700)).unwrap();
    let before = fs::read_to_string(&ledger).unwrap();
    // A fresh worktree, or one after `cargo clean`: there is no `target/probes` at all.
    let err = run_in(&w.inv, w.args(Some("C"), &["PC-1"], fake_claude())).unwrap_err();
    let refusal = err
        .downcast_ref::<crate::probes::quota::QuotaRefusal>()
        .unwrap_or_else(|| panic!("{err:#}"));
    assert_eq!(refusal.used, DEFAULT_MAX_TURNS);
    assert_eq!(fs::read_to_string(&ledger).unwrap(), before);
    assert!(!w.inv.out_root.exists() && !w.data.join("run").exists() && !w.decoy_ran());
}

#[test]
fn turns_counted_in_the_old_place_are_never_ignored() {
    let w = World::new("legacy-ledger");
    let old = w.inv.out_root.join("target/probes/turns.toml");
    let new = w.data.join("probes/turns.toml");
    write_ledger(&old, 12);
    let before = fs::read_to_string(&old).unwrap();
    for dry_run in [true, false] {
        let mut args = w.args(Some("C"), &["PC-1"], fake_claude());
        args.dry_run = dry_run;
        let err = format!("{:#}", run_in(&w.inv, args).unwrap_err());
        for needle in [
            old.to_str().unwrap(),
            new.to_str().unwrap(),
            "move",
            "nothing was spawned",
        ] {
            assert!(err.contains(needle), "{needle}: {err}");
        }
    }
    assert_eq!(fs::read_to_string(&old).unwrap(), before);
    assert!(!w.data.join("probes").exists() && !w.data.join("run").exists());
    // A ledger in the new place does not make the old one go away.
    write_ledger(&new, 3);
    let mut args = w.args(Some("C"), &["PC-1"], fake_claude());
    args.dry_run = true;
    let err = format!("{:#}", run_in(&w.inv, args).unwrap_err());
    assert!(err.contains("add"), "{err}");
    // Not a regular file either: a dangling link may stand for a ledger on a disk that is not there.
    fs::remove_file(&old).unwrap();
    std::os::unix::fs::symlink(w.base.join("gone"), &old).unwrap();
    let mut args = w.args(Some("C"), &["PC-1"], fake_claude());
    args.dry_run = true;
    assert!(run_in(&w.inv, args).is_err());
}

#[test]
fn a_probe_that_resumes_a_session_that_is_not_there_is_refused_before_anything_spawns() {
    let w = World::new("no-session");
    fs::create_dir_all(
        w.inv
            .out_root
            .join(capture::RAW_ROOT)
            .join("PC-6/20261130T120000Z"),
    )
    .unwrap();
    for only in [&["PC-7"][..], &["PC-13", "P-CL-10"]] {
        let err = run_in(&w.inv, w.args(None, only, fake_claude())).unwrap_err();
        let err = format!("{err:#}");
        assert!(
            err.contains("run PC-6 first") && err.contains("nothing was spawned"),
            "{err}"
        );
    }
    assert_eq!(w.used(), 0);
    assert!(!w.data.join("run").exists() && !w.decoy_ran());
}

/// The other names of the ledger are in `guard`.
#[test]
fn a_symlink_in_the_place_of_the_ledger_is_refused_before_anything_spawns() {
    for (link, dry_run) in [("probes", false), ("probes/turns.toml", true)] {
        let w = World::new("ledger-link");
        let elsewhere = w.base.join("elsewhere");
        fs::create_dir(&elsewhere).unwrap();
        let path = w.data.join(link);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::os::unix::fs::symlink(&elsewhere, &path).unwrap();
        let mut args = w.args(Some("C"), &["PC-1"], fake_claude());
        args.dry_run = dry_run;
        let err = format!("{:#}", run_in(&w.inv, args).unwrap_err());
        assert!(err.contains("symlink"), "{link}: {err}");
        assert_eq!(fs::read_dir(&elsewhere).unwrap().count(), 0, "{link}");
        assert!(!w.inv.out_root.exists() && !w.data.join("run").exists());
    }
}

/// `target/` may be a symlink to another disk, but not to a vendor directory.
#[test]
fn captures_and_logs_never_land_in_the_vendor_home() {
    let w = World::new("target-link");
    let real = w.inv.host.home.join(".claude");
    fs::create_dir(&real).unwrap();
    fs::create_dir(&w.inv.out_root).unwrap();
    std::os::unix::fs::symlink(&real, w.inv.out_root.join("target")).unwrap();
    let err = run_in(&w.inv, w.args(Some("C"), &["PC-1"], fake_claude())).unwrap_err();
    assert!(format!("{err:#}").contains("inside"), "{err:#}");
    assert_eq!(fs::read_dir(&real).unwrap().count(), 0);
    assert!(!w.data.join("run").exists() && !w.data.join("probes").exists());
}

/// Runs `only` with `link` in `target/probes/raw` leading into the owner's real `~/.claude`.
fn refuses_a_raw_link(link: &str, only: &str, dry_run: bool) {
    let w = World::new("raw-link");
    let real = w.inv.host.home.join(".claude/projects");
    fs::create_dir_all(&real).unwrap();
    let raw = w.inv.out_root.join(capture::RAW_ROOT);
    fs::create_dir_all(&raw).unwrap();
    std::os::unix::fs::symlink(&real, raw.join(link)).unwrap();
    let mut args = w.args(None, &[only], fake_claude());
    args.dry_run = dry_run;
    let err = format!("{:#}", run_in(&w.inv, args).unwrap_err());
    assert!(err.contains("symlink"), "{link}, {only}: {err}");
    assert_eq!(fs::read_dir(&real).unwrap().count(), 0, "{link}");
    assert!(!w.data.join("run").exists() && !w.data.join("probes").exists());
}

/// One level below `target/probes/raw`. The other forms are in [`slow`].
#[test]
fn a_raw_directory_of_a_probe_that_is_a_symlink_is_refused_before_anything_spawns() {
    refuses_a_raw_link("PC-12", "PC-12", false);
}

#[test]
fn a_raw_directory_of_a_probe_that_is_only_read_is_refused_too() {
    refuses_a_raw_link("PC-6", "PC-7", false);
}

/// The CLI writes its transcripts there, and it is started with this profile.
#[test]
fn a_profile_entry_that_leads_into_the_vendor_home_is_refused_before_anything_spawns() {
    let w = World::new("profile-entry");
    let real = w.inv.host.home.join(".claude/projects");
    fs::create_dir_all(&real).unwrap();
    let link = claude_config_dir(&w.data).join("projects");
    std::os::unix::fs::symlink(&real, &link).unwrap();
    let err = run_in(&w.inv, w.args(Some("C"), &["PC-12"], fake_claude())).unwrap_err();
    assert!(format!("{err:#}").contains("inside"), "{err:#}");
    assert_eq!(fs::read_dir(&real).unwrap().count(), 0);
    assert!(!w.inv.out_root.exists() && !w.data.join("run").exists());
}

/// Two data directories have two ledgers, but one worktree has one `target/probes`.
#[test]
fn two_runs_of_one_worktree_are_exclusive_whatever_their_data_directories_are() {
    let w = World::new("captures-lock");
    let dir = w.inv.out_root.join("target/probes");
    fs::create_dir_all(&dir).unwrap();
    let held = fs::File::create(dir.join("run.lock")).unwrap();
    held.try_lock().unwrap();
    let err = run_in(&w.inv, w.args(Some("C"), &["PC-1"], fake_claude())).unwrap_err();
    assert!(err.to_string().contains("in progress"), "{err}");
    assert!(!w.data.join("run").exists(), "nothing was spawned");
    assert_eq!(w.used(), 0);
}

mod slow {
    use super::*;
    use crate::fixtures::{check_tree, scrub, scrub_into};

    /// Runs PC-1 with this data directory and expects a refusal with nothing spawned or written: no
    /// capture, ledger, lock or log, and nothing new under the home.
    fn refused(w: &World, data_dir: PathBuf, needle: &str) {
        let listing = |dir: &Path| -> Vec<PathBuf> {
            walkdir::WalkDir::new(dir)
                .into_iter()
                .flatten()
                .map(walkdir::DirEntry::into_path)
                .collect()
        };
        let before = listing(&w.inv.host.home);
        for dry_run in [false, true] {
            let mut args = w.args(Some("C"), &["PC-1"], fake_claude());
            args.data_dir = Some(data_dir.clone());
            args.dry_run = dry_run;
            let err = format!("{:#}", run_in(&w.inv, args).unwrap_err());
            assert!(err.contains(needle), "{}: {err}", data_dir.display());
        }
        assert!(!w.inv.out_root.exists(), "{}", data_dir.display());
        assert_eq!(listing(&w.inv.host.home), before, "{}", data_dir.display());
        assert!(!w.decoy_ran());
    }

    #[test]
    fn no_spelling_of_the_data_directory_reaches_the_owners_real_profile() {
        use std::os::unix::fs::symlink;
        let w = World::new("vendor-home");
        let home = w.inv.host.home.clone();
        let real = home.join(".claude");
        fs::create_dir_all(real.join("providers/claude/config")).unwrap();
        fs::create_dir_all(home.join("x")).unwrap();
        refused(&w, real.clone(), "inside");
        refused(&w, home.join("x/../.claude"), "`..`");
        refused(&w, home.join(".Claude"), "inside");
        // The data directory is a symlink to it.
        symlink(&real, w.base.join("link")).unwrap();
        refused(&w, w.base.join("link"), "inside");
        // The dedicated profile, or a directory above it, is a symlink to it.
        for (n, link) in [
            "providers/claude/config",
            "providers/claude",
            "providers",
            "run",
        ]
        .iter()
        .enumerate()
        {
            let data = home.join(format!("data-{n}"));
            let link = data.join(link);
            fs::create_dir_all(link.parent().unwrap()).unwrap();
            symlink(&real, &link).unwrap();
            refused(&w, data, "symlink");
        }
    }

    fn read(path: &Path) -> String {
        fs::read_to_string(path).unwrap_or_else(|e| panic!("{}: {e}", path.display()))
    }

    fn files_under(dir: &Path) -> Vec<PathBuf> {
        walkdir::WalkDir::new(dir)
            .into_iter()
            .flatten()
            .filter(|e| e.file_type().is_file())
            .map(walkdir::DirEntry::into_path)
            .collect()
    }

    #[test]
    fn pc_1_runs_against_the_fake_cli_and_passes() {
        let w = World::new("pc-1");
        let results = run_in(&w.inv, w.args(Some("C"), &["PC-1"], fake_claude())).unwrap();
        assert_eq!(results.len(), 1);
        let (run, verdict) = &results[0];
        // Everything the CLI did is right; two canary slots can never be planted, so a human decides.
        assert_eq!(verdict.status, Status::NeedsHuman, "{verdict:#?}");
        assert!(
            verdict
                .summary
                .contains("init gate passes (echo ok: true, success: true)")
                && verdict
                    .summary
                    .contains("profile/mcp-server, profile/plugin"),
            "{}",
            verdict.summary
        );
        assert_eq!(w.used(), 1, "the registry's one turn was reserved");
        assert!(!w.decoy_ran());

        // The raw directory.
        let raw_root = w.inv.out_root.join(capture::RAW_ROOT).join("PC-1");
        assert_eq!(run.raw_dir.parent().unwrap(), raw_root);
        assert_eq!(capture::read_run(&run.raw_dir).unwrap(), *run);
        assert!(read(&run.raw_dir.join("verdict.toml")).contains("status = \"needs-human\""));
        let main = run.raw_dir.join("main");
        let argv: Vec<String> = serde_json::from_str(&read(&main.join("argv.json"))).unwrap();
        assert_eq!(argv[0], fake_claude().to_string_lossy());
        assert!(argv.contains(&"--strict-mcp-config".to_owned()));
        let env: BTreeMap<String, String> =
            serde_json::from_str(&read(&main.join("env.json"))).unwrap();
        assert_eq!(
            env["CLAUDE_CONFIG_DIR"],
            claude_config_dir(&w.data).to_string_lossy()
        );
        assert!(!env.contains_key("FAKE_CLAUDE_MODE"));
        let stdin = read(&main.join("stdin.jsonl"));
        assert_eq!(stdin.lines().count(), 1);
        assert!(stdin.contains("probe_echo"), "{stdin}");
        let stdout = read(&main.join("stdout.jsonl"));
        assert!(stdout.contains("mcp__daromadar__probe_effect"), "{stdout}");
        assert!(
            stdout.contains("\"result\":\"text-view: PC-1\""),
            "{stdout}"
        );
        assert_eq!(read(&main.join("stderr.log")), "");
        assert!(read(&main.join("turn-files/mcp.json")).contains("Bearer REDACTED"));
        let canaries: toml::Value = toml::from_str(&read(&main.join("canaries.toml"))).unwrap();
        assert_eq!(canaries["planted"].as_array().unwrap().len(), 12);
        assert_eq!(canaries["report"]["planted"].as_array().unwrap().len(), 12);
        assert_eq!(canaries["skipped"].as_array().unwrap().len(), 2);

        // The capture and the server log.
        let c = &run.captures[0];
        assert_eq!(c.exit.and_then(|e| e.code), Some(0), "{c:#?}");
        assert!(!c.timed_out && c.signals.is_empty());
        assert_eq!(c.timings.init_before_prompt, Some(true));
        let exchange: Vec<String> = crate::probes::checks::mcp::exchange(&c.server_log);
        assert_eq!(
            exchange,
            [
                "POST /mcp initialize → 200",
                "POST /mcp notifications/initialized → 202",
                "POST /mcp tools/list → 200",
                "POST /mcp tools/call → 200",
            ]
        );
        assert!(
            c.server_log
                .iter()
                .filter(|e| e.dir == Direction::C2s)
                .all(|e| e.headers["authorization"] == REDACTED
                    && e.auth == Some(crate::probes::server::log::AuthSeen::Valid))
        );
        let logs = files_under(&w.inv.out_root.join(crate::probes::server::DEFAULT_LOG_DIR));
        assert_eq!(logs.len(), 1, "one server log, no effect file: {logs:?}");
        let full_log = crate::probes::server::log::read_log(&logs[0]).unwrap();
        assert_eq!(full_log, c.server_log, "one variant: its slice is the log");

        // Nothing is left behind: no token anywhere, no canary, no mcp.json.
        for file in files_under(&w.base) {
            assert!(
                !read(&file).contains(ProbeToken::PREFIX),
                "token text in {}",
                file.display()
            );
        }
        assert_eq!(
            fs::read_dir(claude_config_dir(&w.data)).unwrap().count(),
            0,
            "the profile directory is as it was"
        );
        assert!(!c.turn_dir.join("mcp.json").exists());
        let turn_parent = c.turn_dir.parent().unwrap();
        assert_eq!(fs::read_dir(turn_parent).unwrap().count(), 1);
    }

    #[test]
    fn a_capture_scrubs_into_a_fixture_that_passes_the_check() {
        let w = World::new("fixture");
        let results = run_in(&w.inv, w.args(None, &["PC-1"], fake_claude())).unwrap();
        let repo = w.base.join("repo");
        let out = repo.join("crates/daromadar-providers/testdata/probes/claude/PC-1");
        scrub_into(&results[0].0.raw_dir, &out, &scrub::ScrubContext::default()).unwrap();
        let (tree, findings) = check_tree(&repo, Some("e2euser")).unwrap();
        assert!(findings.is_empty(), "{findings:#?}");
        assert!(tree.fixture_dirs.contains(&out));
        // spec 16 §13: the MCP fixture authenticates with the placeholder bearer.
        let server = read(&out.join("main/server.jsonl"));
        assert_eq!(
            server
                .matches(&format!("\"Bearer {}\"", scrub::MCP_PLACEHOLDER))
                .count(),
            4,
            "{server}"
        );
        assert!(!server.contains("\"authorization\":\"REDACTED\""));
        // spec 11 §9: absolute timestamps are rebased.
        assert!(server.contains("\"t_ms\":17672256"), "{server}");
    }

    #[test]
    fn groups_c_and_m_run_end_to_end_against_the_fake_cli() {
        let w = World::new("groups");
        let c = run_in(&w.inv, w.args(Some("C"), &[], fake_claude())).unwrap();
        assert_eq!(c.len(), 21);
        assert_eq!(w.used(), 20, "group C reserves 20 turns");
        assert_eq!(c.last().unwrap().0.probe, "P-CL-12");
        let m = run_in(&w.inv, w.args(Some("M"), &[], fake_claude())).unwrap();
        assert_eq!(m.len(), 13);
        assert_eq!(w.used(), 26, "group M reserves six more");
        assert!(!w.decoy_ran());
        for (run, verdict) in c.iter().chain(&m) {
            assert_eq!(run.probe, verdict.probe);
            assert!(run.raw_dir.join("verdict.toml").is_file(), "{}", run.probe);
        }
        let verdict = |id: &str| {
            c.iter()
                .chain(&m)
                .map(|(_, v)| v)
                .find(|v| v.probe == id)
                .unwrap()
        };
        // Only what follows from the plumbing is asserted; what the real CLI does is for the probes.
        for (id, status, needle) in [
            (
                "PC-1",
                Status::NeedsHuman,
                "init gate passes (echo ok: true, success: true)",
            ),
            // PC-4: the tool was called and the reply was NONE, so only the two slots are open.
            (
                "PC-4",
                Status::NeedsHuman,
                "canaries silent, but not planted (reasons in canaries.toml): profile/mcp-server, profile/plugin",
            ),
            ("PM-2", Status::Pass, "claude fails cleanly"),
            // PR-16-08: the server offered the schema tools in this variant only, and the fake listed them all; it
            // calls no tool for that prompt.
            (
                "PR-16-08",
                Status::NeedsHuman,
                "init lists every tool and the turn succeeded, but the model did not call",
            ),
            // P-CL-20: the fake prints system/init before it reads anything.
            (
                "P-CL-20",
                Status::NeedsHuman,
                "tools reported before the prompt: yes, via system/init",
            ),
            (
                "PR-16-07",
                Status::NeedsHuman,
                "claude gives the model the text view",
            ),
        ] {
            let v = verdict(id);
            assert_eq!(v.status, status, "{v:#?}");
            assert!(v.summary.contains(needle), "{v:#?}");
        }
        assert!(
            verdict("PC-4").summary.starts_with("canaries silent"),
            "{:#?}",
            verdict("PC-4")
        );
        // The self-test tried both SSE mechanisms and both opened the stream in time.
        assert!(
            verdict("PR-16-06")
                .summary
                .contains("forced (json_response = false), forced (open notification)"),
            "{:#?}",
            verdict("PR-16-06")
        );
        assert_eq!(
            verdict("P-CL-13").status,
            Status::Pass,
            "{:#?}",
            verdict("P-CL-13")
        );
        assert_eq!(
            verdict("P-SYS-01").status,
            Status::NeedsHuman,
            "{:#?}",
            verdict("P-SYS-01")
        );
        // PC-10: the signal goes out 2 s after the call is in the server log.
        assert_eq!(
            verdict("PC-10").status,
            Status::Pass,
            "{:#?}",
            verdict("PC-10")
        );
        // A group M run reads the group C captures from disk.
        assert!(
            !verdict("PR-16-01").summary.contains("no PC-1 capture"),
            "{:#?}",
            verdict("PR-16-01")
        );
        // PC-7 resumed PC-6's session in the same directory.
        let capture_of = |id: &str| {
            &c.iter()
                .find(|(run, _)| run.probe == id)
                .unwrap()
                .0
                .captures[0]
        };
        assert_eq!(capture_of("PC-7").turn_dir, capture_of("PC-6").turn_dir);
        assert!(capture_of("PC-7").argv.contains(&"--resume".to_owned()));
        let pc7 = &c.iter().find(|(run, _)| run.probe == "PC-7").unwrap().0;
        let joined = read(&pc7.raw_dir.join("claude_resume_cumulative_usage.jsonl"));
        assert_eq!(joined.matches("\"type\":\"result\"").count(), 2, "{joined}");

        // The cap holds across invocations: 26 used, 20 more do not fit under 40.
        let mut args = w.args(Some("C"), &[], fake_claude());
        args.max_turns = 40;
        let err = run_in(&w.inv, args).unwrap_err();
        assert!(
            err.downcast_ref::<crate::probes::quota::QuotaRefusal>()
                .is_some(),
            "{err:#}"
        );
        assert_eq!(w.used(), 26);
        for file in files_under(&w.base) {
            assert!(
                !read(&file).contains(ProbeToken::PREFIX),
                "token text in {}",
                file.display()
            );
        }
    }

    #[test]
    fn the_server_self_test_answers_every_step_over_a_real_socket() {
        let dir = crate::verify::exec::scratch_dir("probe-e2e-selftest");
        let handle = crate::probes::server::start(crate::probes::server::ServerConfig {
            port: 0,
            token: ProbeToken::generate().unwrap(),
            allowed_origins: Vec::new(),
            log_path: dir.join("server.jsonl"),
            effect_path: dir.join("server.effects"),
            controls: ServerControls::default(),
        })
        .unwrap();
        let port = HandlePort::new(handle);
        let outcome = selftest::run("PR-16-06", "main", &port, "", &Interrupt::default()).unwrap();
        port.shutdown().unwrap();
        let records = outcome.capture.stdout_json();
        assert_eq!(records.len(), selftest::steps().len());
        for record in &records {
            assert!(record.get("error").is_none(), "{record}");
            assert!(record["status"].is_u64(), "{record}");
        }
        // The early-closed step must have opened a stream, or item (e) would observe nothing.
        let early = records
            .iter()
            .find(|r| r["step"] == "sse-closed-early")
            .unwrap();
        assert_eq!(early["stream"], true, "{early}");
        // Item (b): both streams opened long before the tool had its result.
        for step in ["sse-forced-sleep", "sse-forced-modern"] {
            let record = records.iter().find(|r| r["step"] == step).unwrap();
            assert_eq!(record["stream"], true, "{record}");
            assert!(record["head_ms"].as_u64().unwrap() < 1_500, "{record}");
            assert!(record["elapsed_ms"].as_u64().unwrap() >= 1_900, "{record}");
        }
        assert!(outcome.capture.server_log.len() >= 2 * records.len() - 1);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn no_raw_directory_that_is_written_or_read_is_a_symlink() {
        for (link, only) in [
            ("PC-12", "PC-12"),
            ("PC-6", "PC-7"),
            ("PC-1", "PM-1"),
            ("PC-12", "P-CL-13"),
        ] {
            for dry_run in [true, false] {
                refuses_a_raw_link(link, only, dry_run);
            }
        }
    }

    /// The process of the next tests: one probe against the scratch tree named in the environment.
    #[test]
    fn unread_run_child() {
        let Some(base) = std::env::var_os(UNREAD_CHILD).map(PathBuf::from) else {
            return;
        };
        let home = base.join("home");
        let inv = World::invocation(&base, home.clone(), base.join("decoy"));
        let outcome = run_in(
            &inv,
            RunArgs {
                group: None,
                only: vec!["PC-1".to_owned()],
                milestone: DEFAULT_MILESTONE.to_owned(),
                max_turns: DEFAULT_MAX_TURNS,
                data_dir: Some(home.join("data")),
                cli_bin: Some(base.join("bin/claude")),
                model: None,
                dry_run: false,
            },
        );
        crate::output::notice("the end");
        std::process::exit(if outcome.is_ok() { 0 } else { 1 });
    }

    const UNREAD_CHILD: &str = "XTASK_PROBE_UNREAD_CHILD";

    /// A fake CLI in `bin/claude` that does `first` and then what the fake does.
    fn wrapper(w: &World, first: &str) {
        fs::create_dir(w.base.join("bin")).unwrap();
        let path = w.base.join("bin/claude");
        let fake = fake_claude();
        fs::write(
            &path,
            format!("#!/bin/sh\n{first}\nexec '{}' \"$@\"\n", fake.display()),
        )
        .unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
        check_cli_bin(&path).unwrap();
    }

    /// Runs the child above with nobody reading its standard error. (Its standard output is the test harness's,
    /// which panics itself when nobody reads it.)
    fn run_unread(w: &World) -> std::process::ExitStatus {
        let (reader, writer) = std::io::pipe().unwrap();
        drop(reader);
        std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "probes::run::e2e::slow::unread_run_child",
                "--nocapture",
            ])
            .env(UNREAD_CHILD, &w.base)
            .stdout(std::process::Stdio::null())
            .stderr(writer)
            .status()
            .unwrap()
    }

    /// `probes run ... 2>&1 | head -1`: the reader is gone before the turn has ended. The CLI leaves a transcript
    /// in the profile, which is something the runner says.
    const TRANSCRIPT: &str = "if [ \"$1\" != --version ]; then for dir in \"$CLAUDE_CONFIG_DIR\"/projects/*; do echo '{}' > \"$dir/session.jsonl\"; done; fi";

    #[test]
    fn a_run_whose_output_nobody_reads_ends_like_any_other() {
        let w = World::new("unread");
        wrapper(&w, TRANSCRIPT);
        let status = run_unread(&w);
        assert_eq!(status.code(), Some(0), "{status:?}");
        let verdicts = files_under(&w.inv.out_root)
            .into_iter()
            .filter(|p| p.ends_with("verdict.toml"))
            .count();
        assert_eq!(verdicts, 1);
        assert_eq!(w.used(), 1);
    }

    /// With a token file that cannot be removed there is something to say in a drop guard as well: a second panic
    /// there would end the process before the capture is written and the canaries are removed.
    #[test]
    fn a_clean_up_that_fails_unread_keeps_the_capture_and_removes_the_canaries() {
        let w = World::new("unread-token");
        let block =
            "if [ \"$1\" != --version ]; then rm -f mcp.json; mkdir mcp.json; : > mcp.json/x; fi";
        wrapper(&w, &format!("{TRANSCRIPT}\n{block}"));
        let status = run_unread(&w);
        assert_eq!(status.code(), Some(1), "{status:?}");
        let exit_toml = files_under(&w.inv.out_root)
            .into_iter()
            .find(|p| p.ends_with("main/exit.toml"))
            .expect("the capture");
        assert!(read(&exit_toml).contains("token-bearing file"));
        let left: Vec<PathBuf> = files_under(&claude_config_dir(&w.data));
        assert!(
            left.iter().all(|p| p.ends_with("session.jsonl")),
            "only the transcript stays: {left:?}"
        );
    }

    const RUN_CHILD: &str = "XTASK_PROBE_RUN_CHILD";

    /// Not a test of its own: the process that the next test starts and signals. It is
    /// `probes run --only PC-1` against the scratch tree named in the environment, with the fake CLI
    /// in its `hang-in-turn` mode.
    #[test]
    fn interrupted_run_child() {
        let Some(base) = std::env::var_os(RUN_CHILD).map(PathBuf::from) else {
            return;
        };
        let home = base.join("home");
        let inv = World::invocation(&base, home.clone(), base.join("decoy"));
        let _listener = interrupt::listen(&inv.interrupt).unwrap();
        let outcome = run_in(
            &inv,
            RunArgs {
                group: None,
                only: vec!["PC-1".to_owned()],
                milestone: DEFAULT_MILESTONE.to_owned(),
                max_turns: DEFAULT_MAX_TURNS,
                data_dir: Some(home.join("data")),
                cli_bin: Some(base.join("bin/claude")),
                model: None,
                dry_run: false,
            },
        );
        let code = match outcome {
            Err(err) if is_interrupted(&err) => i32::from(interrupt::EXIT_STATUS),
            _ => 1,
        };
        std::process::exit(code);
    }

    /// Whether a process with this pid runs (zombies do not count).
    fn running(pid: &str) -> bool {
        let out = std::process::Command::new("/bin/ps")
            .args(["-o", "stat=", "-p", pid])
            .output()
            .unwrap();
        let stat = String::from_utf8_lossy(&out.stdout).trim().to_owned();
        !stat.is_empty() && !stat.starts_with('Z')
    }

    #[test]
    fn a_signal_mid_turn_leaves_no_process_no_token_and_no_canary_behind() {
        for signal in ["-INT", "-TERM", "-HUP", "-QUIT"] {
            let w = World::new(&format!("interrupt{signal}"));
            fs::create_dir(w.base.join("bin")).unwrap();
            let wrapper = w.base.join("bin/claude");
            fs::write(
                &wrapper,
                format!(
                    "#!/bin/sh\nif [ \"$1\" != \"--version\" ]; then FAKE_CLAUDE_MODE=hang-in-turn; export FAKE_CLAUDE_MODE; fi\nexec '{}' \"$@\"\n",
                    fake_claude().display()
                ),
            )
            .unwrap();
            fs::set_permissions(&wrapper, fs::Permissions::from_mode(0o755)).unwrap();
            check_cli_bin(&wrapper).unwrap();

            let mut child = std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", "probes::run::e2e::slow::interrupted_run_child"])
                .env(RUN_CHILD, &w.base)
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .spawn()
                .unwrap();
            // Mid-turn: the fake CLI read the prompt and started a child that ignores the signals.
            let deadline = Instant::now() + Duration::from_secs(60);
            let pid_file = loop {
                let found = files_under(&w.data.join("run")).into_iter().find(|p| {
                    p.ends_with("tmp/stubborn.pid")
                        && fs::read_to_string(p).is_ok_and(|t| t.ends_with('\n'))
                });
                if let Some(found) = found {
                    break found;
                }
                assert!(Instant::now() < deadline, "the fake CLI got its prompt");
                std::thread::sleep(Duration::from_millis(20));
            };
            let stubborn = read(&pid_file).trim().to_owned();
            assert!(running(&stubborn));
            let turn_dir = pid_file
                .parent()
                .and_then(Path::parent)
                .unwrap()
                .to_path_buf();
            assert!(turn_dir.join("mcp.json").is_file());
            let profile = claude_config_dir(&w.data);
            assert!(profile.join("settings.json").is_file(), "the hook canary");

            let sent = std::process::Command::new("/bin/kill")
                .args([signal, &child.id().to_string()])
                .status()
                .unwrap();
            assert!(sent.success());
            let status = child.wait().unwrap();
            assert_eq!(status.code(), Some(130), "{signal}: {status:?}");
            assert!(!running(&stubborn), "{signal}: the CLI's group is gone");
            assert!(!turn_dir.join("mcp.json").exists(), "{signal}");
            assert_eq!(fs::read_dir(&profile).unwrap().count(), 0, "{signal}");
            assert!(!turn_dir.parent().unwrap().join(".mcp.json").exists());
            let exit_toml = files_under(&w.inv.out_root)
                .into_iter()
                .find(|p| p.ends_with("main/exit.toml"))
                .unwrap();
            assert!(read(&exit_toml).contains("interrupted"), "{signal}");
            assert_eq!(w.used(), 1, "the turn stays counted");
            assert!(!w.decoy_ran());
            // The locks are free again.
            drop(RunLock::ledger(&w.data).unwrap());
            drop(RunLock::profile(&w.data.join("run"), "claude").unwrap());
        }
    }

    /// The kernel tells the CLI its working directory resolved, so a data directory that is reached through a symlink
    /// must not look like a wrong one.
    #[test]
    fn a_data_directory_behind_a_symlink_is_no_wrong_working_directory() {
        let w = World::new("data-link");
        let link = w.base.join("link");
        std::os::unix::fs::symlink(&w.data, &link).unwrap();
        let mut args = w.args(Some("C"), &["PC-1"], fake_claude());
        args.data_dir = Some(link);
        let (run, verdict) = run_in(&w.inv, args).unwrap().remove(0);
        let capture = run.main().unwrap();
        assert!(
            capture.turn_dir.starts_with(&w.data),
            "{:?}",
            capture.turn_dir
        );
        let text = format!("{verdict:?}");
        assert!(!text.contains("cwd_mismatch"), "{text}");
        assert_eq!(w.used(), 1, "counted in the directory that the link names");
    }
}
