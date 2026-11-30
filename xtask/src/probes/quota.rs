//! The probe quota ledger `<data>/probes/turns.toml` (spec 11 §3.2 "Quota cap", decisions 24 and 53).
//!
//! Every model turn a probe run starts is counted per milestone label (`--milestone <id>`, default
//! `P`). Before spawning anything, `probes run` refuses with exit 1 if the label's count plus the
//! probe's registry `turns` would exceed `--max-turns` (default 40); only the owner raises the cap,
//! explicitly on the command line.
//!
//! The ledger lies in the data directory, beside the dedicated profile whose quota it counts (owner
//! decision, 2026-11-30). Under `target/`, where it was first, every worktree and every `cargo clean`
//! started again at zero. A ledger left in the old place is never ignored: [`refuse_old_ledger`].
//!
//! The ledger is written before the spawn (a reservation), so a crash mid-turn over-counts and never
//! under-counts. The reserved amount is the registry `turns` value of the entry, also for a probe
//! whose run ends before its prompt is written.
//!
//! An existing ledger that counts nothing, or that has a key no ledger has, is refused: the owner edits it by hand
//! now and then, and a typo must not read as "0 used". Only a missing file is an empty ledger.
//!
//! Two locks keep the count right when two terminals (or two worktrees) run probes at once.
//! [`RunLock::ledger`] (`<data>/probes/turns.lock`) is held for a whole `probes run`, from before the
//! first look at the ledger until the end; a second run is refused. [`QuotaLedger::reserve_on_disk`] also
//! takes its own lock (`turns.toml.lock`) around load, check and save, so the cap holds whoever calls it.
//! The kernel drops both when the process dies. A third one, [`RunLock::profile`]
//! (`<data>/run/provider-claude.lock`, the profile lock of spec 05 §4.4), keeps other users of the
//! vendor profile out while canaries are planted in it, and a fourth one, [`RunLock::captures`]
//! (`target/probes/run.lock`), keeps two runs of one worktree apart whose data directories differ.
//!
//! The directory is 0700 and the files are 0600. The paths are checked before anything is written
//! ([`super::guard::check_data_dir`]), and no file is opened through a symlink
//! ([`super::guard::open_own`]).
//!
//! File format:
//!
//! ```toml
//! [counts]
//! P = 12
//! M2 = 1
//!
//! [[run]]
//! probe = "PC-1"
//! milestone = "P"
//! turns = 1
//! at_ms = 1764460800000
//! ```

use std::collections::BTreeMap;
use std::fmt;
use std::fs;
use std::fs::{File, TryLockError};
use std::io::{Read as _, Write as _};
use std::os::unix::fs::{MetadataExt as _, OpenOptionsExt as _};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use anyhow::{Context as _, bail};
use serde::{Deserialize, Serialize};

use super::guard::{self, Access};

/// The ledger's directory, relative to the data directory.
pub const LEDGER_DIR: &str = "probes";

/// The ledger path, relative to the data directory.
pub const TURNS_FILE: &str = "probes/turns.toml";

/// The lock held for a whole `probes run`, relative to the data directory.
pub const RUN_LOCK_FILE: &str = "probes/turns.lock";

/// The ledger's own lock, relative to the data directory.
pub const LEDGER_LOCK_FILE: &str = "probes/turns.toml.lock";

/// The lock over the captures, relative to the repository root.
pub const CAPTURES_LOCK_FILE: &str = "target/probes/run.lock";

/// Where the ledger was before it moved to the data directory, relative to the repository root.
pub const OLD_TURNS_FILE: &str = "target/probes/turns.toml";

/// `<data>/probes/turns.toml`.
pub fn ledger_path(data_dir: &Path) -> PathBuf {
    data_dir.join(TURNS_FILE)
}

