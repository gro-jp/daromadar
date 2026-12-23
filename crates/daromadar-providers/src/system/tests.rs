//! The system module on the real OS. The fast tests touch only a temporary directory (no process, no signal); the
//! tests in `slow` spawn real processes (spec 05 Tests: "a real temp-dir lock in the `system`-module test"; P16's
//! done line: a fake CLI spawned, framed, stopped and reaped on the real `system` module).

use std::os::unix::fs::{PermissionsExt, symlink};

use super::*;

fn mode(path: &Path) -> u32 {
    std::fs::symlink_metadata(path)
        .unwrap()
        .permissions()
        .mode()
        & 0o777
}

#[test]
fn boottime_and_proc_stat_parsers() {
    assert_eq!(
        parse_boottime("{ sec = 1767225600, usec = 123456 } Thu Jan  1 00:00:00 2026\n").as_deref(),
        Some("{ sec = 1767225600, usec = 123456 }")
    );
    assert_eq!(parse_boottime("garbage"), None);
    assert_eq!(parse_boottime("{ nothing }"), None);
    let mut stat = String::from("4242 (we ird) (name)) S 1");
    for n in 5..=21 {
        stat.push_str(&format!(" {n}"));
    }
    stat.push_str(" 987654 23 24\n");
    assert_eq!(parse_proc_stat_start_time(&stat).as_deref(), Some("987654"));
    assert_eq!(parse_proc_stat_start_time("1 (x) S 1 2"), None);
    assert_eq!(parse_proc_stat_start_time("no paren"), None);
    let bad = stat.replace("987654", "98x");
    assert_eq!(parse_proc_stat_start_time(&bad), None);
    // field 3, counted after the last `)` as well: a zombie or a dead process has ended
    assert!(!proc_stat_has_ended(&stat));
    for state in ["Z", "X", "x"] {
        assert!(proc_stat_has_ended(
            &stat.replace(") S 1", &format!(") {state} 1"))
        ));
    }
    assert!(!proc_stat_has_ended("4242 (Z) S 1"));
    assert!(!proc_stat_has_ended("no paren"));
    assert!(!proc_stat_has_ended("4242 (x)"));
    assert!(ps_stat_has_ended("Z   \n"));
    assert!(ps_stat_has_ended("  Z+\n"));
    assert!(!ps_stat_has_ended("Ss  \n"));
    assert!(!ps_stat_has_ended(""));
}

#[tokio::test]
async fn fs_turn_dir_follows_the_port_rules() {
    let tmp = tempfile::tempdir().unwrap();
    let fs = FsTurnDir;
    let dir = tmp.path().join("run/r1/1-1-t");
    fs.create(&dir).await.unwrap();
    assert_eq!((mode(&dir), mode(dir.parent().unwrap())), (0o700, 0o700));
    let exists = fs.create(&dir).await.unwrap_err();
    assert_eq!(exists.kind(), std::io::ErrorKind::AlreadyExists);
    let file = dir.join("mcp.json");
    fs.write_private(&file, b"secret").await.unwrap();
    assert_eq!(mode(&file), 0o600);
    assert_eq!(std::fs::read(&file).unwrap(), b"secret");
    assert!(fs.write_private(&file, b"again").await.is_err());
    // a planted symlink is never written through
    symlink(&file, dir.join("planted")).unwrap();
    assert!(fs.write_private(&dir.join("planted"), b"x").await.is_err());

    let profile = tmp.path().join("providers/claude");
    fs.ensure_dir(&profile.join("config")).await.unwrap();
    std::fs::set_permissions(&profile, Permissions::from_mode(0o755)).unwrap();
    fs.ensure_dir(&profile).await.unwrap();
    assert_eq!(
        (mode(&profile), mode(&profile.join("config"))),
        (0o700, 0o700)
    );
    assert_eq!(
        fs.ensure_dir(&file).await.unwrap_err().kind(),
        std::io::ErrorKind::NotADirectory
    );
    symlink(&profile, tmp.path().join("linked")).unwrap();
    assert!(fs.ensure_dir(&tmp.path().join("linked")).await.is_err());

    std::fs::write(dir.join("child.pid"), b"pid = 1\n").unwrap();
    let selftest = tmp.path().join("run/selftest-1");
    std::fs::create_dir_all(selftest.join("tmp/deep")).unwrap();
    std::fs::write(selftest.join("child.pid"), vec![b'x'; 5000]).unwrap();
    std::fs::write(selftest.join("tmp/deep/child.pid"), b"too deep").unwrap();
    symlink(&selftest, tmp.path().join("run/linked")).unwrap();
    let found = fs.child_pid_files(&tmp.path().join("run")).await.unwrap();
    let names: Vec<&Path> = found.iter().map(|(p, _)| p.as_path()).collect();
    assert_eq!(
        names,
        [
            dir.join("child.pid").as_path(),
            selftest.join("child.pid").as_path()
        ]
    );
    assert_eq!(found[1].1.len(), MAX_CHILD_PID_BYTES + 1);
    assert!(
        fs.child_pid_files(&tmp.path().join("missing"))
            .await
            .unwrap()
            .is_empty()
    );

    let home = tmp.path().join("providers/codex/home");
    std::fs::create_dir_all(home.join("sessions")).unwrap();
    std::fs::write(home.join("auth.json"), b"never read").unwrap();
    symlink("/nonexistent", home.join("link")).unwrap();
    let entries = fs.codex_home_entries(&home).await.unwrap();
    assert_eq!(
        entries,
        [
            (OsString::from("auth.json"), EntryType::File),
            (OsString::from("link"), EntryType::Symlink),
            (OsString::from("sessions"), EntryType::Dir)
        ]
    );

    fs.remove_all(&file).await.unwrap();
    fs.remove_all(&dir).await.unwrap();
    fs.remove_all(&dir).await.unwrap();
    assert!(!dir.exists() && !file.exists());
}

