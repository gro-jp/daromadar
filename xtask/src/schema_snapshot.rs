//! `cargo xtask schema-snapshot [--check]` (spec 11 §3.1, spec 13 Tests): runs `daromadar-store-pg`'s integration
//! test `migrate_from_empty_matches_snapshot` with `DAROMADAR_IT_REQUIRED=1`. The test always writes the catalogue
//! dump of a freshly migrated database to `<target dir>/tmp/schema.snapshot.actual` (its `CARGO_TARGET_TMPDIR`; this
//! repository sets no `build.build-dir`) and then compares it with `crates/daromadar-store-pg/testdata/schema.snapshot`.
//!
//! - `--check` passes exactly when the test passes.
//! - Without `--check`, the actual file is copied over the snapshot when this run wrote it, whatever the comparison
//!   said; any other failure (no PostgreSQL, a build error) is an error. A stale actual file is removed before the
//!   run, so only this run's dump is ever copied.
//!
//! No integration variable beyond `DAROMADAR_IT_PG_URL` is needed (spec 11 decision 64). Like `verify --full`, the
//! command reads `.config/it.env` when it exists and sets `DAROMADAR_IT_REQUIRED=1` on top; the target directory
//! comes from `cargo metadata`.

use std::path::{Path, PathBuf};

use anyhow::Context as _;
use clap::Args;

use crate::output;
use crate::verify::exec::{Cmd, Exec, SystemExec, workspace_root};

/// The committed snapshot, relative to the workspace root.
pub const SNAPSHOT: &str = "crates/daromadar-store-pg/testdata/schema.snapshot";

/// The file the test writes inside `CARGO_TARGET_TMPDIR` (`<target dir>/tmp`).
pub const ACTUAL: &str = "schema.snapshot.actual";

/// The nextest filter that selects the one test.
pub const TEST_FILTER: &str = "test(=snapshot::migrate_from_empty_matches_snapshot)";

/// Arguments of `cargo xtask schema-snapshot`.
#[derive(Debug, Clone, Default, Args)]
pub struct SchemaSnapshotArgs {
    /// Compare with the committed snapshot instead of rewriting it.
    #[arg(long)]
    pub check: bool,
}

/// The command that runs `migrate_from_empty_matches_snapshot`, with a missing PostgreSQL made a failure.
pub fn test_command() -> Cmd {
    Cmd::cargo([
        "nextest",
        "run",
        "--package",
        "daromadar-store-pg",
        "--all-features",
        "--profile",
        "integration",
        "--test",
        "integration",
        "--locked",
        "--no-tests=fail",
        "-E",
        TEST_FILTER,
    ])
    .env(crate::it::REQUIRED, "1")
}

/// Where the test writes its dump: `<target dir>/tmp/schema.snapshot.actual`.
pub fn actual_path(target_dir: &Path) -> PathBuf {
    target_dir.join("tmp").join(ACTUAL)
}

/// Regenerates or checks the schema snapshot.
///
/// # Errors
///
/// When `.config/it.env` is invalid, `cargo metadata` fails, or [`run_with`] fails.
pub fn run(args: SchemaSnapshotArgs) -> anyhow::Result<()> {
    let root = workspace_root();
    let it_env = crate::verify::load_it_env(&root)?;
    if let Some(values) = &it_env {
        // Names only: the values may hold passwords.
        let names: Vec<&str> = values.keys().map(String::as_str).collect();
        output::notice(&format!(
            "schema-snapshot: loaded {} ({})",
            crate::verify::IT_ENV_FILE,
            names.join(", ")
        ));
    }
    let env = crate::verify::full_env(it_env);
    let target = target_dir(&root)?;
    let mut exec = SystemExec::with_env(&env);
    run_with(&mut exec, &root, &target, args.check)
}

/// The target directory of the workspace at `root`, from `cargo metadata`.
fn target_dir(root: &Path) -> anyhow::Result<PathBuf> {
    let metadata = cargo_metadata::MetadataCommand::new()
        .manifest_path(root.join("Cargo.toml"))
        .no_deps()
        .other_options(vec!["--locked".to_owned()])
        .exec()
        .context("running `cargo metadata --no-deps --locked`")?;
    Ok(metadata.target_directory.into_std_path_buf())
}

