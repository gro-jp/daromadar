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
//! 3. **Dev guard.** The built `daromadar serve --check`, given a config with `[dev] tools = true`,
//!    must exit 78 (CONFIG, spec 09 §9.2).
//!
//! The check is part of every milestone close from M2 on; before that the shipped binaries are
//! skeletons, so `verify --release` prints "skipped until M2" ([`RELEASE_CHECK_ENABLED`]). The
//! functions are complete and unit-tested on recorded `cargo tree` output now.

use std::collections::BTreeSet;
use std::path::Path;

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

/// The `daromadar.toml` that must make a release build refuse to start (spec 00 §3.4).
pub const DEV_CONFIG: &str = "[dev]\ntools = true\n";

/// The exit status `serve --check` must return for [`DEV_CONFIG`] (78 CONFIG, spec 09 §9.2).
pub const EXPECTED_EXIT: i32 = 78;

/// Step 3's command, for a binary and a scratch directory holding `config/` and `data/`.
pub fn serve_check_command(binary: &Path, scratch: &Path) -> Cmd {
    Cmd::new(binary.display().to_string()).args([
        "--config-dir".to_owned(),
        scratch.join("config").display().to_string(),
        "--data-dir".to_owned(),
        scratch.join("data").display().to_string(),
        "serve".to_owned(),
        "--check".to_owned(),
    ])
}

/// Step 3: `daromadar serve --check` with `[dev] tools = true` must exit 78.
///
/// # Errors
///
/// When the binary cannot be run or exits with any other status.
pub fn serve_check(exec: &mut dyn Exec, target_dir: &Path) -> anyhow::Result<()> {
    let binary = target_dir.join("release").join("daromadar");
    let scratch =
        std::env::temp_dir().join(format!("daromadar-release-check-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&scratch);
    std::fs::create_dir_all(scratch.join("config"))
        .and_then(|()| std::fs::create_dir_all(scratch.join("data")))
        .and_then(|()| std::fs::write(scratch.join("config/daromadar.toml"), DEV_CONFIG))
        .with_context(|| format!("preparing {}", scratch.display()))?;
    let cmd = serve_check_command(&binary, &scratch);
    let result = exec.output(&cmd);
    let _ = std::fs::remove_dir_all(&scratch);
    let out = result.with_context(|| format!("running `{cmd}`"))?;
    if out.status.code == Some(EXPECTED_EXIT) {
        output::notice("verify --release: `serve --check` refuses `[dev] tools = true` (exit 78)");
        Ok(())
    } else {
        bail!(
            "verify --release: `{cmd}` with `[dev] tools = true` ended with {}, expected exit {EXPECTED_EXIT} \
             (the release build must refuse the dev table): {}",
            out.status,
            out.stderr.trim()
        )
    }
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
        exec.reply(78, "", "configuration error: [dev] needs a dev-tools build");
        assert!(serve_check(&mut exec, Path::new("/t")).is_ok());
        let cmd = &exec.seen[0];
        assert_eq!(cmd.program, "/t/release/daromadar");
        assert_eq!(&cmd.args[cmd.args.len() - 2..], ["serve", "--check"]);
        let mut exec = FakeExec::new();
        exec.reply(0, "", "");
        assert!(serve_check(&mut exec, Path::new("/t")).is_err());
        let mut exec = FakeExec::new();
        exec.not_found();
        assert!(serve_check(&mut exec, Path::new("/t")).is_err());
    }
}
