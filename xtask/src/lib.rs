//! Repository tooling for the daromadar workspace, run as `cargo xtask <subcommand>` (spec 00 §9,
//! spec 11 §3.1).
//!
//! The command line is defined here with clap; every subcommand lives in its own module, which
//! exposes one `pub fn run(..) -> anyhow::Result<()>`. `src/main.rs` only calls [`main_entry`], so all
//! logic and its unit tests sit in this library and run under `cargo nextest run --lib`.
//!
//! M0 implements `dag`, `coverage`, `coverage-merged-ci`, `test-budget`, `verify` (`--release`
//! from M2), `fixtures`, `probes list`, `it-setup`/`it-clean` (roles), `next-version`, `tag-version`,
//! `set-version`, `install-tools` and `ci-images`; step P adds `probes server` and `probes run`.
//! The others (`invariants`, `schema-snapshot`, `images`, `lint-deploy`, `asset-licences`) print
//! `not yet implemented (milestone <Mn>)` and exit 0, as spec 11 §3.1 requires for stubs called
//! from `verify` or a CI workflow, until their milestone replaces them; `invariants --milestone <Mn>`
//! already fails while a probe keeps that milestone from closing (spec 11 §7.3 item 5).
#![forbid(unsafe_code)]
// xtask is repository tooling, not shipped code: it spawns cargo, git, rustup and curl, reads the
// environment and may open sockets (spec 00 §9.1, spec 11 §3.1). The determinism bans of
// clippy.toml `disallowed-methods` therefore do not apply to it.
#![allow(clippy::disallowed_methods)]

use std::process::ExitCode;

use clap::{Parser, Subcommand};

pub mod asset_licences;
pub mod ci_images;
pub mod coverage;
pub mod crates;
pub mod dag;
pub mod fixtures;
pub mod images;
pub mod invariants;
pub mod it;
pub mod lint_deploy;
pub mod output;
pub mod probes;
pub mod root;
pub mod schema_snapshot;
pub mod test_budget;
pub mod tools;
pub mod verify;
pub mod version;
pub mod workflows;

mod stub;

/// The `cargo xtask` command line.
#[derive(Debug, Parser)]
#[command(
    name = "xtask",
    bin_name = "cargo xtask",
    about = "Repository tooling for the daromadar workspace (spec 00 §9, spec 11 §3.1)",
    version
)]
pub struct Cli {
    /// The subcommand to run.
    #[command(subcommand)]
    pub command: Command,
}

/// Every subcommand of spec 11 §3.1's table, in that order.
#[derive(Debug, Subcommand)]
pub enum Command {
    /// Check the crate dependency rules R1–R12 (spec 00 §3).
    Dag(dag::DagArgs),
    /// Per-crate line-coverage gates: fast, merged or ratchet (spec 11 §6).
    Coverage(coverage::CoverageArgs),
    /// CI integration job: merged coverage run plus the ratchet check (spec 11 §6.3, §8.1).
    CoverageMergedCi(coverage::MergedCiArgs),
    /// Per-test and total time budget of the fast tier, from nextest JUnit (spec 11 §5.2).
    TestBudget(test_budget::TestBudgetArgs),
    /// The verification loop: per task, `--ci`, `--full` or `--release` (spec 11 §7).
    Verify(verify::VerifyArgs),
    /// Scrub or check test fixtures (spec 11 §9).
    Fixtures(fixtures::FixturesArgs),
    /// The live-probe registry: list, probe server, probe runs (spec 11 §3.2).
    Probes(probes::ProbesArgs),
    /// Prepare integration databases, roles and the model cache (spec 11 §5.3, §5.4).
    ItSetup(it::ItSetupArgs),
    /// Drop leftover integration databases; never deletes the model cache (spec 11 §5.4).
    ItClean(it::ItCleanArgs),
    /// Print the next release tag from the existing tags (spec 00 §4.1).
    NextVersion(version::NextVersionArgs),
    /// Print the version of a release tag (`v0.1.9` gives `0.1.9`); any other tag fails (spec 00 §4.1).
    TagVersion(version::TagVersionArgs),
    /// Stamp a release version into this checkout (spec 00 §4.1); release workflow only.
    SetVersion(version::SetVersionArgs),
    /// Install cargo-deny, cargo-llvm-cov, cargo-nextest and the 1.94 toolchain (spec 00 §7, §12).
    InstallTools(tools::InstallToolsArgs),
    /// Check that CI service images match the compose file (spec 11 §8).
    CiImages(ci_images::CiImagesArgs),
    /// Check spec 14's invariant and red-team ids against the tests in the tree (spec 11 §10.3).
    Invariants(invariants::InvariantsArgs),
    /// Regenerate or check the `daromadar` schema snapshot (spec 13).
    SchemaSnapshot(schema_snapshot::SchemaSnapshotArgs),
    /// Build container images or pin image digests (spec 06 §13, spec 10 §4).
    Images(images::ImagesArgs),
    /// Text checks on `deploy/compose.yaml` and its templates (spec 10 §4).
    LintDeploy(lint_deploy::LintDeployArgs),
    /// Check vendored front-end asset licences against the D9 rule and THIRD-PARTY (spec 09 §4.4).
    AssetLicences(asset_licences::AssetLicencesArgs),
}

