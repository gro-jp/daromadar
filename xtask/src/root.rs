//! The workspace root that xtask works on.
//!
//! `cargo xtask` runs xtask through `cargo run`, and cargo sets `CARGO_MANIFEST_DIR` in the
//! process environment to the xtask crate of the workspace it was started in. The compile-time
//! `env!("CARGO_MANIFEST_DIR")` can name another workspace: cargo reuses a built binary when the
//! sources look unchanged (the same layout relative to the workspace and the same modification
//! times), even when they sit in a copy of the workspace or in another worktree that shares
//! `CARGO_TARGET_DIR`. The planted-violation check of `cargo xtask verify --full` copies the
//! workspace that way (spec 11 §7.2), so a compile-time root made `cargo xtask dag` analyse the
//! original tree instead of the planted copy and pass.
//!
//! The runtime value therefore wins; the compile-time value is only the fallback for a binary
//! started directly, outside cargo.

use std::ffi::OsStr;
use std::path::{Path, PathBuf};

/// The repository root: the parent of the xtask crate directory of the workspace xtask was
/// started in.
pub fn workspace_root() -> PathBuf {
    resolve(
        std::env::var_os("CARGO_MANIFEST_DIR").as_deref(),
        Path::new(env!("CARGO_MANIFEST_DIR")),
    )
}

/// The parent of the runtime manifest directory when one is set and not empty, else the parent
/// of the compile-time one. A directory without a parent is returned as it is.
pub fn resolve(runtime: Option<&OsStr>, compile_time: &Path) -> PathBuf {
    let manifest_dir = runtime
        .filter(|value| !value.is_empty())
        .map_or(compile_time, Path::new);
    manifest_dir
        .parent()
        .map_or_else(|| manifest_dir.to_path_buf(), Path::to_path_buf)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_runtime_manifest_dir_wins_over_the_compiled_one() {
        let root = resolve(
            Some(OsStr::new("/copy/ws/xtask")),
            Path::new("/original/ws/xtask"),
        );
        assert_eq!(root, PathBuf::from("/copy/ws"));
    }

    #[test]
    fn the_compiled_manifest_dir_is_the_fallback() {
        let compiled = Path::new("/original/ws/xtask");
        assert_eq!(resolve(None, compiled), PathBuf::from("/original/ws"));
        assert_eq!(
            resolve(Some(OsStr::new("")), compiled),
            PathBuf::from("/original/ws")
        );
    }

    #[test]
    fn a_root_directory_is_returned_as_it_is() {
        assert_eq!(
            resolve(Some(OsStr::new("/")), Path::new("/x")),
            PathBuf::from("/")
        );
    }

    #[test]
    fn under_cargo_the_root_holds_this_workspace() {
        let root = workspace_root();
        assert!(
            root.join("xtask").join("Cargo.toml").is_file(),
            "{}",
            root.display()
        );
        assert!(root.join("Cargo.toml").is_file(), "{}", root.display());
    }
}