#[tokio::test]
async fn real_temp_dir_profile_lock() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("run/provider-claude.lock");
    let locks = FsProfileLocks;
    let a = locks
        .try_lock(&path, LockMode::Shared)
        .await
        .unwrap()
        .unwrap();
    assert_eq!((mode(&path), mode(path.parent().unwrap())), (0o600, 0o700));
    let b = locks
        .try_lock(&path, LockMode::Shared)
        .await
        .unwrap()
        .unwrap();
    assert!(
        locks
            .try_lock(&path, LockMode::Exclusive)
            .await
            .unwrap()
            .is_none()
    );
    drop((a, b));
    let x = locks
        .try_lock(&path, LockMode::Exclusive)
        .await
        .unwrap()
        .unwrap();
    assert!(
        locks
            .try_lock(&path, LockMode::Shared)
            .await
            .unwrap()
            .is_none()
    );
    assert!(
        locks
            .try_lock(&path, LockMode::Exclusive)
            .await
            .unwrap()
            .is_none()
    );
    drop(x);
    assert!(
        locks
            .try_lock(&path, LockMode::Shared)
            .await
            .unwrap()
            .is_some()
    );
}

#[tokio::test]
async fn binary_identity_and_resolution_follow_symlinks() {
    let tmp = tempfile::tempdir().unwrap();
    let versions = tmp.path().join("versions");
    std::fs::create_dir_all(&versions).unwrap();
    let real = versions.join("2.1.332");
    std::fs::write(&real, b"abc").unwrap();
    std::fs::set_permissions(&real, Permissions::from_mode(0o755)).unwrap();
    let bin = tmp.path().join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    symlink(&real, bin.join("claude")).unwrap();
    let plain = tmp.path().join("plain");
    std::fs::create_dir_all(&plain).unwrap();
    std::fs::write(plain.join("claude"), b"not executable").unwrap();

    let id = OsProcessInspector::new()
        .binary_identity(&real)
        .await
        .unwrap();
    assert_eq!(id.size, 3);
    assert_eq!(id.sha256, daromadar_types::canon::sha256(b"abc"));
    assert!(id.mtime_ms > 1_700_000_000_000);
    assert!(
        OsProcessInspector::new()
            .binary_identity(&tmp.path().join("x"))
            .await
            .is_err()
    );

    let canonical = std::fs::canonicalize(&real).unwrap();
    let link = bin.join("claude");
    assert_eq!(
        resolve_binary(link.as_os_str(), "claude", None).await,
        Some(canonical.clone())
    );
    let path_var =
        std::env::join_paths([plain.clone(), tmp.path().join("missing"), bin.clone()]).unwrap();
    assert_eq!(
        resolve_binary(OsStr::new(""), "claude", Some(&path_var)).await,
        Some(canonical)
    );
    assert_eq!(
        resolve_binary(OsStr::new(""), "nope", Some(&path_var)).await,
        None
    );
}

