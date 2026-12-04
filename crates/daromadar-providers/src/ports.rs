//! The process and filesystem ports of spec 05 §3.2 (determinism, CLAUDE.md rule 4).
//!
//! The harnesses spawn, signal, lock and touch files only through these traits. The real
//! implementations (`TokioProcessSpawner`, `FsTurnDir`, `FsProfileLocks`, `OsProcessInspector`) come
//! with the CLI machinery, in this crate's `system` module, the only one allowed to call the disallowed
//! methods; tests use in-memory doubles.
//!
//! `TurnDir` and `ProfileLocks` are the only filesystem traits. Neither has a method that reads file
//! contents under `<data>/providers/` (spec 14 decision 5b): daromadar creates profile roots but never
//! reads or copies a vendor profile file (INV-07).

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::fmt;
use std::path::{Path, PathBuf};

use tokio::io::{AsyncRead, AsyncWrite};

use crate::types::ExitInfo;

/// Spawns vendor processes.
#[async_trait::async_trait]
pub trait ProcessSpawner: Send + Sync {
    /// Spawns `spec`.
    async fn spawn(&self, spec: SpawnSpec) -> Result<SpawnedChild, SpawnError>;
}

/// What to spawn.
#[derive(Clone)]
pub struct SpawnSpec {
    /// Absolute, resolved at boot (§4.3).
    pub program: PathBuf,
    /// The arguments (never a credential, INV-19).
    pub args: Vec<OsString>,
    /// The COMPLETE environment; the spawner clears the inherited one first.
    pub env: BTreeMap<OsString, OsString>,
    /// The working directory.
    pub cwd: PathBuf,
    /// Always `true` for provider turns.
    pub new_process_group: bool,
    /// `true` only for `providers login` (interactive).
    pub inherit_stdio: bool,
}

impl fmt::Debug for SpawnSpec {
    /// Prints the environment's names only: a value may be a secret (`CLAUDE_CODE_OAUTH_TOKEN`, INV-02).
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SpawnSpec")
            .field("program", &self.program)
            .field("args", &self.args)
            .field("env_names", &self.env.keys().collect::<Vec<_>>())
            .field("cwd", &self.cwd)
            .field("new_process_group", &self.new_process_group)
            .field("inherit_stdio", &self.inherit_stdio)
            .finish()
    }
}

/// A spawned process.
pub struct SpawnedChild {
    /// Its pid, when the OS reported one.
    pub pid: Option<u32>,
    /// Its stdin (`None` with inherited stdio).
    pub stdin: Option<Box<dyn AsyncWrite + Send + Unpin>>,
    /// Its stdout.
    pub stdout: Option<Box<dyn AsyncRead + Send + Unpin>>,
    /// Its stderr.
    pub stderr: Option<Box<dyn AsyncRead + Send + Unpin>>,
    /// Signals and reaps the process group.
    pub control: Box<dyn ChildControl>,
}

impl fmt::Debug for SpawnedChild {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SpawnedChild")
            .field("pid", &self.pid)
            .field("stdin", &self.stdin.is_some())
            .field("stdout", &self.stdout.is_some())
            .field("stderr", &self.stderr.is_some())
            .finish_non_exhaustive()
    }
}

/// Signals and reaps one spawned process group.
#[async_trait::async_trait]
pub trait ChildControl: Send {
    /// Sends `sig` to the process group.
    async fn signal_group(&mut self, sig: Signal) -> std::io::Result<()>;
    /// Waits for the process to exit.
    async fn wait(&mut self) -> std::io::Result<ExitInfo>;
}

/// The signals a harness sends (§4.7).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Signal {
    /// SIGINT.
    Int,
    /// SIGTERM.
    Term,
    /// SIGKILL.
    Kill,
}

/// A failed spawn. Carries the I/O error kind only: no path, argument or environment value.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("spawn failed: {kind}")]
pub struct SpawnError {
    /// What went wrong.
    pub kind: std::io::ErrorKind,
}

