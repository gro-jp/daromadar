//! The OS seams of this crate (spec 05 §1, §3.2): the only module that spawns, signals, reads `/proc` or `sysctl`,
//! locks files or touches the filesystem. Each call of a method that `clippy.toml` disallows carries
//! `#[allow(clippy::disallowed_methods)]` and a `// SYSTEM:` comment. Only the composition roots construct these
//! types; everything else receives the ports. Files matching `src/system.rs` are measured in the merged coverage
//! report, not in the fast gate (spec 00 §9.2).
//!
//! - [`TokioProcessSpawner`]: the only `tokio::process::Command::new` call for vendor processes; the environment is
//!   cleared and replaced, the child leads a new process group, and process-group signals go through `rustix`'s safe
//!   wrappers.
//! - [`FsTurnDir`], [`FsProfileLocks`]: the two filesystem ports. No method reads a file under
//!   `<data>/providers/` (spec 14 INV-07).
//! - [`OsProcessInspector`]: on Linux the three `/proc` entries and nothing spawned; on macOS `/usr/sbin/sysctl` and
//!   `/bin/ps` under `TZ=UTC LC_ALL=C` (P-SYS-01, decision 81). A process that has ended but was not yet reaped by
//!   its parent (a zombie) counts as gone: the trait identifies a live process.
//! - [`resolve_binary`]: the vendor binary as the file itself, every symlink followed (§4.3).

use std::ffi::{OsStr, OsString};
use std::fs::{DirBuilder, OpenOptions, Permissions};
use std::io::{Read, Write};
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt};
use std::os::unix::process::ExitStatusExt;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use daromadar_types::paths::Os;
use sha2::Digest;

use crate::cli::turn_dir::{CHILD_PID, MAX_CHILD_PID_BYTES};
use crate::ports::{
    BinaryIdentity, ChildControl, EntryType, LockMode, ProcessIdentity, ProcessInspector,
    ProcessSpawner, ProfileLockGuard, ProfileLocks, Signal, SpawnError, SpawnSpec, SpawnedChild,
    TurnDir,
};
use crate::types::ExitInfo;

/// How long a `ps` or `sysctl` call may take.
const TOOL_TIMEOUT: Duration = Duration::from_secs(10);

async fn blocking<T: Send + 'static>(
    f: impl FnOnce() -> std::io::Result<T> + Send + 'static,
) -> std::io::Result<T> {
    tokio::task::spawn_blocking(f)
        .await
        .map_err(std::io::Error::other)?
}

#[allow(clippy::disallowed_methods)]
fn command(program: &Path) -> tokio::process::Command {
    // SYSTEM: the one place this crate builds a process: vendor CLIs through `TokioProcessSpawner`, `ps` and `sysctl`
    // through `OsProcessInspector`.
    tokio::process::Command::new(program)
}

fn rustix_signal(sig: Signal) -> rustix::process::Signal {
    match sig {
        Signal::Int => rustix::process::Signal::INT,
        Signal::Term => rustix::process::Signal::TERM,
        Signal::Kill => rustix::process::Signal::KILL,
    }
}

/// A pid that may be signalled: never 0 or 1 (`kill(0)` and `kill(-1)` address many processes).
fn signallable(pid: u32) -> std::io::Result<rustix::process::Pid> {
    i32::try_from(pid)
        .ok()
        .filter(|p| *p > 1)
        .and_then(rustix::process::Pid::from_raw)
        .ok_or_else(|| std::io::Error::from(std::io::ErrorKind::InvalidInput))
}

fn signal_group(pgid: u32, sig: Signal) -> std::io::Result<()> {
    rustix::process::kill_process_group(signallable(pgid)?, rustix_signal(sig))
        .map_err(std::io::Error::from)
}

/// Spawns vendor processes with `tokio::process` (§3.2).
#[derive(Clone, Copy, Debug, Default)]
pub struct TokioProcessSpawner;

