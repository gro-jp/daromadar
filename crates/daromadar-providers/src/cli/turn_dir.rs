//! The per-call scratch directory (spec 05 §4.1) and its `child.pid` record (§4.4 step 6).
//!
//! `<data>/run/<run_id>/<turn_no>-<attempt>-<turn_id>/` is created 0700 and empty, holds `tmp/` (the child's
//! `TMPDIR`) and the provider's generated files (0600), then `child.pid` (0600, TOML), and at the end the scrubbed
//! `stream.jsonl` and `stderr.log`. This crate removes the generated files (token-bearing first) and `child.pid` when
//! the child is reaped (§4.4 step 9); the directory itself and the two logs are removed by spec 12 §10.3's
//! `ScratchSweeper`, implemented by the daemon (`retention.run_scratch`).

use std::path::{Path, PathBuf};

use daromadar_types::{EpochMs, RunId, TurnId};
use serde::{Deserialize, Serialize};

/// The child's `TMPDIR`, below the turn dir.
pub const TMP_DIR: &str = "tmp";
/// The scrubbed stdout log.
pub const STREAM_LOG: &str = "stream.jsonl";
/// The scrubbed stderr log.
pub const STDERR_LOG: &str = "stderr.log";
/// The record the boot reaper reads (§4.4).
pub const CHILD_PID: &str = "child.pid";
/// The largest `child.pid` the reaper accepts.
pub const MAX_CHILD_PID_BYTES: usize = 4096;

/// `<data>/run/<run_id>/<turn_no>-<attempt>-<turn_id>/` (§4.1). The `turn_id` makes every path unique, also for two
/// auxiliary calls (`attempt = 0`) of one turn.
pub fn scratch_dir(
    data_dir: &Path,
    run_id: RunId,
    turn_no: u32,
    attempt: u32,
    turn_id: TurnId,
) -> PathBuf {
    data_dir
        .join("run")
        .join(run_id.to_string())
        .join(format!("{turn_no}-{attempt}-{turn_id}"))
}

/// One file a provider writes into the turn dir before the spawn (§5.3, §6.1, §7.3), mode 0600.
#[derive(Clone, PartialEq, Eq)]
pub struct GeneratedFile {
    /// A single path component (no `/`, not `.` or `..`).
    pub name: String,
    /// The contents (may hold the per-turn bearer token).
    pub bytes: Vec<u8>,
    /// Holds the per-turn token (`mcp.json`): removed first at the end.
    pub token_bearing: bool,
}

impl std::fmt::Debug for GeneratedFile {
    /// Never prints the contents, which may hold the per-turn token (INV-02).
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("GeneratedFile")
            .field("name", &self.name)
            .field("len", &self.bytes.len())
            .field("token_bearing", &self.token_bearing)
            .finish()
    }
}

impl GeneratedFile {
    /// Whether `name` is a plain file name inside the turn dir.
    pub fn name_is_valid(&self) -> bool {
        let n = self.name.as_str();
        !n.is_empty()
            && n != "."
            && n != ".."
            && !n.contains('/')
            && !n.contains('\0')
            && ![TMP_DIR, STREAM_LOG, STDERR_LOG, CHILD_PID].contains(&n)
    }
}

/// `<turn-dir>/child.pid` (§4.4 step 6): what identifies the spawned process, so the boot reaper never signals a pid
/// that was reused (§4.4 boot reaper).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ChildPidRecord {
    /// The child's pid.
    pub pid: u32,
    /// Its process group (equal to `pid`: every provider process leads its own group).
    pub pgid: u32,
    /// When it was spawned.
    pub spawned_at_ms: EpochMs,
    /// The boot it was spawned in ([`crate::ports::ProcessInspector::boot_id`]).
    pub boot_id: String,
    /// Its start time ([`crate::ports::ProcessIdentity::start_time`]).
    pub start_time: String,
    /// Its executable as read for the child (a script's interpreter).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exe: Option<PathBuf>,
    /// The resolved vendor binary (§4.3).
    pub binary: PathBuf,
}

impl ChildPidRecord {
    /// The TOML text written to the file.
    pub fn to_toml(&self) -> String {
        // A struct of plain fields always serializes; the fallback is unreachable in practice and still parses as
        // nothing, so the reaper would delete it without signalling.
        toml::to_string(self).unwrap_or_default()
    }

