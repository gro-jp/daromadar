//! Path checks that keep probe runs away from the owner's real vendor directories (INV-07, spec 11
//! §3.2 "never in the owner's real home").
//!
//! Everything here is a `stat`, `lstat` or `readlink`: no file is opened and no directory is listed.
//! A lexical `starts_with` is not enough: a profile that is a symlink to `~/.claude`, `..` in
//! `--data-dir`, and `~/.Claude` on a case-insensitive file system all name the real directory. So
//! paths are resolved and compared by device and inode, for the path and each of its ancestors.

use std::fs;
use std::os::unix::fs::MetadataExt as _;
use std::path::{Component, Path, PathBuf};

use anyhow::{Context as _, bail};

/// Directories in the real home that are never written or used as a profile.
pub const VENDOR_HOME_DIRS: &[&str] = &[".claude", ".codex", ".gemini"];

/// True when `path` is absolute and has no `.` or `..` components.
pub fn is_plain_absolute(path: &Path) -> bool {
    path.is_absolute()
        && path
            .components()
            .all(|c| matches!(c, Component::RootDir | Component::Normal(_)))
}

/// Device and inode of an existing path (symlinks followed).
fn identity(path: &Path) -> Option<(u64, u64)> {
    fs::metadata(path).ok().map(|m| (m.dev(), m.ino()))
}

/// `path` with its longest existing prefix resolved (symlinks followed) and the rest appended.
///
/// # Errors
///
/// Fails when no ancestor exists.
pub fn resolve_existing(path: &Path) -> anyhow::Result<PathBuf> {
    for ancestor in path.ancestors() {
        if let Ok(resolved) = ancestor.canonicalize() {
            let rest = path.strip_prefix(ancestor).unwrap_or(Path::new(""));
            return Ok(if rest.as_os_str().is_empty() {
                resolved
            } else {
                resolved.join(rest)
            });
        }
    }
    bail!("{}: no existing ancestor", path.display())
}

/// Whether `path` is `base` or below it, comparing components without ASCII case.
fn below_ignoring_case(path: &Path, base: &Path) -> bool {
    let mut rest = path.components();
    base.components().all(|b| {
        rest.next()
            .is_some_and(|p| p.as_os_str().eq_ignore_ascii_case(b.as_os_str()))
    })
}

/// Refuses a path that is, is inside or contains the owner's real `~/.claude`, `~/.codex` or
/// `~/.gemini`, however it is spelled.
///
/// # Errors
///
/// Fails with the offending path.
pub fn refuse_vendor_home(path: &Path, home: &Path) -> anyhow::Result<()> {
    let resolved = resolve_existing(path)?;
    let resolved_home = resolve_existing(home)?;
    for name in VENDOR_HOME_DIRS {
        let vendor = home.join(name);
        let refuse = |how: &str| -> anyhow::Result<()> {
            bail!(
                "refusing {}: it {how} the owner's real ~/{name}; use a dedicated data directory",
                path.display()
            )
        };
        if below_ignoring_case(path, &vendor)
            || below_ignoring_case(&resolved, &resolved_home.join(name))
        {
            return refuse("is inside");
        }
        let Some(vendor_id) = identity(&vendor) else {
            continue;
        };
        if resolved.ancestors().any(|a| identity(a) == Some(vendor_id)) {
            return refuse("is inside");
        }
        let inside = identity(&resolved).is_some_and(|id| {
            vendor
                .canonicalize()
                .is_ok_and(|v| v.ancestors().any(|a| identity(a) == Some(id)))
        });
        if inside {
            return refuse("contains");
        }
    }
    Ok(())
}

/// Refuses a symlink in any existing component of `base/rel` below `base`.
///
/// # Errors
///
/// Fails with the symlink's path.
pub fn refuse_symlinks_below(base: &Path, rel: &Path) -> anyhow::Result<()> {
    let mut current = base.to_path_buf();
    for component in rel.components() {
        current.push(component);
        match fs::symlink_metadata(&current) {
            Ok(meta) if meta.file_type().is_symlink() => bail!(
                "refusing {}: it is a symlink (the data directory's profile and run directories must be real directories)",
                current.display()
            ),
            Ok(_) => {}
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(()),
            Err(err) => {
                return Err(err).with_context(|| format!("checking {}", current.display()));
            }
        }
    }
    Ok(())
}

