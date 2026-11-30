//! Path checks that keep probe runs away from the owner's real vendor directories (INV-07, spec 11
//! §3.2 "never in the owner's real home").
//!
//! [`refuse_vendor_home`] and [`check_data_dir`] only `stat`, `lstat` and `readlink`: no file is opened
//! and no directory is listed. A lexical `starts_with` is not enough: a profile that is a symlink to
//! `~/.claude`, `..` in `--data-dir`, and `~/.Claude` on a case-insensitive file system all name the
//! real directory. So paths are resolved and compared by device and inode, for the path and each of its
//! ancestors. A vendor directory that does not exist yet has no inode: then the home is compared, and the name
//! of what is directly below it.
//!
//! Every check fails closed. A path that cannot be compared is refused: a relative one, one with `..`, a
//! symlink or directory that cannot be resolved, a vendor directory that cannot be resolved, and any
//! path at all while the home is unknown.
//!
//! A check alone says nothing about the moment after it. [`prepare_file`] therefore returns the path with
//! its directory resolved, [`open_own`] never goes through a symlink in the last component (a new file is
//! created with `O_EXCL`; an existing one must be the regular file that `lstat` shows there), and
//! [`still_there`] looks again at a file that was just created, before anything is written into it.

use std::fs::{self, File};
use std::io;
use std::os::unix::fs::{DirBuilderExt as _, MetadataExt as _, OpenOptionsExt as _};
use std::path::{Component, Path, PathBuf};

use anyhow::{Context as _, bail};

use super::quota::{LEDGER_LOCK_FILE, RUN_LOCK_FILE, TURNS_FILE};

/// Directories in the real home that are never written or used as a profile.
pub const VENDOR_HOME_DIRS: &[&str] = &[".claude", ".codex", ".gemini"];

/// Names of vendor state and login files, in any case: no file of the tooling has one of them.
const VENDOR_STATE_FILES: &[&str] = &[".credentials.json", "auth.json"];

/// What a CLI that is started with a profile reads and writes in it.
const PROFILE_ENTRIES: &[&str] = &[
    "projects",
    "settings.json",
    "skills",
    "plugins",
    "todos",
    ".claude.json",
    ".credentials.json",
];

/// What a run uses in the data directory: none of it, and no directory above it, may be a symlink.
const DATA_DIR_PATHS: &[&str] = &[
    "providers/claude/config",
    "run",
    TURNS_FILE,
    RUN_LOCK_FILE,
    LEDGER_LOCK_FILE,
];

/// True when `path` is absolute and has no `..` components.
pub fn is_plain_absolute(path: &Path) -> bool {
    path.is_absolute()
        && path
            .components()
            .all(|c| matches!(c, Component::RootDir | Component::Normal(_)))
}

/// `path` without `.` components and trailing slashes, with which `lstat` would follow a symlink in the
/// last component.
fn plain(path: &Path) -> PathBuf {
    path.components().collect()
}

/// The owner's home, which every check compares with.
///
/// # Errors
///
/// Fails when it is unknown, relative, or has `..`: the check is refused then, never skipped.
pub fn known_home(home: Option<&Path>) -> anyhow::Result<&Path> {
    match home {
        Some(home) if is_plain_absolute(home) => Ok(home),
        _ => bail!(
            "HOME is not set to an absolute path without `..`, so the owner's real vendor directories are unknown; nothing is written without that check"
        ),
    }
}

/// Device and inode.
fn id(meta: &fs::Metadata) -> (u64, u64) {
    (meta.dev(), meta.ino())
}

/// Device and inode of an existing path (symlinks followed).
fn identity(path: &Path) -> Option<(u64, u64)> {
    fs::metadata(path).ok().map(|m| id(&m))
}

fn is_missing(err: &io::Error) -> bool {
    err.kind() == io::ErrorKind::NotFound
}

