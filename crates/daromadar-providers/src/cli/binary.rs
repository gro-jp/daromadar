//! Version and binary resolution (spec 05 §4.3).
//!
//! The harness spawns the resolved file itself, never a symlink: Claude's installer keeps one file per version and
//! moves `~/.local/bin/claude` between them, so a different resolved file is a version change whatever version it
//! prints (decision 76). Resolution reads the filesystem and therefore lives in the system module
//! (`system::resolve_binary`, which follows every symlink); this module holds the pure parts: the candidate list,
//! the change check on `(path, size, mtime)` and the `--version` read through the injected [`ProcessSpawner`].

use std::collections::BTreeMap;
use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};
use std::time::Duration;

use tokio::io::AsyncReadExt;

use crate::ports::{BinaryIdentity, ProcessSpawner, SpawnSpec};

/// The candidates for a configured binary, in order (§4.3): an absolute `configured` path alone; an empty one (or a
/// bare name) as `<name>` in each absolute directory of the daemon's `PATH`. A relative path with a `/` resolves to
/// nothing, because it would depend on the daemon's working directory.
pub fn candidates(
    configured: &OsStr,
    default_name: &str,
    path_var: Option<&OsStr>,
) -> Vec<PathBuf> {
    let name: &OsStr = if configured.is_empty() {
        OsStr::new(default_name)
    } else {
        configured
    };
    let p = Path::new(name);
    if p.is_absolute() {
        return vec![p.to_path_buf()];
    }
    if p.components().count() != 1 {
        return Vec::new();
    }
    let Some(path_var) = path_var else {
        return Vec::new();
    };
    std::env::split_paths(path_var)
        .filter(|dir| dir.is_absolute())
        .map(|dir| dir.join(p))
        .collect()
}

/// The resolved vendor binary as last checked (§4.3, §4.10's `binary_path`, `binary_sha256`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ResolvedBinary {
    /// The resolved file (every symlink followed).
    pub path: PathBuf,
    /// Its size, mtime and SHA-256.
    pub identity: BinaryIdentity,
}

impl ResolvedBinary {
    /// Whether a fresh check at `path` with `size` and `mtime_ms` needs the SHA-256 and version read again: another
    /// resolved file, or a changed size or mtime.
    pub fn changed(&self, path: &Path, size: u64, mtime_ms: i64) -> bool {
        self.path != path || self.identity.size != size || self.identity.mtime_ms != mtime_ms
    }

    /// Whether `other` is another binary than `self`: another file or other contents. Such a change is a version
    /// change (§4.10), whatever version the binary prints.
    pub fn is_other_binary(&self, other: &ResolvedBinary) -> bool {
        self.path != other.path || self.identity.sha256 != other.identity.sha256
    }
}

/// How long `<binary> --version` may run.
pub const VERSION_TIMEOUT_MS: u64 = 10_000;
/// The most output of `--version` that is read.
pub const VERSION_MAX_BYTES: u64 = 4096;

/// Why the version could not be read.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum VersionError {
    /// The spawn failed.
    #[error("version: spawn failed: {0}")]
    Spawn(std::io::ErrorKind),
    /// It did not exit within [`VERSION_TIMEOUT_MS`].
    #[error("version: no exit within the time limit")]
    Timeout,
    /// A non-zero exit, or output the parser does not accept.
    #[error("version: unexpected output")]
    Unparsed,
}