/// Runs the test through `exec` and applies the rule of the module docs, with the snapshot under `root` and the
/// actual file under `target_dir`.
///
/// # Errors
///
/// `--check`: when the test fails or cannot be started. Without `--check`: when this run wrote no actual file, or
/// the copy fails.
pub fn run_with(
    exec: &mut dyn Exec,
    root: &Path,
    target_dir: &Path,
    check: bool,
) -> anyhow::Result<()> {
    let actual = actual_path(target_dir);
    match std::fs::remove_file(&actual) {
        Ok(()) => {}
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
        Err(err) => {
            return Err(err).with_context(|| format!("removing the stale {}", actual.display()));
        }
    }
    let cmd = test_command();
    let status = exec
        .status(&cmd)
        .with_context(|| format!("running `{}`", cmd.display()))?;
    if check {
        if status.success() {
            output::notice(&format!(
                "schema-snapshot: {SNAPSHOT} matches the migrations"
            ));
            return Ok(());
        }
        anyhow::bail!(
            "schema snapshot check failed ({status}): {SNAPSHOT} differs from a freshly migrated database, or the \
             test could not run (is DAROMADAR_IT_PG_URL set?); after reviewing the change, run `cargo xtask \
             schema-snapshot`"
        );
    }
    if !actual.is_file() {
        anyhow::bail!(
            "`{}` wrote no {} ({status}): the test did not reach the dump (is DAROMADAR_IT_PG_URL set and the \
             server reachable?)",
            cmd.display(),
            actual.display()
        );
    }
    let snapshot = root.join(SNAPSHOT);
    std::fs::copy(&actual, &snapshot)
        .with_context(|| format!("copying {} over {}", actual.display(), snapshot.display()))?;
    output::notice(&format!(
        "schema-snapshot: wrote {SNAPSHOT} from {} (the test {})",
        actual.display(),
        if status.success() {
            "found no difference"
        } else {
            "reported a difference"
        }
    ));
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::verify::exec::{Output, SpawnError, Status, scratch_dir};

    /// Plays the test: optionally writes `dump` as the actual file, then exits with `code`.
    struct FakeTest {
        actual: PathBuf,
        dump: Option<&'static str>,
        code: i32,
        seen: Vec<Cmd>,
    }

    impl Exec for FakeTest {
        fn status(&mut self, cmd: &Cmd) -> Result<Status, SpawnError> {
            self.seen.push(cmd.clone());
            if let Some(dump) = self.dump {
                std::fs::create_dir_all(self.actual.parent().unwrap()).unwrap();
                std::fs::write(&self.actual, dump).unwrap();
            }
            Ok(Status::code(self.code))
        }

        fn output(&mut self, cmd: &Cmd) -> Result<Output, SpawnError> {
            let status = self.status(cmd)?;
            Ok(Output {
                status,
                stdout: String::new(),
                stderr: String::new(),
            })
        }
    }

    fn workspace(name: &str) -> (PathBuf, PathBuf) {
        let root = scratch_dir(name);
        std::fs::create_dir_all(root.join(SNAPSHOT).parent().unwrap()).unwrap();
        std::fs::write(root.join(SNAPSHOT), "old\n").unwrap();
        let target = root.join("target");
        (root, target)
    }

    fn fake(target: &Path, dump: Option<&'static str>, code: i32) -> FakeTest {
        FakeTest {
            actual: actual_path(target),
            dump,
            code,
            seen: Vec::new(),
        }
    }

    #[test]
    fn the_command_runs_one_test_with_required_services() {
        let shown = test_command().display();
        assert_eq!(
            shown,
            "DAROMADAR_IT_REQUIRED=1 cargo nextest run --package daromadar-store-pg --all-features --profile \
             integration --test integration --locked --no-tests=fail -E \
             'test(=snapshot::migrate_from_empty_matches_snapshot)'"
        );
        assert_eq!(
            actual_path(Path::new("/w/target")),
            Path::new("/w/target/tmp/schema.snapshot.actual")
        );
    }

    /// Spec 11 Tests: after a migration changed a column, `--check` fails; `schema-snapshot` copies the run's dump
    /// over the snapshot; then `--check` passes.
    #[test]
    fn check_fails_then_regenerate_then_check_passes() {
        let (root, target) = workspace("schema-snapshot-cycle");
        let mut changed = fake(&target, Some("new\n"), 100);
        let err = run_with(&mut changed, &root, &target, true).unwrap_err();
        assert!(
            err.to_string().contains("cargo xtask schema-snapshot"),
            "{err}"
        );
        assert_eq!(
            std::fs::read_to_string(root.join(SNAPSHOT)).unwrap(),
            "old\n"
        );

        let mut regenerate = fake(&target, Some("new\n"), 100);
        run_with(&mut regenerate, &root, &target, false).unwrap();
        assert_eq!(
            std::fs::read_to_string(root.join(SNAPSHOT)).unwrap(),
            "new\n"
        );
        assert_eq!(regenerate.seen, vec![test_command()]);

        let mut matching = fake(&target, Some("new\n"), 0);
        run_with(&mut matching, &root, &target, true).unwrap();
        std::fs::remove_dir_all(&root).unwrap();
    }

    /// A run that never reached the dump (PostgreSQL missing, build error) is an error and changes nothing, also
    /// when an older actual file is lying around.
    #[test]
    fn regenerate_without_a_fresh_dump_fails() {
        let (root, target) = workspace("schema-snapshot-nodump");
        std::fs::create_dir_all(target.join("tmp")).unwrap();
        std::fs::write(actual_path(&target), "stale\n").unwrap();
        let mut broken = fake(&target, None, 101);
        let err = run_with(&mut broken, &root, &target, false).unwrap_err();
        assert!(err.to_string().contains("wrote no"), "{err}");
        assert!(
            !actual_path(&target).exists(),
            "the stale file was removed first"
        );
        assert_eq!(
            std::fs::read_to_string(root.join(SNAPSHOT)).unwrap(),
            "old\n"
        );
        let mut broken = fake(&target, None, 101);
        assert!(run_with(&mut broken, &root, &target, true).is_err());
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn regenerate_when_nothing_changed_rewrites_the_same_text() {
        let (root, target) = workspace("schema-snapshot-same");
        let mut same = fake(&target, Some("old\n"), 0);
        run_with(&mut same, &root, &target, false).unwrap();
        assert_eq!(
            std::fs::read_to_string(root.join(SNAPSHOT)).unwrap(),
            "old\n"
        );
        std::fs::remove_dir_all(&root).unwrap();
    }
}