/// `path` with its longest existing prefix resolved (symlinks followed) and the rest appended.
///
/// # Errors
///
/// Fails when a component exists but cannot be resolved (a dangling symlink, a loop, a file in the place
/// of a directory, a directory that may not be searched), or when no ancestor exists.
pub fn resolve_existing(path: &Path) -> anyhow::Result<PathBuf> {
    for ancestor in path.ancestors() {
        let err = match ancestor.canonicalize() {
            Ok(resolved) => {
                let rest = path.strip_prefix(ancestor).unwrap_or(Path::new(""));
                return Ok(if rest.as_os_str().is_empty() {
                    resolved
                } else {
                    resolved.join(rest)
                });
            }
            Err(err) => err,
        };
        // Only what `lstat` does not find either may be skipped. Everything else exists, or may exist,
        // and leads somewhere unknown.
        if !fs::symlink_metadata(ancestor).is_err_and(|e| is_missing(&e)) {
            bail!(
                "refusing {}: {} cannot be resolved ({err}), so nobody knows where it leads",
                path.display(),
                ancestor.display()
            );
        }
    }
    bail!("{}: no existing ancestor", path.display())
}

/// Whether a file name is one of vendor state or of a login (INV-07): `.claude.json` (and the backups of it),
/// `.credentials.json`, `auth.json`, and everything that has `credential` in it.
pub fn is_vendor_state_name(name: &std::ffi::OsStr) -> bool {
    let name = name.to_string_lossy().to_ascii_lowercase();
    VENDOR_STATE_FILES.contains(&name.as_str())
        || name.starts_with(".claude.json")
        || name.contains("credential")
}

/// Whether some directory of `path` is the home (by device and inode, so under any name) and the component below
/// it is `name`, ignoring case. That holds also while the vendor directory itself does not exist and has no
/// identity: macOS does not resolve the firmlink `/System/Volumes/Data/...`.
fn names_home_entry(path: &Path, home_id: Option<(u64, u64)>, name: &str) -> bool {
    let entries = path
        .ancestors()
        .filter(|p| {
            p.file_name()
                .is_some_and(|last| last.eq_ignore_ascii_case(name))
        })
        .filter_map(Path::parent);
    home_id.is_some()
        && entries
            .into_iter()
            .any(|parent| identity(parent) == home_id)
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
/// `~/.gemini`, however it is spelled, and every path for which that cannot be decided (module docs).
///
/// # Errors
///
/// Fails with the offending path.
pub fn refuse_vendor_home(path: &Path, home: &Path) -> anyhow::Result<()> {
    let home = known_home(Some(home))?;
    if !is_plain_absolute(path) {
        bail!(
            "refusing {}: it must be an absolute path without `..`",
            path.display()
        );
    }
    let path = &plain(path);
    let resolved = resolve_existing(path)?;
    let resolved_home = resolve_existing(home)?;
    let home_id = identity(&resolved_home);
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
            || names_home_entry(&resolved, home_id, name)
        {
            return refuse("is inside");
        }
        let vendor_id = match fs::metadata(&vendor) {
            Ok(meta) => id(&meta),
            Err(err) => {
                let absent = is_missing(&err)
                    && fs::symlink_metadata(&vendor).is_err_and(|e| is_missing(&e));
                if absent {
                    continue;
                }
                bail!(
                    "refusing {}: the owner's real ~/{name} cannot be resolved ({err}), so nobody knows whether they are the same",
                    path.display()
                );
            }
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
                "refusing {}: it is a symlink (the data directory's profile, run directory and turn ledger, and the raw captures, must be real directories and files)",
                current.display()
            ),
            Ok(_) => {}
            Err(err) if is_missing(&err) => return Ok(()),
            Err(err) => {
                return Err(err).with_context(|| format!("checking {}", current.display()));
            }
        }
    }
    Ok(())
}

/// The check of a data directory before anything is spawned or written: an absolute path without `..`,
/// no symlink in `<data>/providers/claude/config`, `<data>/run` or `<data>/probes` (with the ledger and
/// its locks), and none of them in, at or around the owner's real vendor directories.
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
    for rel in DATA_DIR_PATHS {
        refuse_symlinks_below(data_dir, Path::new(rel))?;
        refuse_vendor_home(&data_dir.join(rel), home)?;
    }
    Ok(())
}

/// Refuses a profile whose entries lead into the owner's real vendor directories: a CLI that is started with the
/// profile writes there. `lstat` and `stat` calls only; no entry is opened and the profile is not listed.
///
/// # Errors
///
/// Fails with the entry.
pub fn check_profile_entries(config: &Path, home: &Path) -> anyhow::Result<()> {
    for name in PROFILE_ENTRIES {
        let entry = config.join(name);
        match fs::symlink_metadata(&entry) {
            Ok(_) => refuse_vendor_home(&entry, home)?,
            Err(err) if is_missing(&err) => {}
            Err(err) => {
                return Err(err).with_context(|| format!("checking {}", entry.display()));
            }
        }
    }
    Ok(())
}