/// The check of a data directory before anything is spawned or written: an absolute path without
/// `..`, no symlink in `<data>/providers/claude/config` or `<data>/run`, and neither of them in, at or
/// around the owner's real vendor directories.
///
/// # Errors
///
/// Fails with the offending path.
pub fn check_data_dir(data_dir: &Path, home: &Path) -> anyhow::Result<()> {
    if !is_plain_absolute(data_dir) {
        bail!(
            "refusing the data directory {}: it must be an absolute path without `..`",
            data_dir.display()
        );
    }
    for rel in ["providers/claude/config", "run"] {
        refuse_symlinks_below(data_dir, Path::new(rel))?;
        refuse_vendor_home(&data_dir.join(rel), home)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::symlink;

    use super::*;

    struct Tree {
        base: PathBuf,
        home: PathBuf,
        data: PathBuf,
    }

    impl Tree {
        fn new(name: &str) -> Self {
            let base = crate::verify::exec::scratch_dir(&format!("probe-guard-{name}"));
            let home = base.join("home");
            let data = home.join("data");
            fs::create_dir_all(home.join(".claude/skills")).unwrap();
            fs::create_dir_all(data.join("providers/claude")).unwrap();
            Self { base, home, data }
        }

        fn refused(&self, data: &Path) -> String {
            check_data_dir(data, &self.home).unwrap_err().to_string()
        }
    }

    impl Drop for Tree {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.base);
        }
    }

    #[test]
    fn a_dedicated_data_directory_is_accepted_whether_or_not_it_exists_yet() {
        let t = Tree::new("ok");
        check_data_dir(&t.data, &t.home).unwrap();
        fs::create_dir_all(t.data.join("providers/claude/config")).unwrap();
        fs::create_dir_all(t.data.join("run")).unwrap();
        check_data_dir(&t.data, &t.home).unwrap();
        check_data_dir(&t.home.join("not/there/yet"), &t.home).unwrap();
    }

    #[test]
    fn a_symlink_below_the_data_directory_is_refused_wherever_it_points() {
        for (name, link, target) in [
            ("config", "providers/claude/config", ".claude"),
            ("claude", "providers/claude", ".claude"),
            ("providers", "providers", "elsewhere"),
            ("run", "run", ".claude"),
        ] {
            let t = Tree::new(&format!("link-{name}"));
            let link = t.data.join(link);
            let _ = fs::remove_dir_all(&link);
            fs::create_dir_all(t.home.join(target)).unwrap();
            symlink(t.home.join(target), &link).unwrap();
            assert!(t.refused(&t.data).contains("symlink"), "{name}");
        }
    }

    #[test]
    fn a_data_directory_that_leads_into_the_vendor_home_is_refused() {
        let t = Tree::new("inside");
        let real = t.home.join(".claude");
        assert!(t.refused(&real).contains("inside"));
        assert!(t.refused(&real.join("data")).contains("inside"));
        // The data directory itself may be a symlink, but not to the real directory.
        let link = t.base.join("link");
        symlink(&real, &link).unwrap();
        assert!(t.refused(&link).contains("inside"));
        assert!(t.refused(&link.join("deeper")).contains("inside"));
        // The home named through another symlink.
        let alias = t.base.join("alias");
        symlink(&t.home, &alias).unwrap();
        assert!(t.refused(&alias.join(".claude")).contains("inside"));
        // Vendor directories that do not exist yet.
        assert!(t.refused(&t.home.join(".codex")).contains("inside"));
        assert!(t.refused(&alias.join(".gemini/x")).contains("inside"));
    }

    #[test]
    fn parent_components_and_relative_paths_are_refused() {
        let t = Tree::new("dotdot");
        fs::create_dir_all(t.home.join("x")).unwrap();
        assert!(t.refused(&t.home.join("x/../.claude")).contains("`..`"));
        assert!(t.refused(Path::new("data")).contains("absolute"));
    }

    #[test]
    fn a_case_variant_is_refused_on_every_file_system() {
        let t = Tree::new("case");
        assert!(t.refused(&t.home.join(".Claude")).contains("inside"));
        assert!(t.refused(&t.home.join(".CLAUDE/data")).contains("inside"));
    }

    #[test]
    fn a_profile_that_contains_the_vendor_home_is_refused() {
        let t = Tree::new("contains");
        let err = refuse_vendor_home(&t.home, &t.home)
            .unwrap_err()
            .to_string();
        assert!(err.contains("contains"), "{err}");
        assert!(refuse_vendor_home(&t.base, &t.home).is_err());
    }
}
