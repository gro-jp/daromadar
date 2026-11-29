//! `cargo xtask verify --release`: the shipped binaries contain no test or dev code (spec 11 §7.4,
//! spec 00 §3.4 and R8).
//!
//! Steps, in order:
//!
//! 1. **Feature check.** For `daromadar-cli`, `tijori-cli` and `daromadar-daemon` and each triple of
//!    [`GRAPH_TARGETS`]: `cargo tree -p <pkg> --target <triple> -e features,normal,build --locked
//!    --prefix none --format "{p}|{f}"` with default features. It fails when any workspace package
//!    in that closure has a member of [`TEST_FEATURES`] enabled, or when `tijori-core` has `reveal`
//!    enabled in the closure of `daromadar-cli` or `daromadar-daemon` (R8(d); only `tijori-cli` may
//!    enable it).
//! 2. **Builds.** `cargo build --release --locked -p daromadar-cli`, then `cargo build --release
//!    --locked -p tijori-cli`, as two invocations: one command naming both would unify features and
//!    compile `tijori-core/reveal` into `daromadar`.
//! 3. **Dev guard.** A differential check of the built `daromadar serve --check` in a private scratch
//!    tree (every directory 0700; `daromadar.toml`, a minimal `policy.toml` and `routing.toml`).
//!    First the control run with [`BASELINE_CONFIG`] (no `[dev]` table) must exit 0: exit 78 has
//!    many causes (spec 09 §9.2: unsafe permissions on `<data>`, a missing or invalid config file,
//!    …), so 78 proves something only when the same layout without `[dev]` is accepted. Then the run
//!    with [`DEV_CONFIG`] must exit 78 (CONFIG) and name the key, [`DEV_KEY_MARKER`], on standard
//!    error (spec 00 §3.4). `DAROMADAR_CRASHPOINT`, the other trigger of the guard, is removed from
//!    both children's environment so it cannot produce the 78 instead.
//!
//! The check is part of every milestone close from M2 on; before that the shipped binaries are
//! skeletons, so `verify --release` prints "skipped until M2" ([`RELEASE_CHECK_ENABLED`]). The
//! functions are complete and unit-tested on recorded `cargo tree` output now.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use anyhow::{Context as _, bail};

use crate::coverage::gates;
use crate::output;
use crate::verify::exec::{Cmd, Exec};

/// False until the release check is switched on at M2 (`m2-slice` sets it to `true` together with
/// `daromadar serve --check`). While false, `verify --release` reports "skipped until M2".
pub const RELEASE_CHECK_ENABLED: bool = false;

/// The milestone that switches the release check on.
pub const RELEASE_CHECK_MILESTONE: &str = "M2";

/// The four triples of `deny.toml [graph] targets` and `cargo xtask dag` (spec 00 §3.2).
pub const GRAPH_TARGETS: [&str; 4] = [
    "x86_64-apple-darwin",
    "aarch64-apple-darwin",
    "x86_64-unknown-linux-gnu",
    "aarch64-unknown-linux-gnu",
];

/// Test and dev features that must never reach a shipped build (spec 00 R8, spec 11 §7.4).
pub const TEST_FEATURES: [&str; 5] = ["test-util", "testkit", "mock", "dev-tools", "scripted-cli"];

/// The shipped binary packages, each built in its own invocation.
pub const SHIPPED: [&str; 2] = ["daromadar-cli", "tijori-cli"];

/// Packages whose closure is checked (the shipped ones plus the daemon, for R8(d)).
pub const CHECKED: [&str; 3] = ["daromadar-cli", "tijori-cli", "daromadar-daemon"];

/// Packages allowed to have `tijori-core/reveal` in their closure.
pub const REVEAL_ALLOWED: [&str; 1] = ["tijori-cli"];

