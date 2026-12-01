//! How a variant ends: the CLI exits while something else keeps its pipes open, and what is still in
//! those pipes. Fake children here; real `/bin/sh` children in [`slow`]. Never a vendor CLI.

use std::fs;

use super::flow_tests::{Env, FakeServer, TOOL_USE, exit, init_line, result_line_json, run_one};
use super::spawn::fake::{FakeChild, FakeRecord, FakeSpawner};
use super::*;

/// Runs `probe` with these children and returns its run, the notes in `exit.toml` of the first variant
/// and what happened to the children.
fn run(
    name: &str,
    probe: &str,
    server: &FakeServer,
    children: Vec<FakeChild>,
) -> (ProbeRun, String, FakeRecord) {
    let env = Env::new(name);
    let mut spawner = FakeSpawner::new(children);
    let run = run_one(&env, probe, &mut spawner, server, &BTreeMap::new()).unwrap();
    let first = run.raw_dir.join(&run.captures[0].variant).join("exit.toml");
    (run, fs::read_to_string(first).unwrap(), spawner.snapshot())
}

/// A CLI that prints init, reads the prompt, prints `more` and exits with `code`, while a process it
/// started keeps stdout open.
fn leaves_a_helper(more: &[&str], code: i32) -> FakeChild {
    let mut stdout = vec![init_line("s", "/x", true)];
    stdout.extend(more.iter().map(|l| (*l).to_owned()));
    FakeChild {
        wait_for_stdin_before: Some(1),
        stdout,
        exit: exit(code),
        stdout_held: true,
        survivors: true,
        ..FakeChild::default()
    }
}

#[test]
fn pc_2_reruns_after_a_startup_failure_that_leaves_a_helper_on_stdout() {
    let failed = FakeChild {
        stderr: "error: initialize_not_first\n".into(),
        exit: exit(1),
        stdout_held: true,
        survivors: true,
        ..FakeChild::default()
    };
    let children = vec![failed, super::flow_tests::turn_child("s")];
    let (run, notes, record) = run("exit-pc2", "PC-2", &FakeServer::new(), children);
    let first = &run.captures[0];
    assert!(
        !first.timed_out,
        "it ended by itself, it did not time out: {notes}"
    );
    assert!(startup_failed(first));
    assert_eq!(first.exit, exit(1));
    assert!(first.stdin.is_empty(), "no prompt for a CLI that is gone");
    assert_eq!(first.timings.exit_before_stdin_close, Some(true));
    assert!(record.signals.is_empty(), "{:?}", record.signals);
    assert_eq!(record.group_kills, [0, 1], "the leftover group was stopped");
    assert!(notes.contains("exited before system/init"), "{notes}");
    assert_eq!(run.captures.len(), 2, "the rerun");
}

#[test]
fn a_turn_ends_when_the_cli_exits_whoever_holds_its_stdout() {
    for escaped in [false, true] {
        let child = FakeChild {
            holder_escaped: escaped,
            ..leaves_a_helper(&[TOOL_USE], 3)
        };
        let (run, notes, record) = run("exit-turn", "PC-13", &FakeServer::new(), vec![child]);
        let c = &run.captures[0];
        assert!(c.timings.prompt_written_ms.is_some());
        assert!(!c.timed_out && c.signals.is_empty(), "{notes}");
        assert_eq!(c.exit, exit(3));
        assert_eq!(c.timings.exit_before_stdin_close, Some(true));
        assert!(notes.contains("exited before a result"), "{notes}");
        assert_eq!(record.group_kills, [0]);
        assert_eq!(notes.contains("stdout was still open"), escaped, "{notes}");
    }
}

#[test]
fn output_written_just_before_the_exit_is_read() {
    let mut child = leaves_a_helper(&[TOOL_USE], 0);
    child.before_exit = vec![TOOL_USE.to_owned(), result_line_json("s")];
    let (run, notes, _) = run("exit-late", "PC-13", &FakeServer::new(), vec![child]);
    let c = &run.captures[0];
    assert!(c.timings.result_ms.is_some(), "{notes}");
    assert_eq!(c.timings.result_before_stdin_close, Some(true));
    assert_eq!(c.stdout.last().unwrap(), &result_line_json("s"));
    assert!(!c.timed_out, "{notes}");
    assert!(!notes.contains("before a result"), "{notes}");
}