/// Runs one parsed command line by dispatching to the module that owns the subcommand.
///
/// # Errors
///
/// Returns the subcommand's error; [`main_entry`] prints it and exits with status 1.
pub fn run(cli: Cli) -> anyhow::Result<()> {
    match cli.command {
        Command::Dag(args) => dag::run(args),
        Command::Coverage(args) => coverage::run(coverage::CoverageTask::Gate(args)),
        Command::CoverageMergedCi(args) => coverage::run(coverage::CoverageTask::MergedCi(args)),
        Command::TestBudget(args) => test_budget::run(args),
        Command::Verify(args) => verify::run(args),
        Command::Fixtures(args) => fixtures::run(args),
        Command::Probes(args) => probes::run(args),
        Command::ItSetup(args) => it::run(it::ItTask::Setup(args)),
        Command::ItClean(args) => it::run(it::ItTask::Clean(args)),
        Command::NextVersion(args) => version::run(version::VersionTask::Next(args)),
        Command::TagVersion(args) => version::run(version::VersionTask::Tag(args)),
        Command::SetVersion(args) => version::run(version::VersionTask::Set(args)),
        Command::InstallTools(args) => tools::run(args),
        Command::CiImages(args) => ci_images::run(args),
        Command::Invariants(args) => invariants::run(args),
        Command::SchemaSnapshot(args) => schema_snapshot::run(args),
        Command::Images(args) => images::run(args),
        Command::LintDeploy(args) => lint_deploy::run(args),
        Command::AssetLicences(args) => asset_licences::run(args),
    }
}

/// Entry point used by `src/main.rs`: parses the process arguments, runs the subcommand and maps
/// the outcome to an exit status (0 success, 1 failure, 130 for a `probes run` that a signal stopped;
/// clap itself exits 2 on a usage error).
pub fn main_entry() -> ExitCode {
    let cli = Cli::parse();
    match run(cli) {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            output::notice(&format!("error: {err:#}"));
            ExitCode::from(exit_status(&err))
        }
    }
}

/// The exit status of a failed subcommand: 130 for a run that a signal stopped, else 1.
fn exit_status(err: &anyhow::Error) -> u8 {
    if probes::run::interrupt::is_interrupted(err) {
        probes::run::interrupt::EXIT_STATUS
    } else {
        1
    }
}

#[cfg(test)]
mod tests {
    use clap::CommandFactory;

    use super::*;

    #[test]
    fn an_interrupted_run_exits_130_and_every_other_error_1() {
        let interrupted = anyhow::Error::new(probes::run::interrupt::Interrupted);
        assert_eq!(exit_status(&interrupted), 130);
        assert_eq!(exit_status(&anyhow::anyhow!("other")), 1);
    }