/// Refuses while a ledger lies in the old place ([`OLD_TURNS_FILE`]): the turns in it were spent, and a
/// count that does not contain them would let a run past the cap. Nothing is read or moved; the owner
/// decides.
///
/// # Errors
///
/// Fails with both paths and what to do, or when the old place cannot be looked at.
pub fn refuse_old_ledger(root: &Path, data_dir: &Path) -> anyhow::Result<()> {
    let old = root.join(OLD_TURNS_FILE);
    match fs::symlink_metadata(&old) {
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(err) => return Err(err).with_context(|| format!("checking {}", old.display())),
        Ok(_) => {}
    }
    let new = ledger_path(data_dir);
    let what_to_do = if fs::symlink_metadata(&new).is_ok() {
        format!(
            "{} exists too, so add the old file's numbers under [counts] to it, copy its [[run]] entries over, and delete the old file",
            new.display()
        )
    } else {
        format!(
            "move it to {} (the directory must have mode 0700)",
            new.display()
        )
    };
    bail!(
        "probes run: {} holds turns that were counted before the ledger moved to the data directory, and they must not be lost: {what_to_do}; nothing was spawned (spec 11 §3.2)",
        old.display()
    )
}

/// `File::sync_all`: what was written survives a power loss. A sync takes 20 ms on a Mac, and the fast tier has 100 ms
/// for a test with several reservations, so a test leaves it out unless it asks for it (the slow tier does).
fn sync(file: &File) -> std::io::Result<()> {
    #[cfg(test)]
    if !tests::SYNC.get() {
        return Ok(());
    }
    file.sync_all()
}

/// Makes what was created or renamed in `dir` survive a power loss.
fn sync_dir(dir: &Path) -> anyhow::Result<()> {
    File::open(dir)
        .and_then(|dir| sync(&dir))
        .with_context(|| format!("syncing {}", dir.display()))
}

/// [`guard::create_dirs`], and the same for a directory that was not there.
fn create_synced(dir: &Path) -> anyhow::Result<()> {
    if fs::symlink_metadata(dir).is_ok() {
        return Ok(());
    }
    guard::create_dirs(dir)?;
    dir.parent().map_or(Ok(()), sync_dir)
}

/// Opens (creating it 0600) a lock file. Its contents are never read or written. The file stays, and a
/// symlink is refused.
fn open_lock(path: &Path) -> anyhow::Result<File> {
    guard::open_own(path, Access::Lock)
        .with_context(|| format!("opening the lock file {}", path.display()))
}

/// An exclusive lock, released when dropped (or when the process dies).
#[derive(Debug)]
pub struct RunLock(#[expect(dead_code, reason = "held for its lock")] File);

impl RunLock {
    fn take(path: &Path, busy: &str) -> anyhow::Result<Self> {
        let file = open_lock(path)?;
        match file.try_lock() {
            Ok(()) => Ok(Self(file)),
            Err(TryLockError::WouldBlock) => {
                bail!(
                    "probes run: {busy} ({} is locked); nothing was spawned",
                    path.display()
                )
            }
            Err(TryLockError::Error(err)) => {
                Err(err).with_context(|| format!("locking {}", path.display()))
            }
        }
    }

    /// The lock of one `probes run` invocation over `<data>/probes/`, which is created 0700 if it is
    /// missing.
    ///
    /// # Errors
    ///
    /// Fails when another run holds it, when the directory is a symlink or is open to other users, or on
    /// an I/O error.
    pub fn ledger(data_dir: &Path) -> anyhow::Result<Self> {
        let dir = data_dir.join(LEDGER_DIR);
        guard::refuse_symlinks_below(data_dir, Path::new(LEDGER_DIR))?;
        create_synced(&dir)?;
        let meta =
            fs::symlink_metadata(&dir).with_context(|| format!("checking {}", dir.display()))?;
        if !meta.is_dir() || meta.mode() & 0o077 != 0 {
            bail!(
                "refusing the turn ledger's directory {}: it must be a directory of the owner alone (chmod 700)",
                dir.display()
            );
        }
        Self::take(
            &data_dir.join(RUN_LOCK_FILE),
            "another `probes run` is in progress",
        )
    }

    /// The lock of one `probes run` invocation over `<root>/target/probes/` ([`CAPTURES_LOCK_FILE`]): two data
    /// directories have two ledgers, but the captures of one worktree are in one place.
    ///
    /// # Errors
    ///
    /// Fails when another run holds it, or on an I/O error.
    pub fn captures(root: &Path) -> anyhow::Result<Self> {
        let path = root.join(CAPTURES_LOCK_FILE);
        if let Some(dir) = path.parent() {
            guard::create_dirs(dir)?;
        }
        Self::take(
            &path,
            "another `probes run` of this worktree is in progress",
        )
    }

    /// The vendor profile's lock `<run_root>/provider-<cli>.lock` (spec 05 §4.4 step 1), exclusive:
    /// a canary in the profile would be loaded by any other process that uses it.
    ///
    /// # Errors
    ///
    /// Fails when another process holds it, or on an I/O error.
    pub fn profile(run_root: &Path, cli: &str) -> anyhow::Result<Self> {
        Self::take(
            &run_root.join(format!("provider-{cli}.lock")),
            "the vendor profile is in use",
        )
    }
}

/// One reservation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LedgerRun {
    /// Registry id of the probe.
    pub probe: String,
    /// Milestone label the turns count against.
    pub milestone: String,
    /// Turns reserved (the entry's registry `turns`).
    pub turns: u32,
    /// When, in epoch milliseconds.
    pub at_ms: i64,
}