/// Runs `probe` against a CLI that is gone before its prompt could be written: its init was still in the
/// pipe, or had been read already.
fn writes_no_prompt(probe: &str) {
    let late = FakeChild {
        exit: exit(1),
        before_exit: vec![init_line("s", "/x", true)],
        stdout_held: true,
        ..FakeChild::default()
    };
    let early = FakeChild {
        stdout: vec![init_line("s", "/x", true)],
        exit: exit(1),
        stdout_held: true,
        ..FakeChild::default()
    };
    for child in [late, early] {
        let children = vec![child.clone(), child];
        let name = format!("exit-dead-{probe}");
        let (run, notes, record) = run(&name, probe, &FakeServer::new(), children);
        let c = &run.captures[0];
        assert!(c.timings.init_ms.is_some(), "{notes}");
        assert!(record.stdin.is_empty(), "{:?}", record.stdin);
        assert!(!c.timed_out && c.signals.is_empty(), "{notes}");
        assert!(notes.contains("no prompt written"), "{notes}");
    }
}

#[test]
fn no_prompt_is_written_for_a_cli_that_has_exited() {
    writes_no_prompt("PC-13");
}

/// Runs PC-10 against a CLI that exits by itself in the middle of its turn.
fn sends_no_signal(name: &str, server: &FakeServer, note: &str) {
    let child = leaves_a_helper(&[TOOL_USE], 1);
    let (run, notes, record) = run(name, "PC-10", server, vec![child.clone(), child]);
    for c in &run.captures {
        assert!(c.signals.is_empty(), "{}: {notes}", c.variant);
        assert!(!c.timed_out, "{}: {notes}", c.variant);
        assert_eq!(c.exit, exit(1), "{}", c.variant);
    }
    assert!(record.signals.is_empty());
    assert_eq!(record.group_kills, [0, 1]);
    assert!(notes.contains(note), "{notes}");
}

#[test]
fn pc_10_sends_no_signal_to_a_cli_that_ended_before_the_call() {
    let note = "exited before any probe_sleep call";
    sends_no_signal("exit-pc10-call", &FakeServer::new(), note);
}

#[test]
fn pc_10_sends_no_signal_to_a_cli_that_ended_between_the_call_and_the_signal() {
    let server = FakeServer::with_tool_call("probe_sleep");
    sends_no_signal("exit-pc10-delay", &server, "exited before SIGINT");
}

#[test]
fn pc_10_reads_a_result_that_arrives_with_the_exit() {
    let mut child = leaves_a_helper(&[TOOL_USE], 1);
    child.before_exit = vec![result_line_json("s")];
    let (run, notes, _) = run(
        "exit-pc10-result",
        "PC-10",
        &FakeServer::new(),
        vec![child.clone(), child],
    );
    let c = &run.captures[0];
    assert!(c.timings.result_ms.is_some() && !c.timed_out, "{notes}");
    assert!(
        notes.contains("result arrived before any probe_sleep call"),
        "{notes}"
    );
}

#[test]
fn an_init_only_variant_ends_with_the_cli() {
    let child = FakeChild {
        stderr: "error: synthetic\n".into(),
        exit: exit(1),
        stdout_held: true,
        ..FakeChild::default()
    };
    let (run, notes, record) = run("exit-init", "PR-16-01b", &FakeServer::new(), vec![child]);
    let c = &run.captures[0];
    assert!(!c.timed_out && record.signals.is_empty(), "{notes}");
    assert_eq!(c.exit, exit(1));
}

#[test]
fn a_cli_that_exited_is_not_said_to_have_been_observed() {
    // PM-2 watches the CLI for 15 s after init. There was no init here, and nothing to watch.
    let child = FakeChild {
        exit: exit(1),
        stdout_held: true,
        holder_escaped: true,
        ..FakeChild::default()
    };
    let children = vec![child.clone(), child];
    let (run, notes, record) = run("exit-pm2", "PM-2", &FakeServer::new(), children);
    assert!(!notes.contains("observed for"), "{notes}");
    assert!(notes.contains("exited before system/init"), "{notes}");
    assert!(record.signals.is_empty() && !run.captures[0].timed_out);
}