    /// One argument vector per subcommand form of spec 11 §3.1's table.
    const EVERY_FORM: &[&[&str]] = &[
        &["dag"],
        &[
            "dag",
            "--target",
            "x86_64-apple-darwin",
            "--target",
            "aarch64-unknown-linux-gnu",
            "--json",
        ],
        &["coverage", "fast"],
        &["coverage", "fast", "--input", "target/coverage/fast.lcov"],
        &[
            "coverage",
            "merged",
            "--input",
            "target/coverage/merged.lcov",
        ],
        &["coverage", "ratchet"],
        &[
            "coverage",
            "ratchet",
            "--lower",
            "zaamin-pg=90.0",
            "--reason",
            "flaky service",
        ],
        &["coverage-merged-ci"],
        &["test-budget"],
        &["test-budget", "--max-ms", "300", "--total-s", "0"],
        &["verify"],
        &["verify", "--ci"],
        &["verify", "--full"],
        &["verify", "--release"],
        &["fixtures", "scrub"],
        &["fixtures", "check"],
        &["probes", "list"],
        &["probes", "list", "--check"],
        &["probes", "server"],
        &[
            "probes",
            "server",
            "--log",
            "target/probes/server/x.jsonl",
            "--port",
            "0",
        ],
        &["probes", "run"],
        &["probes", "run", "--milestone", "P", "--max-turns", "12"],
        &["probes", "run", "C"],
        &["probes", "run", "M", "--only", "PM-1", "--only", "PR-16-01"],
        &[
            "probes",
            "run",
            "--only",
            "PC-1",
            "--dry-run",
            "--data-dir",
            "/tmp/d",
        ],
        &["it-setup"],
        &["it-clean"],
        &["next-version"],
        &["tag-version", "v0.0.7"],
        &["set-version", "0.0.7"],
        &["set-version", "--check", "0.0.7"],
        &["install-tools"],
        &["ci-images", "--check"],
        &["invariants"],
        &["invariants", "--listed"],
        &["invariants", "--milestone", "M2", "--listed"],
        &["schema-snapshot"],
        &["schema-snapshot", "--check"],
        &["images", "build"],
        &["images", "pin"],
        &["lint-deploy"],
        &["lint-deploy", "--release"],
        &["asset-licences"],
    ];

    fn parse(args: &[&str]) -> Result<Cli, clap::Error> {
        Cli::try_parse_from(std::iter::once("xtask").chain(args.iter().copied()))
    }

    #[test]
    fn cli_definition_is_consistent() {
        Cli::command().debug_assert();
    }

    #[test]
    fn every_subcommand_form_parses() {
        for form in EVERY_FORM {
            assert!(parse(form).is_ok(), "failed to parse {form:?}");
        }
    }

    /// The forms whose subcommand is still a stub (spec 11 §3.1: prints the notice and exits 0).
    /// Implemented subcommands spawn cargo, git or llvm-cov and have their own unit tests in their
    /// modules, so they are parsed above but never run from here. A milestone that implements one
    /// of these removes its form from this list. `invariants --milestone` already checks the probe
    /// part of a close and fails while a probe blocks it, so it is tested in its module instead.
    const STUB_FORMS: &[&[&str]] = &[
        &["invariants"],
        &["invariants", "--listed"],
        &["schema-snapshot"],
        &["schema-snapshot", "--check"],
        &["images", "build"],
        &["images", "pin"],
        &["lint-deploy"],
        &["lint-deploy", "--release"],
        &["asset-licences"],
    ];

    #[test]
    fn every_stub_form_is_a_listed_form() {
        for form in STUB_FORMS {
            assert!(EVERY_FORM.contains(form), "{form:?} is not in EVERY_FORM");
        }
    }

    #[test]
    fn every_stub_form_runs_its_stub_successfully() {
        for form in STUB_FORMS {
            let cli = parse(form).expect("parses");
            assert!(run(cli).is_ok(), "stub failed for {form:?}");
        }
    }

    #[test]
    fn unknown_subcommand_is_a_usage_error() {
        let err = parse(&["frobnicate"]).expect_err("must not parse");
        assert_eq!(err.exit_code(), 2);
    }

    #[test]
    fn set_version_requires_a_version() {
        assert!(parse(&["set-version"]).is_err());
        assert!(parse(&["tag-version"]).is_err());
    }

    #[test]
    fn set_version_0_0_0_and_a_padded_tag_are_errors() {
        let cli = parse(&["set-version", "0.0.0"]).expect("parses");
        assert!(run(cli).is_err());
        let cli = parse(&["tag-version", "v0.00.01"]).expect("parses");
        assert!(run(cli).is_err());
    }

    #[test]
    fn coverage_requires_a_gate_name() {
        assert!(parse(&["coverage"]).is_err());
    }