#[tokio::test]
async fn signals_never_address_pid_zero_or_one() {
    let insp = OsProcessInspector::for_os(Os::Linux);
    for pgid in [0, 1, u32::MAX] {
        let e = insp.signal_group(pgid, Signal::Term).await.unwrap_err();
        assert_eq!(e.kind(), std::io::ErrorKind::InvalidInput);
    }
    assert_eq!(rustix_signal(Signal::Int), rustix::process::Signal::INT);
    assert_eq!(rustix_signal(Signal::Kill), rustix::process::Signal::KILL);
    assert!(format!("{:?}", OsProcessInspector::default()).contains("OsProcessInspector"));
}

mod slow {
    use std::sync::Arc;

    use daromadar_types::Clock;
    use daromadar_types::dispatch::GateState;

    use super::*;
    use crate::cli::tests::{Sink, TestProtocol, request_at};
    use crate::cli::{CliConfig, CliMachinery, CliPorts, CliTimings};
    use crate::harness::InterruptKind;
    use crate::types::{ProviderKind, TurnEnd};

    struct Real {
        _tmp: tempfile::TempDir,
        m: CliMachinery,
        clock: Arc<dyn Clock>,
    }

    fn real() -> Real {
        let tmp = tempfile::tempdir().unwrap();
        let clock: Arc<dyn Clock> = Arc::new(daromadar_types::system::SystemClock);
        let ports = CliPorts {
            spawner: Arc::new(TokioProcessSpawner),
            turn_dir: Arc::new(FsTurnDir),
            locks: Arc::new(FsProfileLocks),
            inspector: Arc::new(OsProcessInspector::new()),
            scrubber: Arc::new(crate::fakes::PatternLogScrubber::new(&[
                b"dmcp_TOKEN_abcdef",
            ])),
            clock: Arc::clone(&clock),
        };
        let cfg = CliConfig {
            provider: daromadar_types::ProviderId::claude(),
            kind: ProviderKind::ClaudeCli,
            reports_tool_inventory: true,
            data_dir: tmp.path().to_path_buf(),
            max_concurrent_turns: 1,
            lock_mode: LockMode::Shared,
            timings: CliTimings {
                slot_wait_ms: 5_000,
                pause_grace_ms: 30_000,
                interrupt_grace_ms: 300,
                kill_grace_ms: 300,
            },
        };
        Real {
            _tmp: tmp,
            m: CliMachinery::new(ports, cfg),
            clock,
        }
    }

    fn sh(script: &str) -> Box<TestProtocol> {
        Box::new(TestProtocol::command("/bin/sh", &["-c", script]))
    }

    #[tokio::test]
    async fn fake_cli_spawned_framed_stopped_and_reaped_on_the_system_module() {
        let rig = real();
        let script = r#"read line; printf '{"t":"init"}\n{"t":"text","v":"hi"}\n'; echo oops >&2; printf '{"t":"result","ok":true}\n'; read rest; exit 0"#;
        let r = request_at(1, rig.clock.now_ms(), 60_000);
        let sink = Sink::default();
        let receipt = rig.m.execute(r.req, sh(script), &sink).await.unwrap();
        assert_eq!(receipt.end, TurnEnd::Completed);
        assert!(receipt.prompt_sent);
        assert_eq!(receipt.exit.and_then(|e| e.code), Some(0));
        assert!(
            sink.events()
                .contains(&crate::events::ProviderEvent::AssistantMessage { text: "hi".into() })
        );
        assert_eq!(rig.m.busy_slots(), 0);

        // SIGTERM ignored: the `Kill` ladder sends SIGKILL after kill_grace, and the group is reaped
        let stubborn =
            r#"trap '' TERM INT; read line; printf '{"t":"init"}\n'; while :; do sleep 1; done"#;
        let r = request_at(2, rig.clock.now_ms(), 60_000);
        let gate = r.gate.clone();
        let turn = r.turn;
        let stop = async {
            tokio::time::sleep(Duration::from_millis(500)).await;
            rig.m.interrupt(turn, InterruptKind::Kill).await
        };
        let (receipt, stopped) = tokio::join!(rig.m.execute(r.req, sh(stubborn), &sink), stop);
        assert_eq!(stopped, Ok(true));
        let receipt = receipt.unwrap();
        assert_eq!(
            receipt.end,
            TurnEnd::Interrupted {
                kind: InterruptKind::Kill
            }
        );
        assert_eq!(receipt.exit.and_then(|e| e.signal), Some(9));
        assert_eq!(gate.state(), GateState::Closed);
        assert_eq!(rig.m.busy_slots(), 0);
        assert!(rig.m.wait_idle(0).await);
    }