#[test]
fn a_child_that_cannot_be_reaped_leaves_a_record_with_a_gap() {
    let child = FakeChild {
        stdout: vec![init_line("s", "/x", true), TOOL_USE.to_owned()],
        wait_for_signal_before: Some(1),
        ignores_term: true,
        ignores_kill: true,
        ..FakeChild::default()
    };
    let (run, notes, record) = run("exit-stuck", "PR-16-01b", &FakeServer::new(), vec![child]);
    let c = &run.captures[0];
    assert_eq!(c.exit, None);
    assert_eq!(record.signals, [(0, Signal::Term), (0, Signal::Kill)]);
    assert!(c.incomplete[0].contains("not reaped"), "{notes}");
}

#[test]
fn stderr_that_arrives_after_the_exit_is_kept() {
    let child = FakeChild {
        stderr: "warn: one\n".into(),
        stderr_late: "error: two\n".into(),
        ..super::flow_tests::turn_child("s")
    };
    let (run, _, _) = run("exit-stderr", "PC-13", &FakeServer::new(), vec![child]);
    assert_eq!(run.captures[0].stderr, "warn: one\nerror: two\n");
}

#[test]
fn a_token_that_arrives_in_two_pieces_on_stderr_is_scrubbed() {
    let server = FakeServer::with_tool_call("probe_sleep");
    let token = server.token.expose().to_owned();
    let child = || FakeChild {
        stdout: vec![init_line("s", "/x", true), TOOL_USE.to_owned()],
        wait_for_stdin_before: Some(1),
        wait_for_signal_before: Some(2),
        stderr: format!("debug {}", &token[..20]),
        stderr_late: format!("{}\n", &token[20..]),
        ..FakeChild::default()
    };
    let env = Env::new("exit-split-token");
    let mut spawner = FakeSpawner::new(vec![child(), child()]);
    let run = run_one(&env, "PC-10", &mut spawner, &server, &BTreeMap::new()).unwrap();
    assert!(
        !Env::all_text(&run.raw_dir).contains(&token),
        "the token in the raw directory"
    );
    for c in &run.captures {
        assert_eq!(c.stderr, "debug REDACTED\n", "{}", c.variant);
    }
}

#[test]
fn stderr_is_scrubbed_as_a_whole_however_often_it_is_looked_at() {
    let mut spawner = FakeSpawner::new(vec![FakeChild {
        stderr: "a dmcp_sec".into(),
        stderr_late: "ret b\n".into(),
        stdout_held: true,
        holder_escaped: true,
        ..FakeChild::default()
    }]);
    let mut driver = driver_of(&mut spawner, "dmcp_secret");
    driver.drain();
    assert_eq!(driver.stderr, "a dmcp_sec");
    driver.drain();
    assert_eq!(driver.stderr, "a REDACTED b\n");
    let notes = driver.notes.join("; ");
    assert_eq!(notes.matches("stderr was still open").count(), 1, "{notes}");
    assert_eq!(notes.matches("stdout was still open").count(), 1, "{notes}");
}

/// A driver of the spawner's next child.
fn driver_of(spawner: &mut FakeSpawner, secret: &str) -> Driver {
    let child = spawner
        .spawn(&SpawnSpec {
            program: PathBuf::from("/fake"),
            args: Vec::new(),
            env: BTreeMap::new(),
            cwd: PathBuf::from("/"),
        })
        .unwrap();
    Driver::new(child, vec![secret.to_owned()], 0, Interrupt::default())
}

#[test]
fn no_prompt_is_written_once_stdout_is_closed() {
    // Nothing could be read of the turn that it would start.
    let mut spawner = FakeSpawner::new(vec![FakeChild::default()]);
    let mut driver = driver_of(&mut spawner, "");
    assert_eq!(driver.read_until(POLL_SLICE, is_init).unwrap(), Waited::Eof);
    assert!(!driver.write_prompt("p\n").unwrap());
    assert!(spawner.snapshot().stdin.is_empty());
    assert!(driver.notes[0].contains("stdout is closed"));
}