/// The `cargo tree` command of step 1 for one package and triple.
pub fn tree_command(package: &str, triple: &str) -> Cmd {
    Cmd::cargo([
        "tree",
        "-p",
        package,
        "--target",
        triple,
        "-e",
        "features,normal,build",
        "--locked",
        "--prefix",
        "none",
        "--format",
        "{p}|{f}",
    ])
}

/// The build commands of step 2: one `cargo build` per shipped package, never one naming both.
pub fn build_commands() -> Vec<Cmd> {
    SHIPPED
        .iter()
        .map(|package| Cmd::cargo(["build", "--release", "--locked", "-p", package]))
        .collect()
}

/// One package line of `cargo tree --format "{p}|{f}"`: name and enabled features.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TreeEntry {
    /// Package name.
    pub name: String,
    /// Enabled features.
    pub features: BTreeSet<String>,
}

/// Parses `cargo tree --prefix none --format "{p}|{f}"` output. Feature-node lines
/// (`serde feature "std"`) carry no `|` and are skipped; a trailing ` (*)` (already shown) is
/// ignored.
pub fn parse_tree(text: &str) -> Vec<TreeEntry> {
    text.lines()
        .filter_map(|line| {
            let line = line.trim();
            let (package, features) = line.split_once('|')?;
            let name = package.split_whitespace().next()?.to_owned();
            let features = features.trim().trim_end_matches("(*)").trim();
            Some(TreeEntry {
                name,
                features: features
                    .split(',')
                    .map(str::trim)
                    .filter(|f| !f.is_empty())
                    .map(str::to_owned)
                    .collect(),
            })
        })
        .collect()
}

/// The problems in one package's closure (empty when clean).
pub fn check_closure(package: &str, triple: &str, entries: &[TreeEntry]) -> Vec<String> {
    let mut problems = BTreeSet::new();
    for entry in entries {
        if gates::find(&entry.name).is_none() {
            continue; // only workspace packages define TEST_FEATURES
        }
        for feature in TEST_FEATURES {
            if entry.features.contains(feature) {
                problems.insert(format!(
                    "{package} [{triple}]: workspace package `{}` has test/dev feature `{feature}` enabled",
                    entry.name
                ));
            }
        }
        if entry.name == "tijori-core"
            && entry.features.contains("reveal")
            && !REVEAL_ALLOWED.contains(&package)
        {
            problems.insert(format!(
                "{package} [{triple}]: `tijori-core/reveal` is enabled; only tijori-cli may enable it (R8(d))"
            ));
        }
    }
    problems.into_iter().collect()
}

/// Step 1: runs the `cargo tree` commands and checks every closure.
///
/// # Errors
///
/// When `cargo tree` fails or any closure has a problem.
pub fn check_features(exec: &mut dyn Exec) -> anyhow::Result<()> {
    let mut problems = Vec::new();
    for package in CHECKED {
        for triple in GRAPH_TARGETS {
            let cmd = tree_command(package, triple);
            let out = exec
                .output(&cmd)
                .with_context(|| format!("running `{cmd}`"))?;
            if !out.status.success() {
                bail!("`{cmd}` failed ({}): {}", out.status, out.stderr.trim());
            }
            problems.extend(check_closure(package, triple, &parse_tree(&out.stdout)));
        }
    }
    if problems.is_empty() {
        output::notice("verify --release: no test or dev feature in the shipped closures");
        Ok(())
    } else {
        bail!(
            "verify --release: test or dev code would ship:\n  {}",
            problems.join("\n  ")
        )
    }
}

/// The control run's `daromadar.toml`: no `[dev]` table, so a release build must accept the layout.
pub const BASELINE_CONFIG: &str = "# verify --release control run: no dev table\n";

/// The `daromadar.toml` that must make a release build refuse to start (spec 00 §3.4).
pub const DEV_CONFIG: &str = "# verify --release dev run\n[dev]\ntools = true\n";

/// The minimal `policy.toml` of the scratch tree (spec 07 §6.1: `version` is the only required
/// key; the default preset applies).
pub const POLICY_CONFIG: &str = "version = 1\n";