/// The whole ledger.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct QuotaLedger {
    /// Milestone label → turns used.
    #[serde(default)]
    pub counts: BTreeMap<String, u32>,
    /// Every reservation, oldest first.
    #[serde(default, rename = "run")]
    pub runs: Vec<LedgerRun>,
}

/// Why a reservation was refused (the caller exits 1 and spawns nothing).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QuotaRefusal {
    /// The probe that asked.
    pub probe: String,
    /// The milestone label.
    pub milestone: String,
    /// Turns already used under the label.
    pub used: u32,
    /// Turns the probe would add.
    pub requested: u32,
    /// The cap in force (`--max-turns`).
    pub max_turns: u32,
}

impl fmt::Display for QuotaRefusal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "probes run: {} needs {} turn(s), but milestone {} has used {} of {} (--max-turns); nothing was spawned. Only the owner raises the cap (spec 11 §3.2, G4)",
            self.probe, self.requested, self.milestone, self.used, self.max_turns
        )
    }
}

impl std::error::Error for QuotaRefusal {}

impl QuotaLedger {
    /// Reads the ledger; a missing file is an empty ledger.
    ///
    /// # Errors
    ///
    /// Fails when the file exists but is a symlink or cannot be read or parsed, when it has a key that a ledger
    /// does not have, when it holds no count, or when a label's count is lower than the turns of its recorded runs.
    /// A ledger that lost its counts (a typo in a hand edit, a truncated file) must not read as unused: only a
    /// missing file does, and the tool saves none without a count.
    pub fn load(path: &Path) -> anyhow::Result<Self> {
        let mut text = String::new();
        match guard::open_own(path, Access::Read).and_then(|mut f| f.read_to_string(&mut text)) {
            Ok(_) => {}
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(Self::default()),
            Err(err) => return Err(err).with_context(|| format!("reading {}", path.display())),
        }
        let ledger: Self =
            toml::from_str(&text).with_context(|| format!("parsing {}", path.display()))?;
        ledger
            .check_consistent()
            .with_context(|| format!("reading {}", path.display()))?;
        Ok(ledger)
    }

    /// Every label's count covers the turns of its recorded runs, and there is one.
    fn check_consistent(&self) -> anyhow::Result<()> {
        let mut recorded: BTreeMap<&str, u64> = BTreeMap::new();
        for run in &self.runs {
            *recorded.entry(&run.milestone).or_default() += u64::from(run.turns);
        }
        for (label, turns) in recorded {
            let used = u64::from(self.used(label));
            if used < turns {
                bail!(
                    "the count of milestone {label} is {used}, but its recorded runs add up to {turns}: repair the ledger by hand"
                );
            }
        }
        if self.counts.is_empty() {
            bail!(
                "it holds no count under [counts], which the tool never saves: repair the ledger by hand"
            );
        }
        Ok(())
    }