    /// The `path`s of a `disallowed-methods` list (clippy.toml text or the spec's copy of it).
    fn disallowed_paths(text: &str) -> std::collections::BTreeSet<String> {
        let start = text
            .find("disallowed-methods = [")
            .expect("a disallowed-methods list");
        let list = &text[start..];
        let end = list.find("\n]").expect("the list ends");
        list[..end]
            .lines()
            .filter(|l| l.trim_start().starts_with('{'))
            .filter_map(|l| {
                let at = l.find("path = \"")? + "path = \"".len();
                l[at..].split('"').next().map(str::to_owned)
            })
            .collect()
    }

    /// `clippy.toml` holds exactly spec 00 §5's `disallowed-methods` paths, and never bans reading
    /// the command line (`std::env::args`/`args_os`: every `main` parses its arguments).
    #[test]
    fn clippy_toml_matches_spec_00_section_5() {
        let root = crate::verify::exec::workspace_root();
        let clippy = std::fs::read_to_string(root.join("clippy.toml")).unwrap();
        let spec =
            std::fs::read_to_string(root.join("specs/00-WORKSPACE-AND-CRATE-DAG.md")).unwrap();
        let section = &spec[spec.find("## 5. `clippy.toml`").unwrap()..];
        let ours = disallowed_paths(&clippy);
        let specified = disallowed_paths(section);
        assert!(ours.len() > 20, "{ours:?}");
        assert_eq!(ours, specified, "clippy.toml differs from spec 00 §5");
        for allowed in ["std::env::args", "std::env::args_os"] {
            assert!(!ours.contains(allowed), "{allowed} must stay allowed");
        }
    }

    /// Slow tier (`cargo nextest run --workspace --lib --profile slow`): these spawn cargo.
    mod slow {
        use std::process::Command;

        use crate::verify::exec::workspace_root;

        /// Spec 11 §3.1 Exit: `cargo clippy` on `xtask/testdata/disallowed/` (a crate outside the
        /// workspace calling `SystemTime::now`, `SystemTime::UNIX_EPOCH.elapsed()`,
        /// `Instant::elapsed`, `std::env::temp_dir`, `std::env::current_dir`, `Uuid::new_v4` and
        /// `std::process::Command::new`) fails with `disallowed_methods`, one error per call, under
        /// the repository's `clippy.toml`. No `clippy.toml` entry for a `std` path may be dead
        /// ("does not refer to a reachable function"): a renamed std function would silently drop
        /// its ban. The fixture's lockfile holds only crates of the workspace lockfile, so the run
        /// is offline.
        #[test]
        fn clippy_rejects_the_disallowed_methods_fixture() {
            let root = workspace_root();
            let output = Command::new("cargo")
                .current_dir(&root)
                .env("CLIPPY_CONF_DIR", &root)
                .args(["clippy", "--manifest-path"])
                .arg(root.join("xtask/testdata/disallowed/Cargo.toml"))
                .arg("--target-dir")
                .arg(root.join("target/testdata/disallowed"))
                .args(["--locked", "--offline", "--quiet"])
                .output()
                .expect("cargo runs");
            let stderr = String::from_utf8_lossy(&output.stderr);
            assert!(
                !output.status.success(),
                "clippy accepted the fixture:\n{stderr}"
            );
            assert!(stderr.contains("disallowed_methods"), "{stderr}");
            const EXPECTED: [&str; 7] = [
                "std::time::SystemTime::now",
                "std::time::SystemTime::elapsed",
                "std::time::Instant::elapsed",
                "std::env::temp_dir",
                "std::env::current_dir",
                "uuid::Uuid::new_v4",
                "std::process::Command::new",
            ];
            assert_eq!(
                stderr.matches("use of a disallowed method").count(),
                EXPECTED.len(),
                "one error per call:\n{stderr}"
            );
            for line in stderr
                .lines()
                .filter(|l| l.contains("does not refer to a reachable"))
            {
                assert!(
                    !line.contains("`std::"),
                    "dead std entry in clippy.toml: {line}"
                );
            }
            for method in EXPECTED {
                let line = format!("use of a disallowed method `{method}`");
                assert!(stderr.contains(&line), "missing `{line}` in:\n{stderr}");
            }
        }
    }
}