/// The minimal `routing.toml` of the scratch tree (spec 05 §11).
pub const ROUTING_CONFIG: &str = "version = 1\n";

/// What the refusal must name on standard error: the offending key (spec 00 §3.4).
pub const DEV_KEY_MARKER: &str = "[dev]";

/// The other trigger of the dev guard; removed from the children so only `[dev]` can cause the 78.
pub const CRASHPOINT_VAR: &str = "DAROMADAR_CRASHPOINT";

/// The exit status `serve --check` must return for [`DEV_CONFIG`] (78 CONFIG, spec 09 §9.2).
pub const EXPECTED_EXIT: i32 = 78;

/// Step 3's command, for a binary and a scratch directory holding `config/` and `data/`.
pub fn serve_check_command(binary: &Path, scratch: &Path) -> Cmd {
    Cmd::new(binary.display().to_string())
        .args([
            "--config-dir".to_owned(),
            scratch.join("config").display().to_string(),
            "--data-dir".to_owned(),
            scratch.join("data").display().to_string(),
            "serve".to_owned(),
            "--check".to_owned(),
        ])
        .env_remove(CRASHPOINT_VAR)
}

/// Creates `dir` (and missing parents) with mode 0700 on Unix, so `serve --check`'s permission check
/// (spec 09 §10 step 2) cannot be the reason it exits 78.
fn private_dir(dir: &Path) -> std::io::Result<()> {
    let mut builder = std::fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt as _;
        builder.mode(0o700);
    }
    builder.create(dir)
}

/// Builds the scratch tree under `scratch`: `config/` with `daromadar.toml` = `daromadar_toml`,
/// [`POLICY_CONFIG`] and [`ROUTING_CONFIG`], and an empty `data/`, every directory 0700.
fn write_scratch(scratch: &Path, daromadar_toml: &str) -> std::io::Result<()> {
    private_dir(scratch)?;
    private_dir(&scratch.join("config"))?;
    private_dir(&scratch.join("data"))?;
    let config = scratch.join("config");
    std::fs::write(config.join("daromadar.toml"), daromadar_toml)?;
    std::fs::write(config.join("policy.toml"), POLICY_CONFIG)?;
    std::fs::write(config.join("routing.toml"), ROUTING_CONFIG)
}

/// The scratch directory of one release check.
fn scratch_path() -> PathBuf {
    std::env::temp_dir().join(format!("daromadar-release-check-{}", std::process::id()))
}

/// Step 3: the control run without `[dev]` exits 0, then the run with `[dev] tools = true` exits 78
/// and names `[dev]` (see the module documentation).
///
/// # Errors
///
/// When the scratch tree cannot be written, the binary cannot be run, the control run fails, or the
/// dev run exits otherwise or does not name the key.
pub fn serve_check(exec: &mut dyn Exec, target_dir: &Path) -> anyhow::Result<()> {
    let scratch = scratch_path();
    let _ = std::fs::remove_dir_all(&scratch);
    let result = serve_check_in(exec, target_dir, &scratch);
    let _ = std::fs::remove_dir_all(&scratch);
    result
}