/// The per-turn scratch directory and the profile roots.
#[async_trait::async_trait]
pub trait TurnDir: Send + Sync {
    /// Creates `path` with mode 0700; it must not exist.
    async fn create(&self, path: &Path) -> std::io::Result<()>;
    /// Creates `path` with mode 0700 if missing (profile roots).
    async fn ensure_dir(&self, path: &Path) -> std::io::Result<()>;
    /// Writes `bytes` to `path` with mode 0600.
    async fn write_private(&self, path: &Path, bytes: &[u8]) -> std::io::Result<()>;
    /// Removes `path` and everything below it.
    async fn remove_all(&self, path: &Path) -> std::io::Result<()>;
    /// Boot reaper only (§4.4): every `child.pid` below `run_root` (= `<data>/run/`) with its bytes, each
    /// at most 4 KiB.
    async fn child_pid_files(&self, run_root: &Path) -> std::io::Result<Vec<(PathBuf, Vec<u8>)>>;
    /// Codex self-test only (§6.1, §6.5): names and entry types of the direct entries of the codex profile
    /// home. Never opens, reads or follows an entry.
    async fn codex_home_entries(
        &self,
        codex_home: &Path,
    ) -> std::io::Result<Vec<(OsString, EntryType)>>;
}

/// The type of a directory entry.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum EntryType {
    /// A regular file.
    File,
    /// A directory.
    Dir,
    /// A symbolic link (never followed).
    Symlink,
}

/// The per-provider profile lock `<data>/run/provider-<name>.lock`, shared with `providers login` (§4.4
/// step 1, §14).
#[async_trait::async_trait]
pub trait ProfileLocks: Send + Sync {
    /// Creates the file 0600 if missing, opened `O_CLOEXEC`, then takes the lock without blocking.
    /// `Ok(None)` = held by someone else. Dropping the guard releases the lock.
    async fn try_lock(
        &self,
        path: &Path,
        mode: LockMode,
    ) -> std::io::Result<Option<Box<dyn ProfileLockGuard>>>;
}

/// How a profile lock is taken.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum LockMode {
    /// claude and agy turns, self-test commands and status probes.
    Shared,
    /// Every codex process and every `providers login`.
    Exclusive,
}

/// A held profile lock; dropping it releases the lock.
pub trait ProfileLockGuard: Send {}

/// Scrubs the raw vendor streams before they are written (§4.5). The daemon implements it over the
/// vault's stream scrubber, whose set already holds the turn's MCP token.
pub trait LogScrubber: Send + Sync {
    /// One scrubber per stream (stdout, stderr).
    fn open(&self) -> Box<dyn ChunkScrubber>;
}

/// Scrubs one stream.
pub trait ChunkScrubber: Send {
    /// The bytes that are safe to write now (a holdback covers a secret split across chunks).
    fn push(&mut self, chunk: &[u8]) -> Vec<u8>;
    /// Flushes the holdback at EOF.
    fn finish(self: Box<Self>) -> Vec<u8>;
}

/// Identifies a live process, so a recorded pid is never signalled after pid reuse (§4.4 boot reaper).
#[async_trait::async_trait]
pub trait ProcessInspector: Send + Sync {
    /// The current OS boot (Linux `boot_id`; macOS the `{ sec = N, usec = N }` part of `kern.boottime`).
    async fn boot_id(&self) -> std::io::Result<String>;
    /// `None` if no process with this pid exists.
    async fn identity(&self, pid: u32) -> std::io::Result<Option<ProcessIdentity>>;
    /// Sends `sig` to the process group `pgid`.
    async fn signal_group(&self, pgid: u32, sig: Signal) -> std::io::Result<()>;
    /// Size, mtime and SHA-256 of a resolved vendor binary (§4.3).
    async fn binary_identity(&self, path: &Path) -> std::io::Result<BinaryIdentity>;
}