/// Refuses a path that is `dir` or inside it, however it is spelled; `what` says what `dir` is.
///
/// # Errors
///
/// Fails with the path, also when it cannot be resolved.
pub fn refuse_inside(path: &Path, dir: &Path, what: &str) -> anyhow::Result<()> {
    let path = &plain(path);
    let resolved = resolve_existing(path)?;
    let dir_id = identity(dir);
    let inside = below_ignoring_case(path, dir)
        || resolve_existing(dir).is_ok_and(|dir| below_ignoring_case(&resolved, &dir))
        || (dir_id.is_some() && resolved.ancestors().any(|a| identity(a) == dir_id));
    if inside {
        bail!("refusing {}: it is inside {what}", path.display());
    }
    Ok(())
}

/// Creates `dir` and the missing directories above it, 0700; existing ones are left as they are.
///
/// # Errors
///
/// Fails when one cannot be created.
pub fn create_dirs(dir: &Path) -> anyhow::Result<()> {
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(dir)
        .with_context(|| format!("cannot create {}", dir.display()))
}

/// `lstat` of a file the tooling may open: a regular file with no other name. A symlink is refused, and so
/// is a hard link, because its other name may be a file of the owner's.
fn own_file(path: &Path) -> io::Result<fs::Metadata> {
    let meta = fs::symlink_metadata(path)?;
    let why = if meta.file_type().is_symlink() {
        "it is a symlink"
    } else if !meta.is_file() {
        "it is not a regular file"
    } else if meta.nlink() > 1 {
        "it is a hard link"
    } else {
        return Ok(meta);
    };
    Err(io::Error::other(format!(
        "refusing {}: {why}",
        path.display()
    )))
}

/// Checks a file that is about to be created or appended to, and returns its path with the directory
/// (created 0700 if it is missing) resolved: no symlink is left in it.
///
/// # Errors
///
/// Fails when [`refuse_vendor_home`] refuses the path, when the file name is one of vendor state
/// ([`is_vendor_state_name`]), or when something exists there that is not a regular file with one name.
pub fn prepare_file(path: &Path, home: &Path) -> anyhow::Result<PathBuf> {
    refuse_vendor_home(path, home)?;
    let path = plain(path);
    let (Some(dir), Some(name)) = (path.parent(), path.file_name()) else {
        bail!("refusing {}: it does not name a file", path.display());
    };
    if is_vendor_state_name(name) {
        bail!(
            "refusing {}: vendor state and login files are never read or written (INV-07)",
            path.display()
        );
    }
    let missing: Vec<&Path> = dir
        .ancestors()
        .take_while(|a| fs::symlink_metadata(a).is_err_and(|e| is_missing(&e)))
        .collect();
    create_dirs(dir)?;
    let real = dir
        .canonicalize()
        .with_context(|| format!("resolving {}", dir.display()))?
        .join(name);
    if let Err(err) = refuse_vendor_home(&real, home) {
        // A refused command leaves no directory behind. One that is not empty is somebody else's by now.
        for created in missing {
            let _ = fs::remove_dir(created);
        }
        return Err(err);
    }
    match own_file(&real) {
        Err(err) if !is_missing(&err) => Err(err.into()),
        _ => Ok(real),
    }
}

/// How [`open_own`] opens a file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Access {
    /// An existing file, to read.
    Read,
    /// To append; created 0600 if it is missing.
    Append,
    /// To lock; created 0600 if it is missing, never written.
    Lock,
}

/// Opens a file of the probe tooling without going through a symlink in its last component.
///
/// # Errors
///
/// Fails when the path is a symlink, a hard link or not a regular file, when it is swapped while it is
/// opened, or on an I/O error ([`io::ErrorKind::NotFound`] only for a missing file or directory).
pub fn open_own(path: &Path, access: Access) -> io::Result<File> {
    let mut options = File::options();
    match access {
        Access::Read => options.read(true),
        Access::Append => options.append(true),
        Access::Lock => options.write(true),
    };
    if access != Access::Read {
        // O_EXCL: created here or not at all, whatever a symlink of that name points to.
        match options.clone().create_new(true).mode(0o600).open(path) {
            Err(err) if err.kind() == io::ErrorKind::AlreadyExists => {}
            outcome => return outcome,
        }
    }
    let before = own_file(path)?;
    let file = options.open(path)?;
    let opened = id(&file.metadata()?);
    // A file that another process renames over this one in between is fine; a symlink is not.
    if opened == id(&before) || opened == id(&own_file(path)?) {
        return Ok(file);
    }
    Err(io::Error::other(format!(
        "refusing {}: it changed while it was opened",
        path.display()
    )))
}