#[async_trait::async_trait]
impl ProcessSpawner for TokioProcessSpawner {
    async fn spawn(&self, spec: SpawnSpec) -> Result<SpawnedChild, SpawnError> {
        let mut cmd = command(&spec.program);
        cmd.args(&spec.args)
            .env_clear()
            .envs(&spec.env)
            .current_dir(&spec.cwd)
            .kill_on_drop(true);
        if spec.new_process_group {
            cmd.process_group(0);
        }
        let io = || {
            if spec.inherit_stdio {
                Stdio::inherit()
            } else {
                Stdio::piped()
            }
        };
        cmd.stdin(io()).stdout(io()).stderr(io());
        let mut child = cmd.spawn().map_err(|e| SpawnError { kind: e.kind() })?;
        let pid = child.id();
        let stdin = child
            .stdin
            .take()
            .map(|s| Box::new(s) as Box<dyn tokio::io::AsyncWrite + Send + Unpin>);
        let stdout = child
            .stdout
            .take()
            .map(|s| Box::new(s) as Box<dyn tokio::io::AsyncRead + Send + Unpin>);
        let stderr = child
            .stderr
            .take()
            .map(|s| Box::new(s) as Box<dyn tokio::io::AsyncRead + Send + Unpin>);
        Ok(SpawnedChild {
            pid,
            stdin,
            stdout,
            stderr,
            control: Box::new(TokioChild {
                child,
                pid,
                group: spec.new_process_group,
                reaped: false,
            }),
        })
    }
}

/// One spawned process. After it was reaped nothing is signalled any more, because its pid could be reused.
#[derive(Debug)]
struct TokioChild {
    child: tokio::process::Child,
    pid: Option<u32>,
    group: bool,
    reaped: bool,
}

#[async_trait::async_trait]
impl ChildControl for TokioChild {
    async fn signal_group(&mut self, sig: Signal) -> std::io::Result<()> {
        let Some(pid) = self.pid.filter(|_| !self.reaped) else {
            return Ok(());
        };
        if self.group {
            signal_group(pid, sig)
        } else {
            rustix::process::kill_process(signallable(pid)?, rustix_signal(sig))
                .map_err(std::io::Error::from)
        }
    }

    async fn wait(&mut self) -> std::io::Result<ExitInfo> {
        let status = self.child.wait().await?;
        self.reaped = true;
        Ok(ExitInfo {
            code: status.code(),
            signal: status.signal(),
        })
    }
}

fn mkdir_0700(path: &Path, recursive: bool) -> std::io::Result<()> {
    DirBuilder::new()
        .recursive(recursive)
        .mode(0o700)
        .create(path)?;
    std::fs::set_permissions(path, Permissions::from_mode(0o700))
}

/// The turn dirs and profile roots on the real filesystem (§3.2). Blocking calls run on tokio's blocking pool.
#[derive(Clone, Copy, Debug, Default)]
pub struct FsTurnDir;

#[async_trait::async_trait]
impl TurnDir for FsTurnDir {
    async fn create(&self, path: &Path) -> std::io::Result<()> {
        let path = path.to_path_buf();
        blocking(move || {
            if let Some(parent) = path.parent().filter(|p| !p.exists()) {
                mkdir_0700(parent, true)?;
            }
            mkdir_0700(&path, false)
        })
        .await
    }

