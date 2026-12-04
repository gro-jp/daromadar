//! The boot reaper (spec 05 §4.4): at daemon start, before the router serves its first `route()` and before any
//! profile lock is taken, every `child.pid` left under `<data>/run/` is read and its process stopped, but only when
//! the record still names the same process.
//!
//! For each file ([`TurnDir::child_pid_files`]):
//! 1. a file that does not parse, or lacks `boot_id` or `start_time`, is deleted without a signal;
//! 2. another `boot_id` (the host rebooted): deleted without a signal;
//! 3. no process with the pid: deleted without a signal; a start time or executable that differs (the pid was
//!    reused): deleted without a signal, with `Warning{StalePidReused}`;
//! 4. on a full match: SIGTERM to the group, the identity checked again after `kill_grace`, SIGKILL to the group if
//!    the same process is still alive; then the file is deleted.
//!
//! This is the only code that signals an orphan (spec 12 §10.1 step 4). Every match is signalled first and the grace
//! waited once for all of them.

use std::path::{Path, PathBuf};
use std::time::Duration;

use super::turn_dir::ChildPidRecord;
use crate::events::WarningCode;
use crate::ports::{ProcessIdentity, ProcessInspector, Signal, TurnDir};

/// What the reaper did, for the daemon's log.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ReapReport {
    /// `child.pid` files deleted without a signal.
    pub deleted_unsignalled: Vec<PathBuf>,
    /// Groups that got SIGTERM.
    pub terminated: Vec<u32>,
    /// Groups that also got SIGKILL.
    pub killed: Vec<u32>,
    /// One `StalePidReused` per record whose pid now names another process.
    pub warnings: Vec<WarningCode>,
    /// Files that could not be deleted (their path; the I/O error kind).
    pub delete_errors: Vec<(PathBuf, std::io::ErrorKind)>,
    /// Records kept, unsignalled, because the process identity could not be read (the next start tries again).
    pub unchecked: Vec<(PathBuf, std::io::ErrorKind)>,
}

fn same_process(record: &ChildPidRecord, now: &ProcessIdentity) -> bool {
    let exe_matches = match (&record.exe, &now.exe) {
        (Some(a), Some(b)) => a == b,
        _ => true,
    };
    record.start_time.trim() == now.start_time.trim() && exe_matches
}