/// Runs `<binary> --version` with `env` (the child allowlist of §4.2) in `cwd` and returns what `parse` makes of its
/// standard output. The process leads its own group and is killed if it outlives [`VERSION_TIMEOUT_MS`].
///
/// # Errors
///
/// [`VersionError`].
pub async fn read_version(
    spawner: &dyn ProcessSpawner,
    binary: &Path,
    env: BTreeMap<OsString, OsString>,
    cwd: &Path,
    parse: fn(&str) -> Option<String>,
) -> Result<String, VersionError> {
    let spec = SpawnSpec {
        program: binary.to_path_buf(),
        args: vec![OsString::from("--version")],
        env,
        cwd: cwd.to_path_buf(),
        new_process_group: true,
        inherit_stdio: false,
    };
    let mut child = spawner
        .spawn(spec)
        .await
        .map_err(|e| VersionError::Spawn(e.kind))?;
    drop(child.stdin.take());
    let mut out = Vec::new();
    let (stdout, stderr) = (child.stdout.take(), child.stderr.take());
    // both pipes are drained to the end, so a long banner cannot block the child
    let read_out = async {
        if let Some(mut stdout) = stdout {
            let mut buf = [0u8; 4096];
            while let Ok(n @ 1..) = stdout.read(&mut buf).await {
                let room = usize::try_from(VERSION_MAX_BYTES)
                    .unwrap_or(usize::MAX)
                    .saturating_sub(out.len());
                out.extend_from_slice(&buf[..n.min(room)]);
            }
        }
    };
    let drain_err = async {
        if let Some(mut stderr) = stderr {
            let _ = tokio::io::copy(&mut stderr, &mut tokio::io::sink()).await;
        }
    };
    let run = async {
        tokio::join!(read_out, drain_err);
        child.control.wait().await
    };
    let exit = match tokio::time::timeout(Duration::from_millis(VERSION_TIMEOUT_MS), run).await {
        Ok(exit) => exit,
        Err(_) => {
            let _ = child.control.signal_group(crate::ports::Signal::Kill).await;
            let _ = child.control.wait().await;
            return Err(VersionError::Timeout);
        }
    };
    let ok = matches!(exit, Ok(crate::types::ExitInfo { code: Some(0), .. }));
    let text = String::from_utf8_lossy(&out);
    ok.then(|| parse(&text))
        .flatten()
        .ok_or(VersionError::Unparsed)
}