/// Whether `file`, just created at a path that [`prepare_file`] returned, is still the file at that path,
/// and the path still leads where it led when it was checked. To be asked before anything is written.
///
/// # Errors
///
/// Fails when the directory or the file was swapped in between.
pub fn still_there(path: &Path, file: &File, home: &Path) -> anyhow::Result<()> {
    let dir = path.parent().unwrap_or(path);
    let same = dir.canonicalize().is_ok_and(|d| d == dir)
        && own_file(path).is_ok_and(|m| file.metadata().is_ok_and(|f| id(&f) == id(&m)));
    if !same {
        bail!(
            "refusing {}: it or its directory was replaced while it was created",
            path.display()
        );
    }
    refuse_vendor_home(path, home)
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

    #[test]
    fn the_vendor_check_itself_refuses_a_path_that_is_not_plain_absolute() {
        let t = Tree::new("plain");
        let err = |path: &Path| {
            refuse_vendor_home(path, &t.home)
                .expect_err(&path.display().to_string())
                .to_string()
        };
        // The missing component keeps the rest of the path from being resolved.
        assert!(err(&t.home.join("missing/../.claude/token")).contains("`..`"));
        assert!(err(&t.home.join("data/../.claude/token")).contains("`..`"));
        assert!(err(&t.home.join("data/../elsewhere")).contains("`..`"));
        assert!(err(Path::new("token")).contains("absolute"));
        assert!(err(Path::new("")).contains("absolute"));
        // A home that names no place compares with nothing.
        for home in ["home", "", "/no/such/../home"] {
            let err = refuse_vendor_home(&t.data.join("token"), Path::new(home)).unwrap_err();
            assert!(err.to_string().contains("HOME"), "{home:?}: {err}");
        }
    }

    #[test]
    fn a_path_that_cannot_be_resolved_is_refused() {
        let t = Tree::new("unresolvable");
        let err = |path: &Path| {
            format!(
                "{:#}",
                refuse_vendor_home(path, &t.home).expect_err(&path.display().to_string())
            )
        };
        // A symlink to a file that does not exist yet, in a directory that does.
        let link = t.base.join("new-file");
        symlink(t.home.join(".claude/token"), &link).unwrap();
        assert!(err(&link).contains("cannot be resolved"));
        // A symlink to a vendor directory that does not exist yet, as the last or a middle component.
        let dir = t.base.join("new-dir");
        symlink(t.home.join(".codex"), &dir).unwrap();
        assert!(err(&dir).contains("cannot be resolved"));
        assert!(err(&dir.join("sub/token")).contains("cannot be resolved"));
        // A loop, and a file in the place of a directory.
        let ring = t.base.join("ring");
        symlink(&ring, &ring).unwrap();
        assert!(err(&ring.join("token")).contains("cannot be resolved"));
        fs::write(t.base.join("file"), "x").unwrap();
        assert!(err(&t.base.join("file/token")).contains("cannot be resolved"));
        // A directory that may not be searched (no such thing for root).
        use std::os::unix::fs::PermissionsExt as _;
        let locked = t.base.join("locked");
        fs::create_dir_all(locked.join("in")).unwrap();
        fs::set_permissions(&locked, fs::Permissions::from_mode(0o000)).unwrap();
        let searchable = fs::metadata(locked.join("in")).is_ok();
        let outcome = refuse_vendor_home(&locked.join("in/token"), &t.home);
        fs::set_permissions(&locked, fs::Permissions::from_mode(0o700)).unwrap();
        assert!(searchable || outcome.is_err());
    }

    #[test]
    fn a_vendor_directory_that_cannot_be_resolved_refuses_every_path() {
        let t = Tree::new("vendor-dangling");
        let unmounted = t.base.join("disk/codex");
        symlink(&unmounted, t.home.join(".codex")).unwrap();
        for path in [unmounted.join("token"), t.data.join("run")] {
            let err = refuse_vendor_home(&path, &t.home).unwrap_err().to_string();
            assert!(err.contains("~/.codex"), "{err}");
        }
    }

    #[test]
    fn the_ledger_directory_and_its_files_are_checked_like_the_profile() {
        for (name, link, target) in [
            ("dir", "probes", ".claude"),
            ("ledger", "probes/turns.toml", ".claude/settings.json"),
            ("lock", "probes/turns.lock", "elsewhere"),
            ("ledger-lock", "probes/turns.toml.lock", "elsewhere"),
        ] {
            let t = Tree::new(&format!("ledger-{name}"));
            fs::write(t.home.join(".claude/settings.json"), "{}").unwrap();
            let link = t.data.join(link);
            fs::create_dir_all(link.parent().unwrap()).unwrap();
            symlink(t.home.join(target), &link).unwrap();
            assert!(t.refused(&t.data).contains("symlink"), "{name}");
        }
        let t = Tree::new("ledger-ok");
        fs::create_dir_all(t.data.join("probes")).unwrap();
        fs::write(t.data.join("probes/turns.toml"), "").unwrap();
        check_data_dir(&t.data, &t.home).unwrap();
    }

    /// On macOS `/System/Volumes/Data/...` is another name of `/...` that `realpath` keeps.
    #[cfg(target_os = "macos")]
    #[test]
    fn an_alias_of_the_home_that_cannot_be_seen_in_the_path_is_refused_too() {
        let t = Tree::new("firmlink");
        let home = t.home.canonicalize().unwrap();
        let alias = Path::new("/System/Volumes/Data").join(home.strip_prefix("/").unwrap());
        if identity(&alias) != identity(&home) {
            return;
        }
        // A vendor directory that does not exist yet has no identity to compare.
        for bad in [".codex", ".gemini/logs", ".Codex/x"] {
            assert!(t.refused(&alias.join(bad)).contains("inside"), "{bad}");
            let file = alias.join(bad).join("server.jsonl");
            let err = prepare_file(&file, &t.home).unwrap_err().to_string();
            assert!(err.contains("inside"), "{bad}: {err}");
        }
        for untouched in [".codex", ".gemini", ".Codex"] {
            assert!(!home.join(untouched).exists(), "{untouched}");
        }
        check_data_dir(&alias.join("data"), &t.home).unwrap();
    }

    #[test]
    fn the_owners_vendor_state_files_are_no_files_of_the_tooling() {
        let t = Tree::new("state-files");
        for name in [
            ".claude.json",
            ".Claude.json",
            ".claude.json.backup",
            ".credentials.json",
            "auth.json",
            "my-credentials.txt",
        ] {
            for dir in [&t.home, &t.data] {
                let path = dir.join(name);
                let err = prepare_file(&path, &t.home).unwrap_err().to_string();
                assert!(err.contains("vendor"), "{name}: {err}");
                assert!(!path.exists());
            }
        }
        prepare_file(&t.home.join("claude.json"), &t.home).unwrap();
    }

    #[test]
    fn only_the_entries_of_the_profile_that_lead_into_the_vendor_home_are_refused() {
        let t = Tree::new("entries");
        let config = t.data.join("providers/claude/config");
        fs::create_dir_all(&config).unwrap();
        check_profile_entries(&config, &t.home).unwrap();
        fs::create_dir_all(t.home.join(".claude/projects")).unwrap();
        fs::create_dir_all(t.base.join("elsewhere")).unwrap();
        fs::create_dir(config.join("todos")).unwrap();
        symlink(t.base.join("elsewhere"), config.join("projects")).unwrap();
        check_profile_entries(&config, &t.home).unwrap();
        for entry in [
            "projects",
            "settings.json",
            "skills",
            "plugins",
            ".claude.json",
            ".credentials.json",
        ] {
            let link = config.join(entry);
            let _ = fs::remove_file(&link);
            symlink(t.home.join(".claude/projects"), &link).unwrap();
            let err = check_profile_entries(&config, &t.home).unwrap_err();
            assert!(err.to_string().contains("inside"), "{entry}: {err}");
            fs::remove_file(&link).unwrap();
        }
        check_profile_entries(&config, &t.home).unwrap();
    }
}