    /// Writes the ledger (creating its directory 0700), atomically: a new temporary file of its own, 0600,
    /// synced, then renamed over the ledger. The directory is synced too: otherwise the old ledger can be back
    /// after a power loss, although the CLI was started.
    ///
    /// # Errors
    ///
    /// Fails when the file or its directory cannot be written or synced.
    pub fn save(&self, path: &Path) -> anyhow::Result<()> {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let dir = path.parent().unwrap_or(Path::new("."));
        create_synced(dir)?;
        let text = toml::to_string(self).context("serialising the turn ledger")?;
        let n = NEXT.fetch_add(1, Ordering::Relaxed);
        let tmp = path.with_extension(format!("toml.tmp-{}-{n}", std::process::id()));
        let written = (|| -> anyhow::Result<()> {
            let mut file = File::options()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .open(&tmp)
                .with_context(|| format!("creating {}", tmp.display()))?;
            file.write_all(text.as_bytes())
                .and_then(|()| sync(&file))
                .with_context(|| format!("writing {}", tmp.display()))?;
            fs::rename(&tmp, path).with_context(|| format!("renaming to {}", path.display()))?;
            sync_dir(dir)
        })();
        if written.is_err() {
            let _ = fs::remove_file(&tmp);
        }
        written
    }

    /// Turns used under `milestone`.
    pub fn used(&self, milestone: &str) -> u32 {
        self.counts.get(milestone).copied().unwrap_or(0)
    }

    /// Whether `turns` more fit under `max_turns` for `milestone` (no change to the ledger).
    ///
    /// # Errors
    ///
    /// Returns the refusal when `used + turns > max_turns`.
    pub fn check(
        &self,
        probe: &str,
        milestone: &str,
        turns: u32,
        max_turns: u32,
    ) -> Result<(), QuotaRefusal> {
        let used = self.used(milestone);
        if used.saturating_add(turns) > max_turns {
            return Err(QuotaRefusal {
                probe: probe.to_owned(),
                milestone: milestone.to_owned(),
                used,
                requested: turns,
                max_turns,
            });
        }
        Ok(())
    }

    /// [`QuotaLedger::check`], then records the reservation in memory; the caller saves the ledger
    /// before spawning.
    ///
    /// # Errors
    ///
    /// Returns the refusal; the ledger is unchanged then.
    pub fn reserve(
        &mut self,
        probe: &str,
        milestone: &str,
        turns: u32,
        max_turns: u32,
        at_ms: i64,
    ) -> Result<(), QuotaRefusal> {
        self.check(probe, milestone, turns, max_turns)?;
        *self.counts.entry(milestone.to_owned()).or_insert(0) += turns;
        self.runs.push(LedgerRun {
            probe: probe.to_owned(),
            milestone: milestone.to_owned(),
            turns,
            at_ms,
        });
        Ok(())
    }