    async fn ensure_dir(&self, path: &Path) -> std::io::Result<()> {
        let path = path.to_path_buf();
        blocking(move || match std::fs::symlink_metadata(&path) {
            Ok(m) if m.file_type().is_dir() => {
                if m.mode() & 0o777 != 0o700 {
                    std::fs::set_permissions(&path, Permissions::from_mode(0o700))?;
                }
                Ok(())
            }
            Ok(_) => Err(std::io::Error::from(std::io::ErrorKind::NotADirectory)),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                if let Some(parent) = path.parent().filter(|p| !p.exists()) {
                    mkdir_0700(parent, true)?;
                }
                mkdir_0700(&path, false)
            }
            Err(e) => Err(e),
        })
        .await
    }

    async fn write_private(&self, path: &Path, bytes: &[u8]) -> std::io::Result<()> {
        let (path, bytes) = (path.to_path_buf(), bytes.to_vec());
        blocking(move || {
            let mut f = OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .open(&path)?;
            f.set_permissions(Permissions::from_mode(0o600))?;
            f.write_all(&bytes)
        })
        .await
    }

    async fn remove_all(&self, path: &Path) -> std::io::Result<()> {
        let path = path.to_path_buf();
        blocking(move || match std::fs::symlink_metadata(&path) {
            Ok(m) if m.file_type().is_dir() => std::fs::remove_dir_all(&path),
            Ok(_) => std::fs::remove_file(&path),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(e),
        })
        .await
    }

    async fn child_pid_files(&self, run_root: &Path) -> std::io::Result<Vec<(PathBuf, Vec<u8>)>> {
        let root = run_root.to_path_buf();
        blocking(move || {
            let mut found = Vec::new();
            for dir in subdirs(&root)? {
                collect_child_pid(&dir, &mut found)?;
                for inner in subdirs(&dir)? {
                    collect_child_pid(&inner, &mut found)?;
                }
            }
            found.sort();
            Ok(found)
        })
        .await
    }

    async fn codex_home_entries(
        &self,
        codex_home: &Path,
    ) -> std::io::Result<Vec<(OsString, EntryType)>> {
        let home = codex_home.to_path_buf();
        blocking(move || {
            let mut entries = Vec::new();
            for e in std::fs::read_dir(&home)? {
                let e = e?;
                let t = e.file_type()?;
                let ty = if t.is_symlink() {
                    EntryType::Symlink
                } else if t.is_dir() {
                    EntryType::Dir
                } else {
                    EntryType::File
                };
                entries.push((e.file_name(), ty));
            }
            entries.sort_by(|a, b| a.0.cmp(&b.0));
            Ok(entries)
        })
        .await
    }
}

/// The real directories directly below `dir` (symlinks are not followed); none when `dir` is missing.
fn subdirs(dir: &Path) -> std::io::Result<Vec<PathBuf>> {
    let entries = match std::fs::read_dir(dir) {
        Ok(e) => e,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(e),
    };
    let mut dirs = Vec::new();
    for e in entries {
        let e = e?;
        if e.file_type()?.is_dir() {
            dirs.push(e.path());
        }
    }
    Ok(dirs)
}

/// `dir/child.pid` when it is a regular file, its first 4097 bytes (one more than a record may have).
fn collect_child_pid(dir: &Path, found: &mut Vec<(PathBuf, Vec<u8>)>) -> std::io::Result<()> {
    let path = dir.join(CHILD_PID);
    match std::fs::symlink_metadata(&path) {
        Ok(m) if m.file_type().is_file() => {
            let mut bytes = Vec::new();
            std::fs::File::open(&path)?
                .take(MAX_CHILD_PID_BYTES as u64 + 1)
                .read_to_end(&mut bytes)?;
            found.push((path, bytes));
            Ok(())
        }
        Ok(_) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e),
    }
}

/// The profile locks on the real filesystem (§3.2): `flock` through `std::fs::File::try_lock_shared` and `try_lock`.
#[derive(Clone, Copy, Debug, Default)]
pub struct FsProfileLocks;