/// What identifies a process across a pid's reuse.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProcessIdentity {
    /// Linux: field 22 of `/proc/<pid>/stat`; macOS: `ps -o lstart=` under `TZ=UTC LC_ALL=C`, trimmed.
    pub start_time: String,
    /// The executable (for a script, its interpreter on both systems).
    pub exe: Option<PathBuf>,
}

/// The identity of a resolved vendor binary (§4.3).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BinaryIdentity {
    /// Its size in bytes.
    pub size: u64,
    /// Its modification time.
    pub mtime_ms: i64,
    /// SHA-256 of its contents.
    pub sha256: [u8; 32],
}

/// Spawns a process with one secret in its environment, through the vault's env-var sink (spec 04
/// §11.1). Implemented by the daemon; nothing wires it before M4, because `auth = "oauth_token"` is
/// refused at load until then.
#[async_trait::async_trait]
pub trait EnvSecretSource: Send + Sync {
    /// Inside the sink's closure, adds `var` = the secret of `handle` (a `vault://` handle) to `spec`'s
    /// environment and calls `spawner.spawn(spec)`, so the value exists only there.
    async fn spawn_with_secret(
        &self,
        handle: &str,
        var: &'static str,
        spec: SpawnSpec,
        spawner: &dyn ProcessSpawner,
    ) -> Result<SpawnedChild, EnvSecretError>;
}

/// Why a secret-bearing spawn did not happen. Nothing was spawned in any case.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum EnvSecretError {
    /// The vault is sealed.
    #[error("vault sealed")]
    VaultSealed,
    /// The vault's use record could not be written (`vault_use_denied:audit_unavailable`).
    #[error("vault use denied: audit unavailable")]
    AuditUnavailable,
    /// The vault refused the use (a reason code only).
    #[error("vault use denied: {0}")]
    Denied(String),
    /// The spawn itself failed.
    #[error(transparent)]
    Spawn(SpawnError),
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn spawn_spec_debug_prints_no_env_value() {
        let spec = SpawnSpec {
            program: "/usr/bin/claude".into(),
            args: vec!["-p".into()],
            env: BTreeMap::from([("CLAUDE_CODE_OAUTH_TOKEN".into(), "sk-secret-value".into())]),
            cwd: "/tmp/t".into(),
            new_process_group: true,
            inherit_stdio: false,
        };
        let text = format!("{spec:?}");
        assert!(text.contains("CLAUDE_CODE_OAUTH_TOKEN"));
        assert!(!text.contains("sk-secret-value"));
    }

    #[test]
    fn errors_carry_no_detail_beyond_codes() {
        let e = SpawnError {
            kind: std::io::ErrorKind::NotFound,
        };
        assert_eq!(e.to_string(), "spawn failed: entity not found");
        assert_eq!(EnvSecretError::Spawn(e).to_string(), e.to_string());
        assert_eq!(
            EnvSecretError::AuditUnavailable.to_string(),
            "vault use denied: audit unavailable"
        );
        assert_eq!(
            EnvSecretError::Denied("pin_mismatch".into()).to_string(),
            "vault use denied: pin_mismatch"
        );
    }

    /// A process that has already exited.
    struct Exited;

    #[async_trait::async_trait]
    impl ChildControl for Exited {
        async fn signal_group(&mut self, _sig: Signal) -> std::io::Result<()> {
            Ok(())
        }
        async fn wait(&mut self) -> std::io::Result<ExitInfo> {
            Ok(ExitInfo {
                code: Some(0),
                signal: None,
            })
        }
    }

    #[test]
    fn spawned_child_debug_shows_which_pipes_exist() {
        let mut child = SpawnedChild {
            pid: Some(42),
            stdin: None,
            stdout: Some(Box::new(&b"out"[..])),
            stderr: None,
            control: Box::new(Exited),
        };
        let text = format!("{child:?}");
        assert!(text.contains("pid: Some(42)") && text.contains("stdout: true"));
        crate::contract::block_on(child.control.signal_group(Signal::Term)).unwrap();
        let exit = crate::contract::block_on(child.control.wait()).unwrap();
        assert_eq!(exit.code, Some(0));
    }
}