    /// Loads the ledger at `path`, reserves `turns` for `probe` and saves it again before
    /// returning, under an exclusive lock: the reservation is on disk before the caller spawns, and
    /// two callers never start from the same count.
    ///
    /// # Errors
    ///
    /// Returns the [`QuotaRefusal`] (the file is unchanged then) or an I/O error.
    pub fn reserve_on_disk(
        path: &Path,
        probe: &str,
        milestone: &str,
        turns: u32,
        max_turns: u32,
        at_ms: i64,
    ) -> anyhow::Result<Self> {
        if let Some(dir) = path.parent() {
            create_synced(dir)?;
        }
        let lock_path: PathBuf = path.with_extension("toml.lock");
        let lock = open_lock(&lock_path)?;
        lock.lock()
            .with_context(|| format!("locking {}", lock_path.display()))?;
        let mut ledger = Self::load(path)?;
        ledger
            .reserve(probe, milestone, turns, max_turns, at_ms)
            .map_err(anyhow::Error::new)?;
        ledger.save(path)?;
        Ok(ledger)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    thread_local! {
        /// Whether [`sync`] syncs in this test.
        pub(super) static SYNC: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    }

    #[test]
    fn reservation_past_the_cap_is_refused_and_changes_nothing() {
        let mut ledger = QuotaLedger::default();
        ledger.reserve("PC-1", "P", 39, 40, 1).unwrap();
        let before = ledger.clone();
        let refusal = ledger.reserve("PC-10", "P", 2, 40, 2).unwrap_err();
        assert_eq!(
            (refusal.used, refusal.requested, refusal.max_turns),
            (39, 2, 40)
        );
        assert_eq!(ledger, before);
        ledger.reserve("PC-9", "P", 1, 40, 3).unwrap();
        assert_eq!(ledger.used("P"), 40);
    }

    #[test]
    fn counts_are_kept_per_milestone() {
        let mut ledger = QuotaLedger::default();
        ledger.reserve("PC-1", "P", 40, 40, 1).unwrap();
        ledger.reserve("PC-1", "M2", 1, 40, 2).unwrap();
        assert_eq!(
            (ledger.used("P"), ledger.used("M2"), ledger.used("M4")),
            (40, 1, 0)
        );
    }

    #[test]
    fn ledger_round_trips_and_a_missing_file_is_empty() {
        let dir = std::env::temp_dir().join(format!("xtask-quota-{}", std::process::id()));
        let path = dir.join("turns.toml");
        assert_eq!(QuotaLedger::load(&path).unwrap(), QuotaLedger::default());
        let mut ledger = QuotaLedger::default();
        ledger.reserve("PC-6", "P", 1, 40, 7).unwrap();
        ledger.save(&path).unwrap();
        assert_eq!(QuotaLedger::load(&path).unwrap(), ledger);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_ledger_that_lost_its_counts_is_an_error_not_an_empty_one() {
        let dir = crate::verify::exec::scratch_dir("quota-inconsistent");
        let path = dir.join("turns.toml");
        let run = "[[run]]\nprobe = \"PC-10\"\nmilestone = \"P\"\nturns = 2\nat_ms = 7\n";
        fs::write(&path, run).unwrap();
        let err = QuotaLedger::load(&path).unwrap_err();
        assert!(format!("{err:#}").contains("milestone P"), "{err:#}");
        assert!(QuotaLedger::reserve_on_disk(&path, "PC-1", "P", 1, 40, 8).is_err());
        // A count above the recorded runs is fine: it only over-counts.
        fs::write(&path, format!("[counts]\nP = 5\n\n{run}")).unwrap();
        assert_eq!(QuotaLedger::load(&path).unwrap().used("P"), 5);
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn an_existing_ledger_that_counts_nothing_is_an_error() {
        let dir = crate::verify::exec::scratch_dir("quota-empty");
        let path = dir.join("turns.toml");
        // The tool saves no ledger without a count: these come from a hand edit or an editor that was stopped.
        for text in [
            "",
            "# moved from target/probes\n",
            "[counts]\n",
            "[count]\nP = 40\n",
            "P = 40\n",
            "[counts]\nP = 40\n\n[[runs]]\nprobe = \"PC-1\"\nmilestone = \"P\"\nturns = 1\nat_ms = 1\n",
            "[counts]\nP = 40\n\n[[run]]\nprobe = \"PC-1\"\nmilestone = \"P\"\nturns = 1\nat_ms = 1\nturn = 2\n",
        ] {
            fs::write(&path, text).unwrap();
            let err = QuotaLedger::load(&path);
            assert!(err.is_err(), "{text:?}");
            let err = format!("{:#}", err.unwrap_err());
            assert!(err.contains("turns.toml"), "{text:?}: {err}");
            let reserved = QuotaLedger::reserve_on_disk(&path, "PC-1", "P", 1, 40, 8);
            assert!(reserved.is_err(), "{text:?}");
            assert_eq!(fs::read_to_string(&path).unwrap(), text, "left as it is");
        }
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_held_run_lock_refuses_the_second_holder_until_it_is_dropped() {
        let dir = crate::verify::exec::scratch_dir("quota-lock");
        let held = RunLock::ledger(&dir).unwrap();
        let err = RunLock::ledger(&dir).unwrap_err().to_string();
        assert!(
            err.contains("in progress") && err.contains("nothing was spawned"),
            "{err}"
        );
        drop(held);
        drop(RunLock::ledger(&dir).unwrap());
        let held = RunLock::profile(&dir, "claude").unwrap();
        assert!(dir.join("provider-claude.lock").is_file());
        assert!(RunLock::profile(&dir, "claude").is_err());
        drop(held);
        // A lock file is never followed through a symlink.
        let target = dir.join("target-file");
        fs::write(&target, "x").unwrap();
        std::os::unix::fs::symlink(&target, dir.join("provider-codex.lock")).unwrap();
        assert!(RunLock::profile(&dir, "codex").is_err());
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_ledger_directory_that_others_may_use_is_refused() {
        use std::os::unix::fs::PermissionsExt as _;
        let data = crate::verify::exec::scratch_dir("quota-mode");
        drop(RunLock::ledger(&data).unwrap());
        let dir = data.join(LEDGER_DIR);
        for mode in [0o755, 0o770, 0o701] {
            fs::set_permissions(&dir, fs::Permissions::from_mode(mode)).unwrap();
            let err = RunLock::ledger(&data).unwrap_err().to_string();
            assert!(err.contains("chmod 700"), "{mode:o}: {err}");
        }
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o700)).unwrap();
        drop(RunLock::ledger(&data).unwrap());
        fs::remove_dir_all(&data).unwrap();
    }

    #[test]
    fn neither_the_ledger_nor_a_lock_is_followed_through_a_symlink() {
        use std::os::unix::fs::symlink;
        let dir = crate::verify::exec::scratch_dir("quota-links");
        let target = dir.join("target-file");
        fs::write(&target, "[counts]\nP = 3\n").unwrap();
        let path = dir.join("turns.toml");
        // The ledger: neither a link to a ledger nor a dangling one reads as a count.
        symlink(&target, &path).unwrap();
        assert!(QuotaLedger::load(&path).is_err());
        fs::remove_file(&path).unwrap();
        symlink(dir.join("nowhere"), &path).unwrap();
        assert!(QuotaLedger::load(&path).is_err());
        fs::remove_file(&path).unwrap();
        // The ledger's own lock, dangling: nothing is created at the other end.
        symlink(dir.join("nowhere"), dir.join("turns.toml.lock")).unwrap();
        assert!(QuotaLedger::reserve_on_disk(&path, "PC-1", "P", 1, 40, 1).is_err());
        assert!(!dir.join("nowhere").exists() && !path.exists());
        // The ledger directory.
        let data = dir.join("data");
        fs::create_dir(&data).unwrap();
        fs::create_dir(dir.join("elsewhere")).unwrap();
        symlink(dir.join("elsewhere"), data.join("probes")).unwrap();
        assert!(RunLock::ledger(&data).is_err());
        assert_eq!(fs::read_dir(dir.join("elsewhere")).unwrap().count(), 0);
        assert_eq!(fs::read_to_string(&target).unwrap(), "[counts]\nP = 3\n");
        fs::remove_dir_all(&dir).unwrap();
    }

    /// Every save is synced to the disk, which does not fit the fast tier's 100 ms per test.
    mod slow {
        use super::*;

        #[test]
        fn the_ledger_and_its_locks_are_private_files_in_the_data_directory() {
            use std::os::unix::fs::PermissionsExt as _;
            let data = crate::verify::exec::scratch_dir("quota-data");
            let dir = data.join("probes");
            let mode = |path: &Path| fs::metadata(path).unwrap().permissions().mode() & 0o777;
            let held = RunLock::ledger(&data).unwrap();
            QuotaLedger::reserve_on_disk(&data.join(TURNS_FILE), "PC-1", "P", 1, 40, 1).unwrap();
            let mut names: Vec<String> = fs::read_dir(&dir)
                .unwrap()
                .flatten()
                .map(|e| e.file_name().to_string_lossy().into_owned())
                .collect();
            names.sort();
            assert_eq!(names, ["turns.lock", "turns.toml", "turns.toml.lock"]);
            assert_eq!(mode(&dir), 0o700);
            for name in names {
                assert_eq!(mode(&dir.join(&name)), 0o600, "{name}");
            }
            assert_eq!(fs::read_dir(&data).unwrap().count(), 1, "nothing else");
            drop(held);
            fs::remove_dir_all(&data).unwrap();
        }

        /// After a power loss the rename is there only if the directory was synced. That it is opened for that
        /// is what can be seen from here.
        #[test]
        fn a_ledger_whose_directory_cannot_be_synced_is_not_saved() {
            use std::os::unix::fs::PermissionsExt as _;
            let dir = crate::verify::exec::scratch_dir("quota-sync");
            let path = dir.join("turns.toml");
            let mut ledger = QuotaLedger::default();
            ledger.reserve("PC-6", "P", 1, 40, 7).unwrap();
            ledger.save(&path).unwrap();
            fs::set_permissions(&dir, fs::Permissions::from_mode(0o300)).unwrap();
            let readable = fs::read_dir(&dir).is_ok();
            let saved = ledger.save(&path);
            fs::set_permissions(&dir, fs::Permissions::from_mode(0o700)).unwrap();
            // Root may open everything.
            assert!(readable || saved.is_err());
            assert_eq!(QuotaLedger::load(&path).unwrap(), ledger);
            fs::remove_dir_all(&dir).unwrap();
        }

        /// The real syncs, of the file, its directory and the directory above a new one.
        #[test]
        fn a_ledger_is_saved_and_loaded_with_every_sync() {
            SYNC.set(true);
            let dir = crate::verify::exec::scratch_dir("quota-real-sync");
            let path = dir.join("probes").join("turns.toml");
            let mut ledger = QuotaLedger::default();
            ledger.reserve("PC-6", "P", 1, 40, 7).unwrap();
            ledger.save(&path).unwrap();
            assert_eq!(QuotaLedger::load(&path).unwrap(), ledger);
            let ledger = QuotaLedger::reserve_on_disk(&path, "PC-7", "P", 1, 40, 8).unwrap();
            assert_eq!(ledger.used("P"), 2);
            fs::remove_dir_all(&dir).unwrap();
        }

        #[test]
        fn concurrent_reservations_never_pass_the_cap_or_lose_a_turn() {
            let dir = crate::verify::exec::scratch_dir("quota-threads");
            let path = dir.join("turns.toml");
            let granted = AtomicU64::new(0);
            std::thread::scope(|scope| {
                for _ in 0..4 {
                    scope.spawn(|| {
                        for _ in 0..6 {
                            match QuotaLedger::reserve_on_disk(&path, "PC-1", "P", 1, 15, 1) {
                                Ok(_) => {
                                    granted.fetch_add(1, Ordering::SeqCst);
                                }
                                Err(err) => {
                                    assert!(
                                        err.downcast_ref::<QuotaRefusal>().is_some(),
                                        "{err:#}"
                                    );
                                }
                            }
                        }
                    });
                }
            });
            assert_eq!(granted.load(Ordering::SeqCst), 15);
            let ledger = QuotaLedger::load(&path).unwrap();
            assert_eq!((ledger.used("P"), ledger.runs.len()), (15, 15));
            let mut left: Vec<String> = fs::read_dir(&dir)
                .unwrap()
                .flatten()
                .map(|e| e.file_name().to_string_lossy().into_owned())
                .collect();
            left.sort();
            assert_eq!(left, ["turns.toml", "turns.toml.lock"], "no temporary file");
            fs::remove_dir_all(&dir).unwrap();
        }

        #[test]
        fn reservations_on_disk_only_grow_and_a_refusal_leaves_the_file_alone() {
            let dir = std::env::temp_dir().join(format!("xtask-quota-disk-{}", std::process::id()));
            let path = dir.join("turns.toml");
            let _ = fs::remove_dir_all(&dir);
            QuotaLedger::reserve_on_disk(&path, "PC-1", "P", 39, 40, 1).unwrap();
            let before = fs::read_to_string(&path).unwrap();
            let err = QuotaLedger::reserve_on_disk(&path, "PC-10", "P", 2, 40, 2).unwrap_err();
            assert!(err.downcast_ref::<QuotaRefusal>().is_some(), "{err}");
            assert_eq!(fs::read_to_string(&path).unwrap(), before);
            // The count another process saved meanwhile is where the next reservation starts.
            let mut other = QuotaLedger::load(&path).unwrap();
            other.reserve("PC-9", "P", 1, 40, 3).unwrap();
            other.save(&path).unwrap();
            let ledger = QuotaLedger::reserve_on_disk(&path, "PC-6", "M2", 1, 40, 4).unwrap();
            assert_eq!((ledger.used("P"), ledger.used("M2")), (40, 1));
            let _ = fs::remove_dir_all(&dir);
        }
    }
}