/// A held file lock; dropping it closes the file, which releases the lock.
#[derive(Debug)]
struct FsLockGuard(#[allow(dead_code)] std::fs::File);

impl ProfileLockGuard for FsLockGuard {}

#[async_trait::async_trait]
impl ProfileLocks for FsProfileLocks {
    async fn try_lock(
        &self,
        path: &Path,
        mode: LockMode,
    ) -> std::io::Result<Option<Box<dyn ProfileLockGuard>>> {
        let path = path.to_path_buf();
        blocking(move || {
            if let Some(parent) = path.parent().filter(|p| !p.exists()) {
                mkdir_0700(parent, true)?;
            }
            // Rust opens files with O_CLOEXEC, so a vendor child never inherits the lock.
            let file = OpenOptions::new()
                .read(true)
                .write(true)
                .create(true)
                .truncate(false)
                .mode(0o600)
                .open(&path)?;
            let locked = match mode {
                LockMode::Shared => file.try_lock_shared(),
                LockMode::Exclusive => file.try_lock(),
            };
            match locked {
                Ok(()) => Ok(Some(
                    Box::new(FsLockGuard(file)) as Box<dyn ProfileLockGuard>
                )),
                Err(std::fs::TryLockError::WouldBlock) => Ok(None),
                Err(std::fs::TryLockError::Error(e)) => Err(e),
            }
        })
        .await
    }
}

/// The `{ sec = N, usec = N }` part of `sysctl -n kern.boottime` (a local date follows it, P-SYS-01).
pub fn parse_boottime(text: &str) -> Option<String> {
    let start = text.find('{')?;
    let end = start + text[start..].find('}')?;
    let part = &text[start..=end];
    part.contains("sec =").then(|| part.to_owned())
}

/// Whether field 3 (`state`) of `/proc/<pid>/stat`, the first field after the last `)`, says the process has ended:
/// `Z` (zombie: ended, not yet reaped by its parent), `X` or `x` (dead), per proc(5). Such a process cannot be
/// signalled any more, and a later reading of the same pid could name another process.
pub fn proc_stat_has_ended(text: &str) -> bool {
    text.rfind(')')
        .and_then(|i| text[i + 1..].split_whitespace().next())
        .is_some_and(|state| matches!(state, "Z" | "X" | "x"))
}

/// Whether `ps -o stat=` says the process has ended: its first letter is `Z` for a zombie (ps(1) on macOS, "Marks a
/// dead process"; seen on this project's Intel Mac on 2026-12-23: `Z` and spaces, while `comm=` printed
/// `<defunct>` and `lstart=` still the start time).
pub fn ps_stat_has_ended(text: &str) -> bool {
    text.trim_start().starts_with('Z')
}

/// Field 22 (`starttime`) of `/proc/<pid>/stat`, counted after the last `)`, because field 2 is the command name in
/// parentheses and may contain spaces and parentheses itself (P-SYS-01).
pub fn parse_proc_stat_start_time(text: &str) -> Option<String> {
    let after = &text[text.rfind(')')? + 1..];
    // after the `)` come field 3 (state), 4, …; field 22 is the 20th of them
    let field = after.split_whitespace().nth(19)?;
    field
        .bytes()
        .all(|b| b.is_ascii_digit())
        .then(|| field.to_owned())
}

/// Process identities from the operating system (§3.2, decision 81).
#[derive(Clone, Copy, Debug)]
pub struct OsProcessInspector {
    os: Os,
}

impl Default for OsProcessInspector {
    fn default() -> OsProcessInspector {
        OsProcessInspector::new()
    }
}

impl OsProcessInspector {
    /// For the OS this binary was built for (macOS on any other target).
    pub fn new() -> OsProcessInspector {
        OsProcessInspector::for_os(Os::current().unwrap_or(Os::MacOs))
    }

    /// For `os`.
    pub fn for_os(os: Os) -> OsProcessInspector {
        OsProcessInspector { os }
    }

    /// Runs `program args` with only `TZ=UTC` and `LC_ALL=C`, so the owner's zone or locale cannot change the text
    /// (decision 78). `None` for a non-zero exit.
    async fn tool(program: &str, args: &[&str]) -> std::io::Result<Option<String>> {
        let mut cmd = command(Path::new(program));
        cmd.args(args)
            .env_clear()
            .env("TZ", "UTC")
            .env("LC_ALL", "C")
            .stdin(Stdio::null())
            .stderr(Stdio::null())
            .kill_on_drop(true);
        let out = tokio::time::timeout(TOOL_TIMEOUT, cmd.output())
            .await
            .map_err(|_| std::io::Error::from(std::io::ErrorKind::TimedOut))??;
        Ok(out
            .status
            .success()
            .then(|| String::from_utf8_lossy(&out.stdout).into_owned()))
    }
}

#[async_trait::async_trait]
impl ProcessInspector for OsProcessInspector {
    async fn boot_id(&self) -> std::io::Result<String> {
        let bad =
            || std::io::Error::new(std::io::ErrorKind::InvalidData, "unexpected boot id format");
        match self.os {
            Os::Linux => {
                let text =
                    blocking(|| std::fs::read_to_string("/proc/sys/kernel/random/boot_id")).await?;
                let id = text.trim();
                if id.is_empty() {
                    return Err(bad());
                }
                Ok(id.to_owned())
            }
            Os::MacOs => {
                let text = Self::tool("/usr/sbin/sysctl", &["-n", "kern.boottime"]).await?;
                text.as_deref().and_then(parse_boottime).ok_or_else(bad)
            }
        }
    }

    async fn identity(&self, pid: u32) -> std::io::Result<Option<ProcessIdentity>> {
        match self.os {
            Os::Linux => {
                let stat =
                    blocking(
                        move || match std::fs::read_to_string(format!("/proc/{pid}/stat")) {
                            Ok(t) => Ok(Some(t)),
                            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
                            Err(e) => Err(e),
                        },
                    )
                    .await?;
                // a zombie still has its `stat` entry and start time, but no `exe` link: it counts as gone
                let Some(start_time) = stat
                    .as_deref()
                    .filter(|t| !proc_stat_has_ended(t))
                    .and_then(parse_proc_stat_start_time)
                else {
                    return Ok(None);
                };
                let exe = blocking(move || Ok(std::fs::read_link(format!("/proc/{pid}/exe")).ok()))
                    .await?;
                Ok(Some(ProcessIdentity { start_time, exe }))
            }
            Os::MacOs => {
                let p = pid.to_string();
                let Some(start) = Self::tool("/bin/ps", &["-o", "lstart=", "-p", &p]).await? else {
                    return Ok(None);
                };
                let start_time = start.trim().to_owned();
                if start_time.is_empty() {
                    return Ok(None);
                }
                let comm = Self::tool("/bin/ps", &["-o", "comm=", "-p", &p]).await?;
                let exe = comm
                    .map(|c| c.trim().to_owned())
                    .filter(|c| !c.is_empty())
                    .map(PathBuf::from);
                // read last, so a process that ended during the two readings above counts as gone too; a zombie
                // keeps its start time, and only its `comm` (`<defunct>`) would tell otherwise
                let stat = Self::tool("/bin/ps", &["-o", "stat=", "-p", &p]).await?;
                if stat.as_deref().is_none_or(ps_stat_has_ended) {
                    return Ok(None);
                }
                Ok(Some(ProcessIdentity { start_time, exe }))
            }
        }
    }

    async fn signal_group(&self, pgid: u32, sig: Signal) -> std::io::Result<()> {
        signal_group(pgid, sig)
    }

    async fn binary_identity(&self, path: &Path) -> std::io::Result<BinaryIdentity> {
        let path = path.to_path_buf();
        blocking(move || {
            let mut f = std::fs::File::open(&path)?;
            let meta = f.metadata()?;
            let mut hasher = sha2::Sha256::new();
            let mut buf = vec![0u8; 64 * 1024];
            loop {
                let n = f.read(&mut buf)?;
                if n == 0 {
                    break;
                }
                hasher.update(&buf[..n]);
            }
            let mtime_ms = meta
                .mtime()
                .saturating_mul(1000)
                .saturating_add(meta.mtime_nsec() / 1_000_000);
            Ok(BinaryIdentity {
                size: meta.len(),
                mtime_ms,
                sha256: hasher.finalize().into(),
            })
        })
        .await
    }
}

/// The vendor binary to spawn (§4.3): the first candidate of [`crate::cli::binary::candidates`] that exists as an
/// executable regular file, with every symlink followed, so the spawn runs that file and a moved symlink shows up
/// as another resolved file. `None` when nothing resolves.
pub async fn resolve_binary(
    configured: &OsStr,
    default_name: &str,
    path_var: Option<&OsStr>,
) -> Option<PathBuf> {
    let candidates = crate::cli::binary::candidates(configured, default_name, path_var);
    blocking(move || {
        Ok(candidates.into_iter().find_map(|c| {
            let real = std::fs::canonicalize(&c).ok()?;
            let meta = std::fs::metadata(&real).ok()?;
            (meta.is_file() && meta.mode() & 0o111 != 0).then_some(real)
        }))
    })
    .await
    .ok()
    .flatten()
}

#[cfg(test)]
mod tests;
