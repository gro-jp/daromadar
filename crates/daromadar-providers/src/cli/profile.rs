//! Profile directories and the profile lock (spec 05 §4.1, §4.4 step 1).
//!
//! Each vendor CLI runs from a dedicated profile under `<data>/providers/<name>/`, pointed at by one vendor variable.
//! daromadar creates the profile root and that directory (0700, [`ensure_profile_dirs`], through
//! [`TurnDir::ensure_dir`]) and passes the variable; it never reads, copies or writes a file inside them (spec 14
//! INV-07). Until `m6-router` builds `providers login`, `daromadar init` creates the claude directories (§14.5).

use std::path::{Path, PathBuf};

use daromadar_types::ProviderId;

use crate::ports::{LockMode, TurnDir};

/// The profile of one vendor CLI (§4.1's table).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProfileLayout {
    /// `<data>/providers/<name>/`, equal to `daromadar_types::paths::Dirs::provider_dir`.
    pub root: PathBuf,
    /// The directory the vendor variable points at: claude `<root>/config`, codex and agy `<root>/home`.
    pub vendor_dir: PathBuf,
    /// The vendor variable: `CLAUDE_CONFIG_DIR`, `CODEX_HOME` or (agy, P-AG-01) `HOME`.
    pub vendor_var: &'static str,
}

impl ProfileLayout {
    /// The layout of `provider` below `data_dir`; `None` for an `api:*` provider, which has no profile.
    pub fn of(data_dir: &Path, provider: &ProviderId) -> Option<ProfileLayout> {
        let (sub, vendor_var) = match provider.as_str() {
            daromadar_types::provider::CLAUDE => ("config", "CLAUDE_CONFIG_DIR"),
            daromadar_types::provider::CODEX => ("home", "CODEX_HOME"),
            daromadar_types::provider::AGY => ("home", "HOME"),
            _ => return None,
        };
        let root = data_dir.join("providers").join(provider.as_str());
        Some(ProfileLayout {
            vendor_dir: root.join(sub),
            root,
            vendor_var,
        })
    }

    /// The vendor variable and its value, for the child environment (§4.2 "provider-specific").
    pub fn env_entry(&self) -> (&'static str, &Path) {
        (self.vendor_var, &self.vendor_dir)
    }
}

/// Creates the profile root and its vendor directory, 0700 each, through [`TurnDir::ensure_dir`] (§4.1, §14.5 step
/// 1). Nothing inside them is written or read.
///
/// # Errors
///
/// The first I/O error of either call.
pub async fn ensure_profile_dirs(
    turn_dir: &dyn TurnDir,
    layout: &ProfileLayout,
) -> std::io::Result<()> {
    turn_dir.ensure_dir(&layout.root).await?;
    turn_dir.ensure_dir(&layout.vendor_dir).await
}

/// `<data>/run/provider-<name>.lock` (§4.4 step 1). It lives under `<data>/run/`, never inside a profile.
pub fn lock_path(data_dir: &Path, provider: &ProviderId) -> PathBuf {
    data_dir
        .join("run")
        .join(format!("provider-{}.lock", provider.as_str()))
}

/// The mode of a turn's profile lock (§4.4 step 1): exclusive for every codex process (one `auth.json` consumer,
/// spec 14 decision 8), shared for claude and agy turns, self-test commands and status probes.
pub fn turn_lock_mode(provider: &ProviderId) -> LockMode {
    if provider.as_str() == daromadar_types::provider::CODEX {
        LockMode::Exclusive
    } else {
        LockMode::Shared
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fakes::{MemTurnDir, TurnDirCall};
    use daromadar_types::paths::{Dirs, MapEnv, Os, resolve};

    #[test]
    fn layouts_follow_the_table() {
        let data = Path::new("/d");
        let claude = ProfileLayout::of(data, &ProviderId::claude()).unwrap();
        assert_eq!(claude.root, Path::new("/d/providers/claude"));
        assert_eq!(claude.vendor_dir, Path::new("/d/providers/claude/config"));
        assert_eq!(
            claude.env_entry(),
            ("CLAUDE_CONFIG_DIR", Path::new("/d/providers/claude/config"))
        );
        let codex = ProfileLayout::of(data, &ProviderId::codex()).unwrap();
        assert_eq!(
            codex.env_entry(),
            ("CODEX_HOME", Path::new("/d/providers/codex/home"))
        );
        let agy = ProfileLayout::of(data, &ProviderId::agy()).unwrap();
        assert_eq!(
            agy.env_entry(),
            ("HOME", Path::new("/d/providers/agy/home"))
        );
        assert_eq!(
            ProfileLayout::of(data, &ProviderId::api("x").unwrap()),
            None
        );
    }

    #[test]
    fn root_equals_the_one_resolver() {
        let env = MapEnv::new().with("DAROMADAR_HOME", "/h");
        let dirs: Dirs = resolve(Os::Linux, &env).unwrap();
        for id in [ProviderId::claude(), ProviderId::codex(), ProviderId::agy()] {
            let layout = ProfileLayout::of(&dirs.data, &id).unwrap();
            assert_eq!(Some(layout.root), dirs.provider_dir(&id));
        }
    }

    #[test]
    fn lock_path_and_mode() {
        assert_eq!(
            lock_path(Path::new("/d"), &ProviderId::claude()),
            Path::new("/d/run/provider-claude.lock")
        );
        assert_eq!(turn_lock_mode(&ProviderId::claude()), LockMode::Shared);
        assert_eq!(turn_lock_mode(&ProviderId::agy()), LockMode::Shared);
        assert_eq!(turn_lock_mode(&ProviderId::codex()), LockMode::Exclusive);
    }

    #[tokio::test]
    async fn ensure_creates_root_then_vendor_dir_and_reads_nothing() {
        let fs = MemTurnDir::new();
        let layout = ProfileLayout::of(Path::new("/d"), &ProviderId::claude()).unwrap();
        ensure_profile_dirs(&fs, &layout).await.unwrap();
        ensure_profile_dirs(&fs, &layout).await.unwrap();
        assert_eq!(fs.mode(&layout.root), Some(0o700));
        assert_eq!(fs.mode(&layout.vendor_dir), Some(0o700));
        assert!(fs.files_under(&layout.root).is_empty());
        assert_eq!(
            fs.calls()[..2],
            [
                TurnDirCall::EnsureDir(layout.root.clone()),
                TurnDirCall::EnsureDir(layout.vendor_dir.clone())
            ]
        );
        fs.assert_no_read_under(Path::new("/d/providers"));
    }
}