    #[tokio::test]
    async fn boot_reaper_stops_a_real_orphan_and_spares_a_stale_record() {
        let tmp = tempfile::tempdir().unwrap();
        let insp = OsProcessInspector::new();
        let child = TokioProcessSpawner
            .spawn(SpawnSpec {
                program: "/bin/sh".into(),
                args: vec!["-c".into(), "exec sleep 30".into()],
                env: std::collections::BTreeMap::new(),
                cwd: tmp.path().to_path_buf(),
                new_process_group: true,
                inherit_stdio: false,
            })
            .await
            .unwrap();
        let pid = child.pid.unwrap();
        let mut control = child.control;
        tokio::time::sleep(Duration::from_millis(100)).await;
        let identity = insp.identity(pid).await.unwrap().unwrap();
        let record = crate::cli::turn_dir::ChildPidRecord {
            pid,
            pgid: pid,
            spawned_at_ms: 1,
            boot_id: insp.boot_id().await.unwrap(),
            start_time: identity.start_time.clone(),
            exe: identity.exe.clone(),
            binary: "/bin/sh".into(),
        };
        let run = tmp.path().join("run");
        let fs = FsTurnDir;
        fs.create(&run.join("r/1-1-a")).await.unwrap();
        fs.write_private(&run.join("r/1-1-a/child.pid"), record.to_toml().as_bytes())
            .await
            .unwrap();
        let stale = crate::cli::turn_dir::ChildPidRecord {
            start_time: "Thu Jan  1 00:00:00 1970".into(),
            ..record.clone()
        };
        fs.create(&run.join("r/1-1-b")).await.unwrap();
        fs.write_private(&run.join("r/1-1-b/child.pid"), stale.to_toml().as_bytes())
            .await
            .unwrap();

        // `control` is not waited on until the reaper returns, so the SIGTERMed child is a zombie at the second
        // identity check: it must count as gone (no SIGKILL)
        let report = crate::cli::reaper::reap_orphans(&fs, &insp, &run, 300)
            .await
            .unwrap();
        assert_eq!(report.terminated, [pid]);
        assert!(report.killed.is_empty());
        assert_eq!(report.warnings.len(), 1);
        let exit = control.wait().await.unwrap();
        assert_eq!(exit.signal, Some(15));
        assert!(fs.child_pid_files(&run).await.unwrap().is_empty());
        // after the reap nothing is signalled any more
        control.signal_group(Signal::Kill).await.unwrap();
    }

    #[tokio::test]
    async fn inspector_counts_a_zombie_as_gone() {
        let tmp = tempfile::tempdir().unwrap();
        let insp = OsProcessInspector::new();
        let child = TokioProcessSpawner
            .spawn(SpawnSpec {
                program: "/bin/sh".into(),
                args: vec!["-c".into(), "exec sleep 30".into()],
                env: std::collections::BTreeMap::new(),
                cwd: tmp.path().to_path_buf(),
                new_process_group: true,
                inherit_stdio: false,
            })
            .await
            .unwrap();
        let pid = child.pid.unwrap();
        let mut control = child.control;
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert!(insp.identity(pid).await.unwrap().is_some());
        control.signal_group(Signal::Term).await.unwrap();
        // ended, not yet reaped (nothing waits on `control`): a zombie
        tokio::time::sleep(Duration::from_millis(200)).await;
        assert_eq!(insp.identity(pid).await.unwrap(), None);
        assert_eq!(control.wait().await.unwrap().signal, Some(15));
        assert_eq!(insp.identity(pid).await.unwrap(), None);
    }

    #[tokio::test]
    async fn inspector_reads_this_process_and_boot() {
        let insp = OsProcessInspector::new();
        let boot = insp.boot_id().await.unwrap();
        assert!(!boot.is_empty());
        if cfg!(target_os = "macos") {
            assert!(boot.starts_with("{ sec = ") && boot.ends_with('}'));
        }
        let me = insp.identity(std::process::id()).await.unwrap().unwrap();
        assert!(!me.start_time.is_empty());
        assert_eq!(
            insp.identity(u32::try_from(i32::MAX).unwrap())
                .await
                .unwrap(),
            None
        );
    }
}
