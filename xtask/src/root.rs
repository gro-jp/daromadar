//! The workspace root that xtask works on.
//!
//! Every path xtask reads or writes (`target/coverage/`, `.config/it.env`, `xtask/probes.toml`,
//! …) is resolved against this root, so `cargo xtask` behaves the same from any working
//! directory inside the repository.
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
//! The runtime value therefore wins, but only when it names an xtask crate directory: an
//! absolute path whose last component is `xtask`, holding a `Cargo.toml`, inside a directory that
//! holds a `Cargo.toml` too. Anything else (unset, empty, relative, or inherited from another
//! crate's process, such as `crates/foo`) falls back to the compile-time value, which is right
//! for a binary started directly outside cargo.

use std::ffi::OsStr;
use std::path::{Path, PathBuf};

/// The repository root: the parent of the xtask crate directory of the workspace xtask was
/// started in.
pub fn workspace_root() -> PathBuf {
    resolve(
        std::env::var_os("CARGO_MANIFEST_DIR").as_deref(),
        Path::new(env!("CARGO_MANIFEST_DIR")),
        Path::is_file,
    )
}

/// The parent of the runtime manifest directory when it names an xtask crate directory (see the
/// module docs; `is_file` answers whether a path is a file), else the parent of the compile-time
/// one. A directory without a parent is returned as it is.
pub fn resolve(
    runtime: Option<&OsStr>,
    compile_time: &Path,
    is_file: impl Fn(&Path) -> bool,
) -> PathBuf {
    let manifest_dir = runtime
        .map(Path::new)
        .filter(|dir| names_an_xtask_crate(dir, &is_file))
        .unwrap_or(compile_time);
    manifest_dir
        .parent()
        .map_or_else(|| manifest_dir.to_path_buf(), Path::to_path_buf)
}

fn names_an_xtask_crate(dir: &Path, is_file: &impl Fn(&Path) -> bool) -> bool {
    dir.is_absolute()
        && dir.file_name() == Some(OsStr::new("xtask"))
        && is_file(&dir.join("Cargo.toml"))
        && dir
            .parent()
            .is_some_and(|root| is_file(&root.join("Cargo.toml")))
}

#[cfg(test)]
mod tests {
    use super::*;

    const COMPILED: &str = "/original/ws/xtask";

    /// A file system where exactly `files` exist.
    fn files(files: &'static [&'static str]) -> impl Fn(&Path) -> bool {
        move |path| files.iter().any(|f| Path::new(f) == path)
    }

    fn workspace(at: &'static str) -> impl Fn(&Path) -> bool {
        move |path| {
            path == Path::new(at).join("Cargo.toml")
                || path == Path::new(at).join("xtask").join("Cargo.toml")
        }
    }

    #[test]
    fn the_runtime_xtask_dir_of_another_workspace_wins() {
        let root = resolve(
            Some(OsStr::new("/copy/ws/xtask")),
            Path::new(COMPILED),
            workspace("/copy/ws"),
        );
        assert_eq!(root, PathBuf::from("/copy/ws"));
    }

    #[test]
    fn the_compiled_dir_is_the_fallback_when_nothing_usable_is_set() {
        let any = workspace("/copy/ws");
        assert_eq!(
            resolve(None, Path::new(COMPILED), &any),
            PathBuf::from("/original/ws")
        );
        assert_eq!(
            resolve(Some(OsStr::new("")), Path::new(COMPILED), &any),
            PathBuf::from("/original/ws")
        );
    }

    #[test]
    fn an_inherited_dir_of_another_crate_is_ignored() {
        let root = resolve(
            Some(OsStr::new("/copy/ws/crates/foo")),
            Path::new(COMPILED),
            files(&[
                "/copy/ws/crates/foo/Cargo.toml",
                "/copy/ws/crates/Cargo.toml",
            ]),
        );
        assert_eq!(root, PathBuf::from("/original/ws"));
    }

    #[test]
    fn a_relative_dir_is_ignored() {
        let root = resolve(Some(OsStr::new("xtask")), Path::new(COMPILED), |_| true);
        assert_eq!(root, PathBuf::from("/original/ws"));
    }

    #[test]
    fn an_xtask_dir_without_manifests_is_ignored() {
        let no_root_manifest = files(&["/copy/ws/xtask/Cargo.toml"]);
        let no_crate_manifest = files(&["/copy/ws/Cargo.toml"]);
        for exists in [
            &no_root_manifest as &dyn Fn(&Path) -> bool,
            &no_crate_manifest,
        ] {
            let root = resolve(
                Some(OsStr::new("/copy/ws/xtask")),
                Path::new(COMPILED),
                exists,
            );
            assert_eq!(root, PathBuf::from("/original/ws"));
        }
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