    /// Parses a record; `None` for anything the reaper must delete without signalling (§4.4 boot reaper step 1):
    /// too long, not UTF-8, not this format, an empty `boot_id` or `start_time`, or a `pgid` that is not the `pid`
    /// or would address every process (`0`, `1`).
    pub fn parse(bytes: &[u8]) -> Option<ChildPidRecord> {
        if bytes.len() > MAX_CHILD_PID_BYTES {
            return None;
        }
        let text = std::str::from_utf8(bytes).ok()?;
        let r: ChildPidRecord = toml::from_str(text).ok()?;
        let sane = r.pgid == r.pid
            && r.pid > 1
            && i32::try_from(r.pid).is_ok()
            && !r.boot_id.trim().is_empty()
            && !r.start_time.trim().is_empty();
        sane.then_some(r)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn record() -> ChildPidRecord {
        ChildPidRecord {
            pid: 4242,
            pgid: 4242,
            spawned_at_ms: 1_767_225_600_000,
            boot_id: "{ sec = 1, usec = 2 }".into(),
            start_time: "Thu Jan  1 00:00:00 2026".into(),
            exe: Some("/bin/sh".into()),
            binary: "/v/claude".into(),
        }
    }

    #[test]
    fn scratch_dir_names_every_part() {
        let run = RunId::from(uuid::Uuid::from_u128(1));
        let a = TurnId::from(uuid::Uuid::from_u128(2));
        let b = TurnId::from(uuid::Uuid::from_u128(3));
        let p = scratch_dir(Path::new("/d"), run, 4, 0, a);
        assert_eq!(
            p,
            Path::new(
                "/d/run/00000000-0000-0000-0000-000000000001/4-0-00000000-0000-0000-0000-000000000002"
            )
        );
        assert_ne!(p, scratch_dir(Path::new("/d"), run, 4, 0, b));
    }

    #[test]
    fn child_pid_round_trips_and_rejects_bad_records() {
        let r = record();
        let text = r.to_toml();
        assert_eq!(ChildPidRecord::parse(text.as_bytes()), Some(r.clone()));
        let no_exe = ChildPidRecord {
            exe: None,
            ..r.clone()
        };
        assert_eq!(
            ChildPidRecord::parse(no_exe.to_toml().as_bytes()),
            Some(no_exe)
        );
        for bad in [
            ChildPidRecord {
                pgid: 1,
                ..r.clone()
            },
            ChildPidRecord {
                pid: 1,
                pgid: 1,
                ..r.clone()
            },
            ChildPidRecord {
                pid: 0,
                pgid: 0,
                ..r.clone()
            },
            ChildPidRecord {
                pid: u32::MAX,
                pgid: u32::MAX,
                ..r.clone()
            },
            ChildPidRecord {
                boot_id: " ".into(),
                ..r.clone()
            },
            ChildPidRecord {
                start_time: String::new(),
                ..r.clone()
            },
        ] {
            assert_eq!(
                ChildPidRecord::parse(bad.to_toml().as_bytes()),
                None,
                "{bad:?}"
            );
        }
        assert_eq!(ChildPidRecord::parse(b"pid = 1\n"), None);
        assert_eq!(ChildPidRecord::parse(&[0xff, 0xfe]), None);
        let mut long = text.into_bytes();
        long.resize(MAX_CHILD_PID_BYTES + 1, b'\n');
        assert_eq!(ChildPidRecord::parse(&long), None);
        let extra = format!("{}old = 1\n", r.to_toml());
        assert_eq!(ChildPidRecord::parse(extra.as_bytes()), None);
    }

    #[test]
    fn generated_files_hide_contents_and_check_names() {
        let f = |name: &str, token| GeneratedFile {
            name: name.into(),
            bytes: b"Bearer dmcp_secret".to_vec(),
            token_bearing: token,
        };
        let text = format!("{:?}", f("mcp.json", true));
        assert!(text.contains("mcp.json") && !text.contains("dmcp_secret"));
        for bad in [
            "",
            ".",
            "..",
            "a/b",
            "tmp",
            "child.pid",
            "stream.jsonl",
            "stderr.log",
            "a\0",
        ] {
            assert!(!f(bad, false).name_is_valid(), "{bad:?}");
        }
        assert!(f("mcp.json", true).name_is_valid());
    }
}