/// Real children: `/bin/sh` scripts. No assertion depends on how fast the machine is: a driver that hangs
/// is stopped by [`watchdog`], and the test then fails on what the driver recorded.
mod slow {
    use std::process::Command;
    use std::sync::mpsc;

    #[test]
    fn pc_10_writes_no_prompt_for_a_cli_that_has_exited() {
        writes_no_prompt("PC-10");
    }

    use super::super::spawn::SystemSpawner;
    use super::*;

    /// Stops a driver that hangs, long before its 15 min wait ends. Dropping the sender ends the thread.
    fn watchdog(interrupt: &Interrupt) -> mpsc::Sender<()> {
        let (alive, watch) = mpsc::channel::<()>();
        let interrupt = interrupt.clone();
        std::thread::spawn(move || {
            if watch.recv_timeout(Duration::from_secs(120)) == Err(mpsc::RecvTimeoutError::Timeout)
            {
                interrupt.request();
            }
        });
        alive
    }

    fn sh(script: &str) -> SpawnSpec {
        SpawnSpec {
            program: PathBuf::from("/bin/sh"),
            args: vec!["-c".to_owned(), script.to_owned()],
            env: BTreeMap::from([("PATH".to_owned(), "/usr/bin:/bin".to_owned())]),
            cwd: std::env::temp_dir(),
        }
    }

    /// Whether a process with this pid runs (zombies do not count).
    fn running(pid: &str) -> bool {
        let out = Command::new("/bin/ps")
            .args(["-o", "stat=", "-p", pid])
            .output()
            .unwrap();
        let stat = String::from_utf8_lossy(&out.stdout).trim().to_owned();
        !stat.is_empty() && !stat.starts_with('Z')
    }

    fn gone(pid: &str) -> bool {
        let deadline = Instant::now() + Duration::from_secs(60);
        while running(pid) {
            if Instant::now() >= deadline {
                return false;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        true
    }

    /// A turn of a CLI that prints init and its helper's pid, reads the prompt, prints one more line and
    /// exits with 3. `helper` runs in its process group, with its stdout and stderr.
    fn turn_with_helper(helper: &str) -> (Driver, String) {
        let init = init_line("s", "/x", true);
        let script = format!(
            "printf '%s\\n' '{init}'; read -r line; ({helper}) & echo $!; printf '%s\\n' '{TOOL_USE}'; exit 3"
        );
        let interrupt = Interrupt::default();
        let _alive = watchdog(&interrupt);
        let child = SystemSpawner.spawn(&sh(&script)).unwrap();
        let mut driver = Driver::new(child, Vec::new(), 0, interrupt);
        if let Err(err) = driver.turn("{\"type\":\"user\"}\n", None, Duration::ZERO) {
            driver.abort(&err);
        }
        let pid = driver.stdout[1].clone();
        (driver, pid)
    }

    #[test]
    fn a_helper_that_holds_the_pipes_does_not_keep_the_turn_open() {
        // One that is silent, and one that never stops printing.
        for helper in [
            "exec /bin/sleep 600",
            "while :; do echo noise; /bin/sleep 0.05; done",
        ] {
            let (driver, pid) = turn_with_helper(helper);
            let notes = driver.notes.join("; ");
            assert!(!driver.timed_out, "{helper}: {notes}");
            assert!(driver.signals.is_empty(), "{helper}: {notes}");
            assert_eq!(driver.exit, exit(3), "{helper}: {notes}");
            assert!(driver.timings.prompt_written_ms.is_some(), "{helper}");
            assert!(
                driver.stdout.iter().any(|l| l == TOOL_USE),
                "the last line before the exit: {:?}",
                driver.stdout
            );
            assert!(notes.contains("exited before a result"), "{notes}");
            assert!(gone(&pid), "{helper}: the leftover group was stopped");
        }
    }
}