/// The first whitespace-separated token of the first line, if it starts with a digit: `2.1.332 (Claude Code)` →
/// `2.1.332`, `1.5.18` → `1.5.18`. Codex prints `codex-cli 0.172.0` and gets its own parser with its adapter (M6).
pub fn first_version_token(text: &str) -> Option<String> {
    let token = text.lines().next()?.split_whitespace().next()?;
    token
        .starts_with(|c: char| c.is_ascii_digit())
        .then(|| token.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fakes::{Script, ScriptedSpawner};

    #[test]
    fn candidates_follow_configured_then_path() {
        let path = OsStr::new("/a:rel:/b/");
        assert_eq!(
            candidates(OsStr::new(""), "claude", Some(path)),
            [PathBuf::from("/a/claude"), PathBuf::from("/b/claude")]
        );
        assert_eq!(
            candidates(OsStr::new("/opt/c"), "claude", Some(path)),
            [PathBuf::from("/opt/c")]
        );
        assert_eq!(
            candidates(OsStr::new("mine"), "claude", Some(path)),
            [PathBuf::from("/a/mine"), PathBuf::from("/b/mine")]
        );
        assert!(candidates(OsStr::new("bin/claude"), "claude", Some(path)).is_empty());
        assert!(candidates(OsStr::new(""), "claude", None).is_empty());
    }

    #[test]
    fn change_detection() {
        let id = |size, mtime_ms, b| BinaryIdentity {
            size,
            mtime_ms,
            sha256: [b; 32],
        };
        let a = ResolvedBinary {
            path: "/v/2.1.332".into(),
            identity: id(10, 5, 1),
        };
        assert!(!a.changed(Path::new("/v/2.1.332"), 10, 5));
        assert!(a.changed(Path::new("/v/2.1.333"), 10, 5));
        assert!(a.changed(Path::new("/v/2.1.332"), 11, 5));
        assert!(a.changed(Path::new("/v/2.1.332"), 10, 6));
        let same_bytes_other_file = ResolvedBinary {
            path: "/v/2.1.333".into(),
            identity: id(10, 5, 1),
        };
        assert!(a.is_other_binary(&same_bytes_other_file));
        let touched = ResolvedBinary {
            path: "/v/2.1.332".into(),
            identity: id(10, 9, 1),
        };
        assert!(!a.is_other_binary(&touched));
        let rebuilt = ResolvedBinary {
            path: "/v/2.1.332".into(),
            identity: id(10, 9, 2),
        };
        assert!(a.is_other_binary(&rebuilt));
    }

    #[test]
    fn version_token() {
        assert_eq!(
            first_version_token("2.1.332 (Claude Code)\n").as_deref(),
            Some("2.1.332")
        );
        assert_eq!(first_version_token("1.5.18").as_deref(), Some("1.5.18"));
        assert_eq!(first_version_token("codex-cli 0.172.0"), None);
        assert_eq!(first_version_token(""), None);
    }

    #[tokio::test(start_paused = true)]
    async fn reads_the_version_through_the_spawner() {
        let spawner = ScriptedSpawner::new();
        spawner.push(
            Script::new()
                .stdout(0, b"2.1.332 (Claude Code)\n")
                .exit(0, 0),
        );
        let v = read_version(
            &spawner,
            Path::new("/v/c"),
            BTreeMap::new(),
            Path::new("/"),
            first_version_token,
        )
        .await;
        assert_eq!(v.as_deref(), Ok("2.1.332"));
        let spec = &spawner.spawns()[0];
        assert_eq!(spec.args, [OsString::from("--version")]);
        assert!(spec.new_process_group && !spec.inherit_stdio);

        spawner.push(Script::new().stdout(0, b"garbage\n").exit(0, 0));
        let v = read_version(
            &spawner,
            Path::new("/v/c"),
            BTreeMap::new(),
            Path::new("/"),
            first_version_token,
        );
        assert_eq!(v.await, Err(VersionError::Unparsed));
        spawner.push(Script::new().stdout(0, b"2.1.332\n").exit(0, 1));
        let v = read_version(
            &spawner,
            Path::new("/v/c"),
            BTreeMap::new(),
            Path::new("/"),
            first_version_token,
        );
        assert_eq!(v.await, Err(VersionError::Unparsed));
    }

    #[tokio::test(start_paused = true)]
    async fn long_output_on_both_pipes_does_not_block_the_version_read() {
        let spawner = ScriptedSpawner::new();
        let mut out = b"2.1.332 (Claude Code)\n".to_vec();
        out.extend(std::iter::repeat_n(b'x', 200_000));
        spawner.push(
            Script::new()
                .stderr(0, &vec![b'w'; 200_000])
                .stdout(0, &out)
                .exit(0, 0),
        );
        let v = read_version(
            &spawner,
            Path::new("/v/c"),
            BTreeMap::new(),
            Path::new("/"),
            first_version_token,
        );
        assert_eq!(v.await.as_deref(), Ok("2.1.332"));
    }

    #[tokio::test(start_paused = true)]
    async fn version_spawn_failure_and_timeout() {
        let spawner = ScriptedSpawner::new();
        spawner.fail_next(std::io::ErrorKind::NotFound);
        let v = read_version(
            &spawner,
            Path::new("/v/c"),
            BTreeMap::new(),
            Path::new("/"),
            first_version_token,
        );
        assert_eq!(
            v.await,
            Err(VersionError::Spawn(std::io::ErrorKind::NotFound))
        );
        spawner.push(Script::new().hang());
        let v = read_version(
            &spawner,
            Path::new("/v/c"),
            BTreeMap::new(),
            Path::new("/"),
            first_version_token,
        );
        assert_eq!(v.await, Err(VersionError::Timeout));
        assert_eq!(
            spawner.signals().last().map(|s| s.signal),
            Some(crate::ports::Signal::Kill)
        );
        assert!(VersionError::Timeout.to_string().starts_with("version:"));
    }
}