fn serve_check_in(exec: &mut dyn Exec, target_dir: &Path, scratch: &Path) -> anyhow::Result<()> {
    let binary = target_dir.join("release").join("daromadar");
    let cmd = serve_check_command(&binary, scratch);
    write_scratch(scratch, BASELINE_CONFIG)
        .with_context(|| format!("preparing {}", scratch.display()))?;
    let control = exec
        .output(&cmd)
        .with_context(|| format!("running `{cmd}`"))?;
    if !control.status.success() {
        bail!(
            "verify --release: control run failed: `{cmd}` without a [dev] table ended with {}; the \
             scratch layout is not valid, so exit {EXPECTED_EXIT} would prove nothing: {}",
            control.status,
            control.stderr.trim()
        );
    }
    std::fs::write(scratch.join("config/daromadar.toml"), DEV_CONFIG)
        .with_context(|| format!("writing {}", scratch.display()))?;
    let out = exec
        .output(&cmd)
        .with_context(|| format!("running `{cmd}`"))?;
    if out.status.code != Some(EXPECTED_EXIT) {
        bail!(
            "verify --release: `{cmd}` with `[dev] tools = true` ended with {}, expected exit {EXPECTED_EXIT} \
             (the release build must refuse the dev table): {}",
            out.status,
            out.stderr.trim()
        );
    }
    if !out.stderr.contains(DEV_KEY_MARKER) {
        bail!(
            "verify --release: `{cmd}` with `[dev] tools = true` exited {EXPECTED_EXIT}, but its error \
             does not name `{DEV_KEY_MARKER}`, so it refused for another reason: {}",
            out.stderr.trim()
        );
    }
    output::notice(
        "verify --release: `serve --check` accepts the layout and refuses `[dev] tools = true` (exit 78)",
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::verify::exec::fake::FakeExec;

    const CLEAN: &str = "\
daromadar-cli v0.0.0 (/w/crates/daromadar-cli)|age,default
daromadar-daemon feature \"age\"
daromadar-daemon v0.0.0 (/w/crates/daromadar-daemon)|age
tijori-core v0.0.0 (/w/crates/tijori-core)|age,fs
serde v1.0.229|default,derive,std
serde v1.0.229|default,derive,std (*)
tokio v1.54.1|full,test-util
";

    #[test]
    fn tree_lines_are_parsed() {
        let entries = parse_tree(CLEAN);
        assert_eq!(entries.len(), 6);
        assert_eq!(entries[0].name, "daromadar-cli");
        assert_eq!(
            entries[0].features,
            ["age", "default"].iter().map(|s| (*s).to_owned()).collect()
        );
        assert_eq!(entries[4].features.len(), 3, "trailing (*) is stripped");
        let empty = parse_tree("cargo-platform v0.3.3|\n");
        assert!(empty[0].features.is_empty());
    }

    #[test]
    fn a_clean_closure_passes_even_with_external_test_util() {
        // tokio's own `test-util` is not a workspace feature and does not count.
        assert!(
            check_closure("daromadar-cli", "x86_64-apple-darwin", &parse_tree(CLEAN)).is_empty()
        );
    }

    #[test]
    fn every_test_feature_is_detected() {
        for feature in TEST_FEATURES {
            let text = format!("daromadar-tools v0.0.0 (/w/crates/daromadar-tools)|{feature}\n");
            let problems =
                check_closure("daromadar-cli", "x86_64-apple-darwin", &parse_tree(&text));
            assert_eq!(problems.len(), 1, "{feature}");
            assert!(problems[0].contains(feature));
        }
    }

    #[test]
    fn spec_fixtures_for_the_release_check() {
        let daemon_dev = "daromadar-daemon v0.0.0 (/w/crates/daromadar-daemon)|dev-tools\n";
        assert!(!check_closure("daromadar-cli", "t", &parse_tree(daemon_dev)).is_empty());
        let tools_dev = "daromadar-tools v0.0.0 (/w/crates/daromadar-tools)|dev-tools\n";
        assert!(!check_closure("daromadar-cli", "t", &parse_tree(tools_dev)).is_empty());
        let scripted = "daromadar-providers v0.0.0 (/w/crates/daromadar-providers)|scripted-cli\n";
        assert!(!check_closure("daromadar-cli", "t", &parse_tree(scripted)).is_empty());
        let testkit = "tijori-core v0.0.0 (/w/crates/tijori-core)|age,testkit\n";
        assert!(!check_closure("tijori-cli", "t", &parse_tree(testkit)).is_empty());
    }

    #[test]
    fn reveal_is_allowed_only_under_tijori_cli() {
        let reveal = "tijori-core v0.0.0 (/w/crates/tijori-core)|age,fs,reveal\n";
        assert!(check_closure("tijori-cli", "t", &parse_tree(reveal)).is_empty());
        let cli = check_closure("daromadar-cli", "t", &parse_tree(reveal));
        assert_eq!(cli.len(), 1);
        assert!(cli[0].contains("R8(d)"));
        assert_eq!(
            check_closure("daromadar-daemon", "t", &parse_tree(reveal)).len(),
            1
        );
    }

    #[test]
    fn build_plan_has_one_invocation_per_shipped_package() {
        let builds = build_commands();
        let lines: Vec<String> = builds.iter().map(Cmd::display).collect();
        assert_eq!(
            lines,
            [
                "cargo build --release --locked -p daromadar-cli",
                "cargo build --release --locked -p tijori-cli",
            ]
        );
        for cmd in &builds {
            let named = cmd
                .args
                .iter()
                .filter(|a| SHIPPED.contains(&a.as_str()))
                .count();
            assert_eq!(named, 1, "{cmd}");
            assert!(!cmd.args.contains(&"--workspace".to_owned()));
        }
    }

    #[test]
    fn tree_command_matches_spec_00_section_3_4() {
        assert_eq!(
            tree_command("daromadar-cli", "x86_64-apple-darwin").display(),
            "cargo tree -p daromadar-cli --target x86_64-apple-darwin -e features,normal,build \
             --locked --prefix none --format '{p}|{f}'"
        );
    }

    #[test]
    fn check_features_runs_every_package_and_triple() {
        let mut exec = FakeExec::new();
        for _ in 0..CHECKED.len() * GRAPH_TARGETS.len() {
            exec.reply(0, CLEAN, "");
        }
        check_features(&mut exec).unwrap();
        assert_eq!(exec.seen.len(), 12);
        let mut exec = FakeExec::new();
        exec.reply(0, "tijori-core v0.0.0 (/w)|reveal\n", "");
        let err = check_features(&mut exec).unwrap_err();
        assert!(err.to_string().contains("tijori-core/reveal"));
        let mut exec = FakeExec::new();
        exec.reply(101, "", "error: lock file needs update");
        assert!(check_features(&mut exec).is_err());
    }

    #[test]
    fn serve_check_requires_exit_78() {
        let mut exec = FakeExec::new();
        exec.reply(0, "", "")
            .reply(78, "", "configuration error: [dev] needs a dev-tools build");
        assert!(serve_check(&mut exec, Path::new("/t")).is_ok());
        let cmd = &exec.seen[0];
        assert_eq!(cmd.program, "/t/release/daromadar");
        assert_eq!(&cmd.args[cmd.args.len() - 2..], ["serve", "--check"]);
        for cmd in &exec.seen {
            assert!(cmd.env_remove.contains(&CRASHPOINT_VAR.to_owned()));
            assert!(cmd.env.iter().all(|(k, _)| k != CRASHPOINT_VAR));
        }
        // The dev run exits 0: the guard is missing.
        let mut exec = FakeExec::new();
        exec.reply(0, "", "").reply(0, "", "");
        assert!(serve_check(&mut exec, Path::new("/t")).is_err());
        let mut exec = FakeExec::new();
        exec.not_found();
        assert!(serve_check(&mut exec, Path::new("/t")).is_err());
    }

    /// An [`Exec`] that answers from a script and, at each call, records what the scratch tree of
    /// the command looks like (its `--config-dir` and `--data-dir`).
    struct ScratchProbe {
        replies: Vec<(i32, &'static str)>,
        seen: Vec<Snapshot>,
    }

    #[derive(Debug)]
    struct Snapshot {
        dev_config: bool,
        policy: bool,
        routing: bool,
        private: bool,
    }

    impl Exec for ScratchProbe {
        fn status(
            &mut self,
            cmd: &Cmd,
        ) -> Result<crate::verify::exec::Status, crate::verify::exec::SpawnError> {
            self.output(cmd).map(|o| o.status)
        }

        fn output(
            &mut self,
            cmd: &Cmd,
        ) -> Result<crate::verify::exec::Output, crate::verify::exec::SpawnError> {
            let arg = |flag: &str| {
                let at = cmd.args.iter().position(|a| a == flag).unwrap();
                PathBuf::from(&cmd.args[at + 1])
            };
            let (config, data) = (arg("--config-dir"), arg("--data-dir"));
            let private = |dir: &Path| {
                #[cfg(unix)]
                {
                    use std::os::unix::fs::PermissionsExt as _;
                    std::fs::metadata(dir).unwrap().permissions().mode() & 0o077 == 0
                }
                #[cfg(not(unix))]
                {
                    dir.is_dir()
                }
            };
            self.seen.push(Snapshot {
                dev_config: std::fs::read_to_string(config.join("daromadar.toml"))
                    .unwrap()
                    .contains("[dev]"),
                policy: config.join("policy.toml").is_file(),
                routing: config.join("routing.toml").is_file(),
                private: private(&config) && private(&data) && private(config.parent().unwrap()),
            });
            let (code, stderr) = self.replies.remove(0);
            Ok(crate::verify::exec::Output {
                status: crate::verify::exec::Status::code(code),
                stdout: String::new(),
                stderr: stderr.to_owned(),
            })
        }
    }

    fn probe(
        replies: Vec<(i32, &'static str)>,
        scratch: &Path,
    ) -> (anyhow::Result<()>, ScratchProbe) {
        let mut exec = ScratchProbe {
            replies,
            seen: Vec::new(),
        };
        let _ = std::fs::remove_dir_all(scratch);
        let result = serve_check_in(&mut exec, Path::new("/t"), scratch);
        // `scratch` sits inside a per-test scratch_dir; remove that whole directory.
        let _ = std::fs::remove_dir_all(scratch.parent().unwrap_or(scratch));
        (result, exec)
    }

    #[test]
    fn serve_check_scratch_is_private_and_complete() {
        let scratch = crate::verify::exec::scratch_dir("release-private").join("tree");
        let (result, exec) = probe(
            vec![
                (0, ""),
                (78, "configuration error: [dev] requires a dev-tools build"),
            ],
            &scratch,
        );
        result.unwrap();
        assert_eq!(exec.seen.len(), 2);
        for snap in &exec.seen {
            assert!(snap.policy && snap.routing && snap.private, "{snap:?}");
        }
        assert!(
            !exec.seen[0].dev_config,
            "the control run has no [dev] table"
        );
        assert!(exec.seen[1].dev_config);
    }

    #[test]
    fn serve_check_rejects_78_for_another_reason() {
        let scratch = crate::verify::exec::scratch_dir("release-other-78").join("tree");
        let (result, _) = probe(
            vec![
                (0, ""),
                (78, "configuration error: unsafe permissions on /x/data"),
            ],
            &scratch,
        );
        let err = result.unwrap_err().to_string();
        assert!(err.contains("does not name `[dev]`"), "{err}");
    }

    #[test]
    fn serve_check_rejects_a_failed_control_run() {
        let scratch = crate::verify::exec::scratch_dir("release-control").join("tree");
        let (result, exec) = probe(vec![(78, "unsafe permissions on <data>")], &scratch);
        let err = result.unwrap_err().to_string();
        assert!(err.contains("control run failed"), "{err}");
        assert_eq!(exec.seen.len(), 1);
        assert!(
            !exec.seen[0].dev_config,
            "no command ran with the dev config"
        );
    }

    #[test]
    fn serve_check_accepts_a_guard_naming_dev() {
        let scratch = crate::verify::exec::scratch_dir("release-accept").join("tree");
        let (result, exec) = probe(
            vec![
                (0, ""),
                (78, "configuration error: [dev] requires a dev-tools build"),
            ],
            &scratch,
        );
        assert!(result.is_ok());
        assert_eq!(exec.seen.len(), 2);
    }
}