/// Runs the reaper over `run_root` (`<data>/run/`).
///
/// # Errors
///
/// The listing of `child.pid` files or the boot id could not be read; nothing was signalled then.
pub async fn reap_orphans(
    turn_dir: &dyn TurnDir,
    inspector: &dyn ProcessInspector,
    run_root: &Path,
    kill_grace_ms: u64,
) -> std::io::Result<ReapReport> {
    let files = turn_dir.child_pid_files(run_root).await?;
    let boot_id = inspector.boot_id().await?;
    let mut report = ReapReport::default();
    let mut matched: Vec<(PathBuf, ChildPidRecord)> = Vec::new();
    for (path, bytes) in files {
        let record = ChildPidRecord::parse(&bytes).filter(|r| r.boot_id.trim() == boot_id.trim());
        let identity = match &record {
            Some(r) => match inspector.identity(r.pid).await {
                Ok(identity) => identity,
                // not known to be gone: keep the record (step 3 deletes only when no process has the pid)
                Err(e) => {
                    report.unchecked.push((path, e.kind()));
                    continue;
                }
            },
            None => None,
        };
        match (record, identity) {
            (Some(r), Some(now)) if same_process(&r, &now) => matched.push((path, r)),
            (Some(_), Some(_)) => {
                report.warnings.push(WarningCode::StalePidReused);
                report.deleted_unsignalled.push(path);
            }
            _ => report.deleted_unsignalled.push(path),
        }
    }
    for (_, r) in &matched {
        let _ = inspector.signal_group(r.pgid, Signal::Term).await;
        report.terminated.push(r.pgid);
    }
    if !matched.is_empty() {
        tokio::time::sleep(Duration::from_millis(kill_grace_ms)).await;
    }
    let mut done = Vec::new();
    for (path, r) in matched {
        match inspector.identity(r.pid).await {
            Ok(Some(now)) if same_process(&r, &now) => {
                let _ = inspector.signal_group(r.pgid, Signal::Kill).await;
                report.killed.push(r.pgid);
                done.push(path);
            }
            Ok(_) => done.push(path),
            // unknown whether it is the same process: no SIGKILL, and the record stays for the next start
            Err(e) => report.unchecked.push((path, e.kind())),
        }
    }
    let to_delete = report.deleted_unsignalled.clone().into_iter().chain(done);
    for path in to_delete {
        if let Err(e) = turn_dir.remove_all(&path).await {
            report.delete_errors.push((path, e.kind()));
        }
    }
    Ok(report)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fakes::{FakeProcessInspector, MemTurnDir};

    const BOOT: &str = "{ sec = 100, usec = 7 }";

    fn record(pid: u32) -> ChildPidRecord {
        ChildPidRecord {
            pid,
            pgid: pid,
            spawned_at_ms: 1,
            boot_id: BOOT.into(),
            start_time: "Thu Jan  1 00:00:00 2026".into(),
            exe: Some("/bin/sh".into()),
            binary: "/v/claude".into(),
        }
    }

    fn identity(start: &str, exe: Option<&str>) -> ProcessIdentity {
        ProcessIdentity {
            start_time: start.into(),
            exe: exe.map(PathBuf::from),
        }
    }

    fn put(fs: &MemTurnDir, n: u32, bytes: &[u8]) -> PathBuf {
        let path = PathBuf::from(format!("/d/run/r/{n}-1-t/child.pid"));
        fs.put_file(&path, bytes);
        path
    }

    #[tokio::test(start_paused = true)]
    async fn table_of_cases() {
        let fs = MemTurnDir::new();
        let insp = FakeProcessInspector::new(BOOT);
        let rebooted = put(
            &fs,
            10,
            ChildPidRecord {
                boot_id: "other".into(),
                ..record(10)
            }
            .to_toml()
            .as_bytes(),
        );
        let gone = put(&fs, 11, record(11).to_toml().as_bytes());
        let reused = put(&fs, 12, record(12).to_toml().as_bytes());
        insp.set_process(12, identity("Fri Jan  2 00:00:00 2026", Some("/bin/sh")));
        let other_exe = put(&fs, 13, record(13).to_toml().as_bytes());
        insp.set_process(
            13,
            identity("Thu Jan  1 00:00:00 2026", Some("/usr/bin/python3")),
        );
        let garbage = put(&fs, 14, b"not toml at all");
        let old_format = put(&fs, 15, b"pid = 15\npgid = 15\n");
        let dies = put(&fs, 16, record(16).to_toml().as_bytes());
        insp.set_process(16, identity("Thu Jan  1 00:00:00 2026  ", Some("/bin/sh")));
        insp.dies_on(16, Signal::Term);
        let stubborn = put(&fs, 17, record(17).to_toml().as_bytes());
        insp.set_process(17, identity("Thu Jan  1 00:00:00 2026", None));
        let unreadable = put(&fs, 18, record(18).to_toml().as_bytes());
        insp.fail_identity(18);

        let start = tokio::time::Instant::now();
        let report = reap_orphans(&fs, &insp, Path::new("/d/run"), 5_000)
            .await
            .unwrap();
        let mut unsignalled = report.deleted_unsignalled.clone();
        unsignalled.sort();
        assert_eq!(
            unsignalled,
            [rebooted, gone, reused, other_exe, garbage, old_format]
        );
        assert_eq!(
            report.warnings,
            [WarningCode::StalePidReused, WarningCode::StalePidReused]
        );
        assert_eq!(report.terminated, [16, 17]);
        assert_eq!(report.killed, [17]);
        let signals = insp.signals();
        assert_eq!(
            signals
                .iter()
                .map(|s| (s.pgid, s.signal))
                .collect::<Vec<_>>(),
            [(16, Signal::Term), (17, Signal::Term), (17, Signal::Kill)]
        );
        assert_eq!(signals[2].at - start, Duration::from_millis(5_000));
        assert_eq!(
            fs.files_under(Path::new("/d/run")),
            std::slice::from_ref(&unreadable)
        );
        assert_eq!(report.unchecked, [(unreadable, std::io::ErrorKind::Other)]);
        assert!(report.delete_errors.is_empty());
        assert!(!fs.exists(&dies) && !fs.exists(&stubborn));
    }

    #[tokio::test(start_paused = true)]
    async fn a_failed_recheck_sends_no_sigkill_and_keeps_the_record() {
        let fs = MemTurnDir::new();
        let insp = FakeProcessInspector::new(BOOT);
        let path = put(&fs, 30, record(30).to_toml().as_bytes());
        insp.set_process(30, identity("Thu Jan  1 00:00:00 2026", Some("/bin/sh")));
        let probe = insp.clone();
        let fail_later = async {
            tokio::time::sleep(Duration::from_millis(1)).await;
            probe.fail_identity(30);
        };
        let (report, ()) = tokio::join!(
            reap_orphans(&fs, &insp, Path::new("/d/run"), 5_000),
            fail_later
        );
        let report = report.unwrap();
        assert_eq!(report.terminated, [30]);
        assert!(report.killed.is_empty());
        assert_eq!(
            report.unchecked,
            [(path.clone(), std::io::ErrorKind::Other)]
        );
        assert!(fs.exists(&path));
    }

    #[tokio::test(start_paused = true)]
    async fn nothing_to_reap_waits_for_nothing() {
        let fs = MemTurnDir::new();
        let insp = FakeProcessInspector::new(BOOT);
        let start = tokio::time::Instant::now();
        let report = reap_orphans(&fs, &insp, Path::new("/d/run"), 5_000)
            .await
            .unwrap();
        assert_eq!(report, ReapReport::default());
        assert_eq!(tokio::time::Instant::now(), start);
        insp.fail_boot_id();
        put(&fs, 20, record(20).to_toml().as_bytes());
        assert!(
            reap_orphans(&fs, &insp, Path::new("/d/run"), 5_000)
                .await
                .is_err()
        );
        assert!(insp.signals().is_empty());
    }
}
