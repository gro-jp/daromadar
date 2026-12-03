//! `cargo xtask coverage {fast|merged|ratchet}` and `cargo xtask coverage-merged-ci`: per-crate
//! line-coverage gates computed from LCOV (spec 11 §6, spec 00 §9.2).
//!
//! A single workspace-wide `--fail-under-lines` would let one well-covered crate hide another, so
//! xtask attributes every LCOV record to its crate and applies each crate's own gate
//! ([`gates::CRATES`]):
//!
//! | gate | measured from | passes when |
//! |---|---|---|
//! | `Fast95` | the fast tier alone | ≥ 95.0 % of lines, without `src/system.rs`, `src/system/**` and the two exempt `nuqta-embed` files |
//! | `Ratchet` | fast + integration (merged) | ≥ the crate's floor in `xtask/coverage-ratchet.toml`; also every crate's `system` module (`<crate>/system`) |
//! | `None` | — | xtask is not measured |
//!
//! Only crates marked active can fail; skeletons are listed as such. An active ratchet entry must have
//! a floor: a crate is set active at its milestone close together with its first floor (spec 11
//! §7.3 step 3), so an active entry without one fails the merged gate ("run `cargo xtask coverage
//! ratchet`"), whatever it measures.
//!
//! The subcommands:
//!
//! - `coverage fast [--input <lcov>]`: without `--input`, first runs the fast-tier commands of
//!   spec 11 §6.3 (`cargo llvm-cov clean --workspace`, `cargo llvm-cov nextest --workspace --lib
//!   --no-report --locked`, `cargo llvm-cov report --lcov --output-path target/coverage/fast.lcov`),
//!   then checks `Fast95` for every active `Fast95` crate.
//! - `coverage merged [--input <lcov>]`: without `--input`, first runs the merged commands (fast
//!   tier, then the integration tier with `NEXTEST_PROFILE=integration` and `--all-features`, then
//!   the report into `target/coverage/merged.lcov`); prints every crate and fails when a ratchet
//!   entry with a floor measures below it.
//! - `coverage ratchet [--input <lcov>]`: raises floors from a merged report (default
//!   `target/coverage/merged.lcov`) and writes first floors of active entries;
//!   `--lower <entry>=<value> --reason <text>` lowers one floor explicitly.
//! - `coverage-merged-ci`: the CI integration job: the merged commands, the merged gate, and a check
//!   that the real-model tests ran once their crates are active (spec 11 §8.1).
//!
//! The integration run is skipped while no workspace package has an `integration` test target
//! (that is the case in M0), so the merged commands stay cheap and green until M1.

use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{Context as _, bail};
use clap::{Args, Subcommand};

use crate::output;
use crate::test_budget::junit;
use crate::verify::exec::{Cmd, EnvView, Exec, SystemExec, run_checked, workspace_root};

pub mod gates;
pub mod lcov;
pub mod ratchet;

use gates::{FAST95_TENTHS, Gate};
use lcov::{Attribution, Lines};
use ratchet::{Change, Floors};

/// Where the fast-tier LCOV report is written, relative to the workspace root.
pub const FAST_LCOV: &str = "target/coverage/fast.lcov";
/// Where the merged LCOV report is written, relative to the workspace root.
pub const MERGED_LCOV: &str = "target/coverage/merged.lcov";
/// Where the `integration` nextest profile writes its JUnit report, relative to the workspace root.
pub const INTEGRATION_JUNIT: &str = "target/nextest/integration/junit.xml";

/// Arguments of `cargo xtask coverage`.
#[derive(Debug, Clone, Args)]
pub struct CoverageArgs {
    /// Which gate to compute.
    #[command(subcommand)]
    pub gate: CoverageGate,
}

/// The coverage gates of spec 11 §6.1 and §6.3.
#[derive(Debug, Clone, Subcommand)]
pub enum CoverageGate {
    /// `Fast95`: every active Fast95 crate at least 95 % lines from the fast tier alone.
    Fast {
        /// LCOV file to read. Without it the llvm-cov commands of spec 11 §6.3 run first.
        #[arg(long, value_name = "LCOV")]
        input: Option<PathBuf>,
    },
    /// Merged fast + integration report: ratchet floors and a report for all crates.
    Merged {
        /// LCOV file to read. Without it the merged llvm-cov commands of spec 11 §6.3 run first.
        #[arg(long, value_name = "LCOV")]
        input: Option<PathBuf>,
    },
    /// Raise ratchet floors in `xtask/coverage-ratchet.toml` (never lowers one without `--lower`).
    Ratchet {
        /// Merged LCOV file to read (default `target/coverage/merged.lcov`).
        #[arg(long, value_name = "LCOV")]
        input: Option<PathBuf>,
        /// Lower one floor explicitly, as `<crate>=<value>`; needs `--reason`.
        #[arg(long, value_name = "CRATE=VALUE", requires = "reason")]
        lower: Option<String>,
        /// Why the floor is lowered; written next to the floor for the milestone review.
        #[arg(long, value_name = "TEXT", requires = "lower")]
        reason: Option<String>,
    },
}

/// Arguments of `cargo xtask coverage-merged-ci` (none; services come from `DAROMADAR_IT_*`).
#[derive(Debug, Clone, Default, Args)]
pub struct MergedCiArgs {}

/// What [`run`] computes.
#[derive(Debug, Clone)]
pub enum CoverageTask {
    /// `cargo xtask coverage <gate>`.
    Gate(CoverageArgs),
    /// `cargo xtask coverage-merged-ci`.
    MergedCi(MergedCiArgs),
}

/// Runs a coverage subcommand against the real workspace.
///
/// # Errors
///
/// When a command fails, a report cannot be read, or a crate is below its gate.
pub fn run(task: CoverageTask) -> anyhow::Result<()> {
    let root = workspace_root();
    let env = EnvView::process();
    let mut exec = SystemExec::with_env(&env);
    match task {
        CoverageTask::Gate(CoverageArgs { gate }) => match gate {
            CoverageGate::Fast { input } => fast(&mut exec, &root, input.as_deref()),
            CoverageGate::Merged { input } => merged(&mut exec, &root, input.as_deref()),
            CoverageGate::Ratchet {
                input,
                lower,
                reason,
            } => ratchet_command(
                &mut exec,
                &root,
                input.as_deref(),
                lower.as_deref(),
                reason.as_deref(),
            ),
        },
        CoverageTask::MergedCi(MergedCiArgs {}) => merged_ci(&mut exec, &root),
    }
}

// ---------------------------------------------------------------------------------------------
// Commands
// ---------------------------------------------------------------------------------------------

/// The fast-tier coverage commands of spec 11 §6.3, writing `output`.
pub fn fast_commands(output: &Path) -> Vec<Cmd> {
    vec![
        Cmd::cargo(["llvm-cov", "clean", "--workspace"]),
        Cmd::cargo([
            "llvm-cov",
            "nextest",
            "--workspace",
            "--lib",
            "--no-report",
            "--locked",
        ]),
        report_command(output),
    ]
}

/// The merged coverage commands of spec 11 §6.3, writing `output`. The integration run is left out
/// when no workspace package has an `integration` test target yet.
pub fn merged_commands(output: &Path, with_integration: bool) -> Vec<Cmd> {
    let mut commands = vec![
        Cmd::cargo(["llvm-cov", "clean", "--workspace"]),
        Cmd::cargo([
            "llvm-cov",
            "nextest",
            "--workspace",
            "--lib",
            "--no-report",
            "--locked",
        ]),
    ];
    if with_integration {
        commands.push(
            Cmd::cargo([
                "llvm-cov",
                "nextest",
                "--workspace",
                "--all-features",
                "--test",
                "integration",
                "--no-report",
                "--locked",
            ])
            .env("NEXTEST_PROFILE", "integration"),
        );
    }
    commands.push(report_command(output));
    commands
}

fn report_command(output: &Path) -> Cmd {
    Cmd::cargo(["llvm-cov", "report", "--lcov", "--output-path"]).arg(output.display().to_string())
}

/// Runs `commands` in order, stopping at the first failure, after creating the report directory.
fn run_all(exec: &mut dyn Exec, commands: &[Cmd], output: &Path) -> anyhow::Result<()> {
    if let Some(dir) = output.parent() {
        std::fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
    }
    for cmd in commands {
        output::notice(&format!("coverage: running {cmd}"));
        run_checked(exec, cmd)?;
    }
    Ok(())
}

/// The workspace packages that have an `integration` test target
/// (`tests/integration/main.rs`, spec 11 §5.1).
///
/// # Errors
///
/// When `cargo metadata` fails.
pub fn integration_packages(root: &Path) -> anyhow::Result<Vec<String>> {
    let metadata = cargo_metadata::MetadataCommand::new()
        .manifest_path(root.join("Cargo.toml"))
        .no_deps()
        .other_options(vec!["--locked".to_owned()])
        .exec()
        .context("running `cargo metadata --no-deps --locked`")?;
    let targets = metadata
        .workspace_packages()
        .into_iter()
        .flat_map(|package| {
            package.targets.iter().map(|target| {
                (
                    package.name.to_string(),
                    target.is_kind(cargo_metadata::TargetKind::Test),
                    target.name.clone(),
                )
            })
        });
    Ok(select_integration(targets))
}

/// Pure part of [`integration_packages`]: packages with a test target named `integration`.
pub fn select_integration(
    targets: impl IntoIterator<Item = (String, bool, String)>,
) -> Vec<String> {
    let mut packages: Vec<String> = targets
        .into_iter()
        .filter(|(_, is_test, name)| *is_test && name == "integration")
        .map(|(package, _, _)| package)
        .collect();
    packages.sort();
    packages.dedup();
    packages
}

// ---------------------------------------------------------------------------------------------
// Fast95
// ---------------------------------------------------------------------------------------------

/// The result for one crate in a gate table.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Verdict {
    /// The crate meets its gate.
    Pass,
    /// The crate is below its gate.
    Fail,
    /// The crate is active but the report has no lines for it.
    NoData,
    /// The crate is a skeleton; reported, not gated.
    Inactive,
    /// A ratchet entry of an active crate has no floor in `xtask/coverage-ratchet.toml`.
    MissingFloor,
}

impl Verdict {
    const fn fails(self) -> bool {
        matches!(self, Self::Fail | Self::NoData | Self::MissingFloor)
    }
}

/// One row of the `Fast95` table.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FastRow {
    /// Crate name.
    pub name: &'static str,
    /// Lines counted for the gate (system modules and exempt files excluded).
    pub lines: Lines,
    /// The verdict.
    pub verdict: Verdict,
}

/// Evaluates `Fast95` for every `Fast95` crate of the table.
pub fn evaluate_fast(sums: &Attribution) -> Vec<FastRow> {
    gates::CRATES
        .iter()
        .filter(|g| g.gate == Gate::Fast95)
        .map(|g| {
            let lines = sums.get(g.name).map(|c| c.main).unwrap_or_default();
            let verdict = if !g.active {
                Verdict::Inactive
            } else if lines.found == 0 {
                Verdict::NoData
            } else if lines.at_least(FAST95_TENTHS) {
                Verdict::Pass
            } else {
                Verdict::Fail
            };
            FastRow {
                name: g.name,
                lines,
                verdict,
            }
        })
        .collect()
}

/// Renders the `Fast95` table.
pub fn render_fast(rows: &[FastRow]) -> Vec<String> {
    let mut lines = vec![
        "coverage fast: Fast95 gate (fast tier only; src/system.rs, src/system/ and exempt files excluded)"
            .to_owned(),
        format!(
            "  {:<22} {:>8} {:>8} {:>9}  result",
            "crate", "lines", "hit", "coverage"
        ),
    ];
    for row in rows {
        let result = match row.verdict {
            Verdict::Pass => "pass (>= 95.0%)".to_owned(),
            Verdict::Fail => "FAIL (below 95.0%)".to_owned(),
            Verdict::NoData => {
                "FAIL (active, but the report has no lines for crates/<name>/src/)".to_owned()
            }
            Verdict::Inactive => "skeleton, not gated until its milestone".to_owned(),
            // Fast95 has no floors; evaluate_fast never yields it.
            Verdict::MissingFloor => "FAIL (no floor)".to_owned(),
        };
        lines.push(format!(
            "  {:<22} {:>8} {:>8} {:>9}  {result}",
            row.name,
            row.lines.found,
            row.lines.hit,
            row.lines.percent()
        ));
    }
    lines
}

/// `coverage fast`: runs the fast-tier commands unless `input` is given, then checks `Fast95`.
///
/// # Errors
///
/// When a command fails, the report cannot be read, or an active crate is below 95 %.
pub fn fast(exec: &mut dyn Exec, root: &Path, input: Option<&Path>) -> anyhow::Result<()> {
    let path = match input {
        Some(path) => path.to_path_buf(),
        None => {
            let output = root.join(FAST_LCOV);
            run_all(exec, &fast_commands(&output), &output)?;
            output
        }
    };
    let sums = attribute_file(&path, root)?;
    let rows = evaluate_fast(&sums);
    for line in render_fast(&rows) {
        output::notice(&line);
    }
    let failing: Vec<&str> = rows
        .iter()
        .filter(|r| r.verdict.fails())
        .map(|r| r.name)
        .collect();
    if failing.is_empty() {
        let active = rows.iter().filter(|r| r.verdict == Verdict::Pass).count();
        output::notice(&format!(
            "coverage fast: ok ({active} active Fast95 crate(s) at or above 95.0%)"
        ));
        Ok(())
    } else {
        bail!(
            "coverage fast: below the Fast95 gate: {}. Add unit tests for the uncovered lines \
             (`cargo llvm-cov report --html` shows them), or move OS seams into a `system` module",
            failing.join(", ")
        )
    }
}

fn attribute_file(path: &Path, root: &Path) -> anyhow::Result<Attribution> {
    let text = std::fs::read_to_string(path)
        .with_context(|| format!("reading LCOV report {}", path.display()))?;
    let records =
        lcov::parse(&text).with_context(|| format!("parsing LCOV report {}", path.display()))?;
    Ok(lcov::attribute(&records, root))
}

// ---------------------------------------------------------------------------------------------
// Merged
// ---------------------------------------------------------------------------------------------

/// One ratchet row of the merged report.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MergedRow {
    /// The ratchet entry.
    pub entry: ratchet::Entry,
    /// Its floor in tenths, if one is recorded.
    pub floor: Option<u64>,
    /// The verdict: `Pass`/`Fail` against the floor, `NoData` for a floor without lines,
    /// `MissingFloor` for an active entry without a floor, `Inactive` for a skeleton's entry without
    /// a floor (reported only).
    pub verdict: Verdict,
}

/// Evaluates the ratchet floors against a merged report.
pub fn evaluate_merged(sums: &Attribution, floors: &Floors) -> Vec<MergedRow> {
    evaluate_entries(ratchet::entries(sums, floors), floors)
}

/// The verdict of each entry against `floors` (the pure core of [`evaluate_merged`]; an entry's
/// `active` flag comes from the crate table, so tests set it directly).
pub fn evaluate_entries(entries: Vec<ratchet::Entry>, floors: &Floors) -> Vec<MergedRow> {
    entries
        .into_iter()
        .map(|entry| {
            let floor = floors.get(&entry.key).map(|f| f.tenths);
            let verdict = match floor {
                None if entry.active => Verdict::MissingFloor,
                None => Verdict::Inactive,
                Some(_) if entry.lines.found == 0 => Verdict::NoData,
                Some(tenths) if entry.lines.at_least(tenths) => Verdict::Pass,
                Some(_) => Verdict::Fail,
            };
            MergedRow {
                entry,
                floor,
                verdict,
            }
        })
        .collect()
}

/// Renders the merged report: every measured crate, then the ratchet entries.
pub fn render_merged(sums: &Attribution, rows: &[MergedRow]) -> Vec<String> {
    let mut lines = vec![
        "coverage merged: every crate (fast + integration tiers, all files)".to_owned(),
        format!(
            "  {:<22} {:>8} {:>9} {:>9} {:>9}",
            "crate", "lines", "all", "system", "gate"
        ),
    ];
    for gate in gates::CRATES.iter().filter(|g| g.gate != Gate::None) {
        let measured = sums.get(gate.name).copied().unwrap_or_default();
        lines.push(format!(
            "  {:<22} {:>8} {:>9} {:>9} {:>9}",
            gate.name,
            measured.all().found,
            measured.all().percent(),
            measured.system.percent(),
            gate.gate.name()
        ));
    }
    lines.push("coverage merged: ratchet entries (xtask/coverage-ratchet.toml)".to_owned());
    lines.push(format!(
        "  {:<30} {:>9} {:>7}  result",
        "entry", "measured", "floor"
    ));
    for row in rows {
        let floor = row
            .floor
            .map_or_else(|| "-".to_owned(), ratchet::format_tenths);
        let result = match row.verdict {
            Verdict::Pass => "pass".to_owned(),
            Verdict::Fail => "FAIL (below floor)".to_owned(),
            Verdict::NoData => "FAIL (floor recorded, but no lines measured)".to_owned(),
            Verdict::MissingFloor => {
                let earned = ratchet::earned_floor(row.entry.lines)
                    .is_some_and(|t| t >= gates::FIRST_FLOOR_MIN_TENTHS);
                format!(
                    "FAIL (active entry has no floor; run `cargo xtask coverage ratchet`{})",
                    if earned {
                        ""
                    } else {
                        ", which needs a first floor >= 80.0"
                    }
                )
            }
            Verdict::Inactive => "skeleton, reported only".to_owned(),
        };
        lines.push(format!(
            "  {:<30} {:>9} {:>7}  {result}",
            row.entry.key,
            row.entry.lines.percent(),
            floor
        ));
    }
    lines
}

/// `coverage merged`: runs the merged commands unless `input` is given, then checks the floors.
///
/// # Errors
///
/// When a command fails, a report cannot be read, or an entry is below its floor.
pub fn merged(exec: &mut dyn Exec, root: &Path, input: Option<&Path>) -> anyhow::Result<()> {
    let path = match input {
        Some(path) => path.to_path_buf(),
        None => run_merged_commands(exec, root)?.0,
    };
    check_merged(root, &path)
}

/// Runs the merged commands; returns the report path and whether the integration tier ran.
fn run_merged_commands(exec: &mut dyn Exec, root: &Path) -> anyhow::Result<(PathBuf, bool)> {
    let output = root.join(MERGED_LCOV);
    let packages = integration_packages(root)?;
    if packages.is_empty() {
        output::notice(
            "coverage: integration run skipped: no workspace package has an `integration` test \
             target yet (tests/integration/main.rs arrives with M1)",
        );
    } else {
        output::notice(&format!(
            "coverage: integration targets in {}",
            packages.join(", ")
        ));
    }
    run_all(
        exec,
        &merged_commands(&output, !packages.is_empty()),
        &output,
    )?;
    Ok((output, !packages.is_empty()))
}

fn check_merged(root: &Path, path: &Path) -> anyhow::Result<()> {
    let sums = attribute_file(path, root)?;
    let (_, floors) = ratchet::load(root)?;
    let rows = evaluate_merged(&sums, &floors);
    for line in render_merged(&sums, &rows) {
        output::notice(&line);
    }
    let failing: Vec<&str> = rows
        .iter()
        .filter(|r| r.verdict.fails())
        .map(|r| r.entry.key.as_str())
        .collect();
    let missing: Vec<&str> = rows
        .iter()
        .filter(|r| r.verdict == Verdict::MissingFloor)
        .map(|r| r.entry.key.as_str())
        .collect();
    if failing.is_empty() {
        output::notice("coverage merged: ok (no entry below its floor)");
        Ok(())
    } else if failing.len() == missing.len() {
        bail!(
            "coverage merged: active entries without a floor: {}. Run `cargo xtask coverage ratchet` \
             (first floors must be >= 80.0, spec 11 §6.3) and commit xtask/coverage-ratchet.toml",
            missing.join(", ")
        )
    } else {
        bail!(
            "coverage merged: below the ratchet floor or without one: {}. Add tests, write a missing \
             floor with `cargo xtask coverage ratchet`, or lower one with \
             `cargo xtask coverage ratchet --lower <entry>=<value> --reason \"…\"` for the milestone review",
            failing.join(", ")
        )
    }
}

// ---------------------------------------------------------------------------------------------
// coverage-merged-ci
// ---------------------------------------------------------------------------------------------

/// A set of integration tests that must have run (and passed) in CI once its crate is active
/// (spec 11 §8.1: with `DAROMADAR_IT_MODELS_DIR` set, the real-model tests must run there).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RealModelSuite {
    /// The crate whose activation turns the requirement on.
    pub crate_name: &'static str,
    /// nextest's binary id of the crate's integration target.
    pub binary: &'static str,
    /// Test-path prefix inside that binary; empty means any test of the binary.
    pub prefix: &'static str,
    /// What the suite is, for messages.
    pub what: &'static str,
}

/// The real-model suites. Spec 15 does not name the memory crate's real-model eval module; this
/// table fixes it as `real_model_eval` inside `daromadar-memory`'s integration target.
pub const REAL_MODEL_SUITES: &[RealModelSuite] = &[
    RealModelSuite {
        crate_name: "nuqta-embed",
        binary: "nuqta-embed::integration",
        prefix: "",
        what: "nuqta-embed's real-model tests (spec 02)",
    },
    RealModelSuite {
        crate_name: "daromadar-memory",
        binary: "daromadar-memory::integration",
        prefix: "real_model_eval::",
        what: "daromadar-memory's real-model eval (spec 15)",
    },
];

/// Checks that every suite of an active crate has at least one passed test in the integration
/// JUnit report (`None` when the integration tier did not run).
///
/// # Errors
///
/// Names each active suite without a passed test.
pub fn check_real_model_runs(
    report: Option<&junit::Report>,
    is_active: impl Fn(&str) -> bool,
) -> anyhow::Result<()> {
    let missing: Vec<&str> = REAL_MODEL_SUITES
        .iter()
        .filter(|suite| is_active(suite.crate_name))
        .filter(|suite| {
            !report.is_some_and(|r| {
                r.cases.iter().any(|case| {
                    case.binary == suite.binary
                        && case.name.starts_with(suite.prefix)
                        && case.outcome == junit::Outcome::Passed
                })
            })
        })
        .map(|suite| suite.what)
        .collect();
    if missing.is_empty() {
        Ok(())
    } else {
        bail!(
            "coverage-merged-ci: no passed test from {} in the integration JUnit report; \
             set DAROMADAR_IT_MODELS_DIR and run `cargo xtask it-setup` so the pinned models are present",
            missing.join(" or ")
        )
    }
}

/// `coverage-merged-ci`: merged commands, the floors, then the real-model check.
///
/// # Errors
///
/// When a command fails, an entry is below its floor, or a required suite did not pass.
pub fn merged_ci(exec: &mut dyn Exec, root: &Path) -> anyhow::Result<()> {
    let (path, integration_ran) = run_merged_commands(exec, root)?;
    check_merged(root, &path)?;
    let report = if integration_ran {
        let junit_path = root.join(INTEGRATION_JUNIT);
        let xml = std::fs::read_to_string(&junit_path)
            .with_context(|| format!("reading {}", junit_path.display()))?;
        Some(junit::parse(&xml).with_context(|| format!("parsing {}", junit_path.display()))?)
    } else {
        None
    };
    check_real_model_runs(report.as_ref(), |name| {
        gates::find(name).is_some_and(|g| g.active)
    })?;
    output::notice("coverage-merged-ci: ok");
    Ok(())
}

// ---------------------------------------------------------------------------------------------
// Ratchet
// ---------------------------------------------------------------------------------------------

/// `coverage ratchet`: raise floors from a merged report, or lower one with a reason.
///
/// # Errors
///
/// When the report or ratchet file cannot be read or written, or a rule of spec 11 §6.3 refuses.
pub fn ratchet_command(
    exec: &mut dyn Exec,
    root: &Path,
    input: Option<&Path>,
    lower: Option<&str>,
    reason: Option<&str>,
) -> anyhow::Result<()> {
    let (text, floors) = ratchet::load(root)?;
    let commit = short_commit(exec);
    let date = today();
    let file = root.join(ratchet::RATCHET_FILE);
    if let Some(spec) = lower {
        let reason = reason.context("--lower needs --reason")?;
        let (next, from, to) = ratchet::lower(&floors, spec, reason, &commit, &date)?;
        write_floors(&file, &text, &next)?;
        output::notice(&format!(
            "coverage ratchet: lowered {} from {} to {} (reason recorded for the milestone review)",
            spec.split('=').next().unwrap_or(spec).trim(),
            ratchet::format_tenths(from),
            ratchet::format_tenths(to)
        ));
        return Ok(());
    }
    let path = input.map_or_else(|| root.join(MERGED_LCOV), Path::to_path_buf);
    if !path.is_file() {
        bail!(
            "coverage ratchet: no merged report at {}; run `cargo xtask coverage merged` first",
            path.display()
        );
    }
    let sums = attribute_file(&path, root)?;
    let entries = ratchet::entries(&sums, &floors);
    let (next, changes) = ratchet::raise(&floors, &entries, &commit, &date)?;
    if changes.is_empty() {
        output::notice("coverage ratchet: no floor changed");
        return Ok(());
    }
    write_floors(&file, &text, &next)?;
    for change in &changes {
        let line = match change {
            Change::Added { key, tenths } => format!(
                "coverage ratchet: {key}: first floor {}",
                ratchet::format_tenths(*tenths)
            ),
            Change::Raised { key, from, to } => format!(
                "coverage ratchet: {key}: raised {} -> {}",
                ratchet::format_tenths(*from),
                ratchet::format_tenths(*to)
            ),
        };
        output::notice(&line);
    }
    Ok(())
}

fn write_floors(file: &Path, text: &str, floors: &Floors) -> anyhow::Result<()> {
    let rendered = ratchet::render_floors(text, floors)?;
    std::fs::write(file, rendered).with_context(|| format!("writing {}", file.display()))
}

/// `git rev-parse --short HEAD`, or `unknown` outside a git checkout.
fn short_commit(exec: &mut dyn Exec) -> String {
    exec.output(&Cmd::new("git").args(["rev-parse", "--short", "HEAD"]))
        .ok()
        .filter(|o| o.status.success())
        .map(|o| o.stdout.trim().to_owned())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "unknown".to_owned())
}

/// Today's UTC date as `yyyy-mm-dd`.
fn today() -> String {
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    ratchet::civil_date(i64::try_from(secs / 86_400).unwrap_or(0))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::verify::exec::fake::FakeExec;
    use crate::verify::exec::scratch_dir;

    const ROOT: &str = "/work/daromadar";

    fn lcov_record(path: &str, found: u64, hit: u64) -> String {
        format!("SF:{ROOT}/{path}\nLF:{found}\nLH:{hit}\nend_of_record\n")
    }

    fn sums(text: &str) -> Attribution {
        lcov::attribute(&lcov::parse(text).unwrap(), Path::new(ROOT))
    }

    #[test]
    fn fast_commands_are_spec_11_section_6_3() {
        let lines: Vec<String> = fast_commands(Path::new("/r/target/coverage/fast.lcov"))
            .iter()
            .map(Cmd::display)
            .collect();
        assert_eq!(
            lines,
            [
                "cargo llvm-cov clean --workspace",
                "cargo llvm-cov nextest --workspace --lib --no-report --locked",
                "cargo llvm-cov report --lcov --output-path /r/target/coverage/fast.lcov",
            ]
        );
    }

    #[test]
    fn merged_commands_add_the_integration_run_only_when_targets_exist() {
        let out = Path::new("/r/target/coverage/merged.lcov");
        let with: Vec<String> = merged_commands(out, true)
            .iter()
            .map(Cmd::display)
            .collect();
        assert_eq!(
            with,
            [
                "cargo llvm-cov clean --workspace",
                "cargo llvm-cov nextest --workspace --lib --no-report --locked",
                "NEXTEST_PROFILE=integration cargo llvm-cov nextest --workspace --all-features \
                 --test integration --no-report --locked",
                "cargo llvm-cov report --lcov --output-path /r/target/coverage/merged.lcov",
            ]
        );
        let without = merged_commands(out, false);
        assert_eq!(without.len(), 3);
        assert!(
            without
                .iter()
                .all(|c| !c.args.contains(&"integration".to_owned()))
        );
    }

    #[test]
    fn integration_targets_are_selected_by_kind_and_name() {
        let picked = select_integration([
            ("zaamin-pg".to_owned(), true, "integration".to_owned()),
            ("zaamin-pg".to_owned(), false, "zaamin_pg".to_owned()),
            ("nuqta-core".to_owned(), true, "other".to_owned()),
            ("xtask".to_owned(), false, "integration".to_owned()),
            ("daromadar-cli".to_owned(), true, "integration".to_owned()),
        ]);
        assert_eq!(picked, ["daromadar-cli", "zaamin-pg"]);
        assert!(select_integration(Vec::new()).is_empty());
    }

    #[test]
    fn fast95_boundary_94_99_fails_and_95_00_passes() {
        let at = |hit| {
            evaluate_fast(&sums(&lcov_record(
                "crates/daromadar-types/src/lib.rs",
                10_000,
                hit,
            )))
            .into_iter()
            .find(|r| r.name == "daromadar-types")
            .unwrap()
            .verdict
        };
        assert_eq!(at(9_499), Verdict::Fail);
        assert_eq!(at(9_500), Verdict::Pass);
        assert_eq!(at(10_000), Verdict::Pass);
    }

    #[test]
    fn fast95_ignores_system_modules_and_exempt_files() {
        let text = lcov_record("crates/daromadar-types/src/lib.rs", 100, 96)
            + &lcov_record("crates/daromadar-types/src/system.rs", 100, 0)
            + &lcov_record("crates/daromadar-types/src/system/clock.rs", 100, 0)
            + &lcov_record("crates/nuqta-embed/src/candle_bert.rs", 100, 0);
        let rows = evaluate_fast(&sums(&text));
        let types = rows.iter().find(|r| r.name == "daromadar-types").unwrap();
        assert_eq!(types.verdict, Verdict::Pass);
        assert_eq!(
            types.lines,
            Lines {
                found: 100,
                hit: 96
            }
        );
        // The exempt runner's lines do not count, so active nuqta-embed has no data at all.
        let embed = rows.iter().find(|r| r.name == "nuqta-embed").unwrap();
        assert_eq!(embed.lines, Lines::default());
        assert_eq!(embed.verdict, Verdict::NoData);
    }

    #[test]
    fn active_crate_without_lines_fails_and_skeletons_never_fail() {
        let rows = evaluate_fast(&sums(&lcov_record(
            "crates/daromadar-memory/src/lib.rs",
            100,
            0,
        )));
        let types = rows.iter().find(|r| r.name == "daromadar-types").unwrap();
        assert_eq!(types.verdict, Verdict::NoData);
        let skeleton = rows.iter().find(|r| r.name == "daromadar-memory").unwrap();
        assert_eq!(skeleton.verdict, Verdict::Inactive);
        assert_eq!(rows.len(), 22);
        let rendered = render_fast(&rows);
        assert!(
            rendered
                .iter()
                .any(|l| l.contains("daromadar-types") && l.contains("FAIL"))
        );
        assert!(
            rendered
                .iter()
                .any(|l| l.contains("daromadar-memory") && l.contains("skeleton"))
        );
    }

    #[test]
    fn fast_with_input_passes_and_fails_on_the_gate() {
        let dir = scratch_dir("coverage-fast");
        let root = Path::new(ROOT);
        // One record per active Fast95 crate; `bad` drops daromadar-types to 94 %.
        let report = |types_hit: u64| -> String {
            gates::CRATES
                .iter()
                .filter(|g| g.active && g.gate == Gate::Fast95)
                .map(|g| {
                    let hit = if g.name == "daromadar-types" {
                        types_hit
                    } else {
                        96
                    };
                    lcov_record(&format!("crates/{}/src/lib.rs", g.name), 100, hit)
                })
                .collect()
        };
        let good = dir.join("good.lcov");
        std::fs::write(&good, report(95)).unwrap();
        let mut exec = FakeExec::new();
        assert!(fast(&mut exec, root, Some(&good)).is_ok());
        assert!(exec.seen.is_empty(), "--input must not run llvm-cov");
        let bad = dir.join("bad.lcov");
        std::fs::write(&bad, report(94)).unwrap();
        let err = fast(&mut exec, root, Some(&bad)).unwrap_err();
        assert!(err.to_string().contains("daromadar-types"));
        assert!(fast(&mut exec, root, Some(&dir.join("missing.lcov"))).is_err());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn fast_without_input_runs_the_commands_and_stops_on_failure() {
        let dir = scratch_dir("coverage-fast-run");
        let mut exec = FakeExec::new();
        exec.reply(0, "", "").reply(101, "", "");
        let err = fast(&mut exec, &dir, None).unwrap_err();
        assert!(err.to_string().contains("cargo llvm-cov nextest"), "{err}");
        assert_eq!(exec.seen.len(), 2);
        assert!(dir.join("target/coverage").is_dir());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn merged_floors_pass_fail_and_missing_data() {
        let text = lcov_record("crates/zaamin-pg/src/lib.rs", 1_000, 913)
            + &lcov_record("crates/daromadar-types/src/system.rs", 10, 9);
        let s = sums(&text);
        let floor = |tenths| ratchet::Floor {
            tenths,
            commit: "c".to_owned(),
            date: "d".to_owned(),
            reason: None,
        };
        let mut floors = Floors::new();
        floors.insert("zaamin-pg".to_owned(), floor(913));
        floors.insert("daromadar-types/system".to_owned(), floor(950));
        floors.insert("silsila-pg".to_owned(), floor(800));
        let rows = evaluate_merged(&s, &floors);
        let verdict = |key: &str| rows.iter().find(|r| r.entry.key == key).unwrap().verdict;
        assert_eq!(verdict("zaamin-pg"), Verdict::Pass);
        assert_eq!(verdict("daromadar-types/system"), Verdict::Fail);
        assert_eq!(verdict("silsila-pg"), Verdict::NoData);
        assert_eq!(verdict("tijori-pg"), Verdict::Inactive);
        let rendered = render_merged(&s, &rows);
        assert!(
            rendered
                .iter()
                .any(|l| l.contains("zaamin-pg") && l.contains("91.30%"))
        );
        assert!(
            rendered
                .iter()
                .any(|l| l.contains("silsila-pg") && l.contains("no lines measured"))
        );
    }

    fn entry(key: &str, found: u64, hit: u64, active: bool) -> ratchet::Entry {
        ratchet::Entry {
            key: key.to_owned(),
            lines: Lines { found, hit },
            active,
        }
    }

    #[test]
    fn an_active_entry_without_a_floor_fails_and_a_skeleton_is_reported() {
        let rows = evaluate_entries(
            vec![
                entry("zaamin-pg", 100, 10, true),
                entry("silsila-pg", 1_000, 803, true), // earns exactly 80.0
                entry("nuqta-pg", 0, 0, true),
                entry("tijori-pg", 100, 10, false),
                entry("daromadar-types/system", 100, 0, true),
            ],
            &Floors::new(),
        );
        let verdicts: Vec<Verdict> = rows.iter().map(|r| r.verdict).collect();
        assert_eq!(
            verdicts,
            [
                Verdict::MissingFloor,
                Verdict::MissingFloor,
                Verdict::MissingFloor,
                Verdict::Inactive,
                Verdict::MissingFloor,
            ]
        );
        let rendered = render_merged(&Attribution::new(), &rows);
        let line = |key: &str| {
            // The last line naming the key: the ratchet table follows the crate table.
            rendered
                .iter()
                .rev()
                .find(|l| l.trim_start().starts_with(key))
                .cloned()
                .unwrap()
        };
        assert!(line("zaamin-pg").contains("needs a first floor >= 80.0"));
        assert!(line("silsila-pg").contains("FAIL (active entry has no floor"));
        assert!(!line("silsila-pg").contains("needs a first floor"));
        assert!(line("tijori-pg").contains("skeleton, reported only"));
        // With a floor, an active entry with lines is judged against it.
        let mut floors = Floors::new();
        floors.insert(
            "daromadar-types/system".to_owned(),
            ratchet::Floor {
                tenths: 885,
                commit: "c".to_owned(),
                date: "d".to_owned(),
                reason: None,
            },
        );
        let rows = evaluate_entries(
            vec![
                entry("daromadar-types/system", 27, 24, true),
                entry("daromadar-types/system", 27, 23, true),
            ],
            &floors,
        );
        assert_eq!(rows[0].verdict, Verdict::Pass);
        assert_eq!(rows[1].verdict, Verdict::Fail);
    }

    #[test]
    fn merged_fails_for_an_active_system_module_without_a_floor() {
        let dir = scratch_dir("coverage-merged-missing");
        std::fs::create_dir_all(dir.join("xtask")).unwrap();
        std::fs::write(dir.join(ratchet::RATCHET_FILE), "[floors]\n").unwrap();
        let report = dir.join("merged.lcov");
        std::fs::write(
            &report,
            format!(
                "SF:{}/crates/daromadar-types/src/system.rs\nLF:100\nLH:0\nend_of_record\n",
                dir.display()
            ),
        )
        .unwrap();
        let err = merged(&mut FakeExec::new(), &dir, Some(&report)).unwrap_err();
        let text = err.to_string();
        assert!(text.contains("daromadar-types/system"), "{text}");
        assert!(text.contains("without a floor"), "{text}");
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn merged_rejects_a_misspelled_ratchet_key() {
        let dir = scratch_dir("coverage-merged-typo");
        std::fs::create_dir_all(dir.join("xtask")).unwrap();
        std::fs::write(
            dir.join(ratchet::RATCHET_FILE),
            "[floors]\n\"zaamin-pgg\" = { lines = 90.0, commit = \"c\", date = \"d\" }\n",
        )
        .unwrap();
        let report = dir.join("merged.lcov");
        std::fs::write(
            &report,
            format!(
                "SF:{}/crates/zaamin-pg/src/lib.rs\nLF:100\nLH:10\nend_of_record\n",
                dir.display()
            ),
        )
        .unwrap();
        let err = merged(&mut FakeExec::new(), &dir, Some(&report)).unwrap_err();
        assert!(format!("{err:#}").contains("zaamin-pgg"), "{err:#}");
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn merged_with_input_uses_the_ratchet_file() {
        let dir = scratch_dir("coverage-merged");
        std::fs::create_dir_all(dir.join("xtask")).unwrap();
        std::fs::write(
            dir.join(ratchet::RATCHET_FILE),
            "[floors]\n\"zaamin-pg\" = { lines = 90.0, commit = \"c\", date = \"d\" }\n",
        )
        .unwrap();
        let root_lcov = |hit| {
            format!(
                "SF:{}/crates/zaamin-pg/src/lib.rs\nLF:100\nLH:{hit}\nend_of_record\n",
                dir.display()
            )
        };
        let report = dir.join("merged.lcov");
        std::fs::write(&report, root_lcov(90)).unwrap();
        let mut exec = FakeExec::new();
        assert!(merged(&mut exec, &dir, Some(&report)).is_ok());
        std::fs::write(&report, root_lcov(89)).unwrap();
        let err = merged(&mut exec, &dir, Some(&report)).unwrap_err();
        assert!(err.to_string().contains("zaamin-pg"));
        std::fs::remove_dir_all(dir).unwrap();
    }

    fn junit_case(binary: &str, name: &str, outcome: junit::Outcome) -> junit::TestCase {
        junit::TestCase {
            binary: binary.to_owned(),
            name: name.to_owned(),
            time: None,
            outcome,
        }
    }

    #[test]
    fn real_model_check_only_applies_to_active_crates() {
        // Before the crates are active, nothing is required, even without an integration run.
        assert!(check_real_model_runs(None, |_| false).is_ok());
        // Active nuqta-embed without an integration run fails.
        let err = check_real_model_runs(None, |n| n == "nuqta-embed").unwrap_err();
        assert!(err.to_string().contains("nuqta-embed's real-model tests"));
        let report = junit::Report {
            total: None,
            cases: vec![
                junit_case(
                    "nuqta-embed::integration",
                    "models::bge",
                    junit::Outcome::Failed,
                ),
                junit_case(
                    "daromadar-memory::integration",
                    "real_model_eval::recall",
                    junit::Outcome::Passed,
                ),
            ],
        };
        // A failed nuqta-embed test does not count.
        assert!(check_real_model_runs(Some(&report), |n| n == "nuqta-embed").is_err());
        assert!(check_real_model_runs(Some(&report), |n| n == "daromadar-memory").is_ok());
        let mut passing = report.clone();
        passing.cases.push(junit_case(
            "nuqta-embed::integration",
            "models::potion",
            junit::Outcome::Passed,
        ));
        assert!(check_real_model_runs(Some(&passing), |_| true).is_ok());
        // A memory test outside the eval module does not count.
        let other = junit::Report {
            total: None,
            cases: vec![junit_case(
                "daromadar-memory::integration",
                "pg::recall",
                junit::Outcome::Passed,
            )],
        };
        assert!(check_real_model_runs(Some(&other), |n| n == "daromadar-memory").is_err());
    }

    #[test]
    fn ratchet_lower_and_raise_write_the_file() {
        let dir = scratch_dir("coverage-ratchet");
        std::fs::create_dir_all(dir.join("xtask")).unwrap();
        let file = dir.join(ratchet::RATCHET_FILE);
        std::fs::write(
            &file,
            "# header\n[floors]\n\"nuqta-pg\" = { lines = 91.3, commit = \"c\", date = \"d\" }\n\
             \"zaamin-pg\" = { lines = 90.0, commit = \"c\", date = \"d\" }\n",
        )
        .unwrap();
        let mut exec = FakeExec::new();
        exec.reply(0, "abc1234\n", "");
        ratchet_command(&mut exec, &dir, None, Some("nuqta-pg=88.0"), Some("flaky")).unwrap();
        let floors = ratchet::parse_floors(&std::fs::read_to_string(&file).unwrap()).unwrap();
        assert_eq!(floors["nuqta-pg"].tenths, 880);
        assert_eq!(floors["nuqta-pg"].commit, "abc1234");
        assert_eq!(floors["nuqta-pg"].reason.as_deref(), Some("flaky"));
        // Raising needs a merged report; none exists here.
        let err = ratchet_command(&mut exec, &dir, None, None, None).unwrap_err();
        assert!(err.to_string().contains("no merged report"));
        // With a report whose crates are all inactive (and active entries that already have floors but no lines
        // in it), nothing changes and nothing fails.
        let report = dir.join("merged.lcov");
        std::fs::write(
            &report,
            format!(
                "SF:{}/crates/nuqta-pg/src/lib.rs\nLF:100\nLH:100\nend_of_record\n",
                dir.display()
            ),
        )
        .unwrap();
        ratchet_command(&mut exec, &dir, Some(&report), None, None).unwrap();
        let after = ratchet::parse_floors(&std::fs::read_to_string(&file).unwrap()).unwrap();
        assert_eq!(after, floors);
        assert!(ratchet_command(&mut exec, &dir, None, Some("nuqta-pg=1.0"), None).is_err());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn short_commit_falls_back_to_unknown() {
        let mut exec = FakeExec::new();
        exec.reply(128, "", "fatal: not a git repository");
        assert_eq!(short_commit(&mut exec), "unknown");
        let mut exec = FakeExec::new();
        exec.not_found();
        assert_eq!(short_commit(&mut exec), "unknown");
        assert_eq!(today().len(), 10);
    }

    #[test]
    fn clap_rejects_lower_without_reason_and_reason_without_lower() {
        use clap::Parser as _;
        let parse = |args: &[&str]| {
            crate::Cli::try_parse_from(
                ["xtask", "coverage", "ratchet"]
                    .iter()
                    .chain(args.iter())
                    .copied(),
            )
        };
        assert!(parse(&["--lower", "zaamin-pg=90.0"]).is_err());
        assert!(parse(&["--reason", "x"]).is_err());
        assert!(parse(&["--lower", "zaamin-pg=90.0", "--reason", "x"]).is_ok());
    }

    /// Slow tier: probes T-2 and T-3 (spec 11 §3.1 Exit) re-run against the checked-in two-crate
    /// fixture `xtask/testdata/toolchain/`, so a cargo-llvm-cov or cargo-nextest upgrade that breaks
    /// them fails here before it breaks the merged gate.
    mod slow {
        use std::process::Command;

        use super::*;

        /// Hit count per line of `file` (a path suffix) in an LCOV text, from its `DA:` records.
        fn line_hits(lcov: &str, file: &str) -> std::collections::BTreeMap<u64, u64> {
            let mut hits = std::collections::BTreeMap::new();
            let mut inside = false;
            for line in lcov.lines() {
                if let Some(path) = line.strip_prefix("SF:") {
                    inside = path.replace('\\', "/").ends_with(file);
                } else if line == "end_of_record" {
                    inside = false;
                } else if inside && let Some(da) = line.strip_prefix("DA:") {
                    let mut parts = da.split(',');
                    if let (Some(l), Some(c)) = (parts.next(), parts.next())
                        && let (Ok(l), Ok(c)) = (l.parse(), c.parse())
                    {
                        hits.insert(l, c);
                    }
                }
            }
            hits
        }

        /// The 1-based line of the first line of `source` that contains `needle`, plus one (the
        /// function body, which carries the counter even when the signature line has none).
        fn body_line(source: &str, needle: &str) -> u64 {
            let at = source.lines().position(|l| l.contains(needle)).unwrap();
            u64::try_from(at).unwrap() + 2
        }

        /// Runs `cargo <args>` in `dir` with a clean coverage environment (no outer llvm-cov or
        /// nextest variables, a target directory inside `dir`).
        fn cargo(dir: &Path, args: &[&str], profile: Option<&str>) {
            let mut cmd = Command::new(std::env::var_os("CARGO").unwrap_or_else(|| "cargo".into()));
            for (key, _) in std::env::vars_os() {
                let key = key.to_string_lossy().into_owned();
                if key.starts_with("NEXTEST")
                    || key.starts_with("CARGO_LLVM_COV")
                    || key.starts_with("LLVM_")
                    || [
                        "RUSTFLAGS",
                        "CARGO_ENCODED_RUSTFLAGS",
                        "CARGO_BUILD_TARGET_DIR",
                    ]
                    .contains(&key.as_str())
                {
                    cmd.env_remove(&key);
                }
            }
            if let Some(profile) = profile {
                cmd.env("NEXTEST_PROFILE", profile);
            }
            let out = cmd
                .args(args)
                .current_dir(dir)
                .env("CARGO_TARGET_DIR", dir.join("target"))
                .output()
                .unwrap();
            assert!(
                out.status.success(),
                "cargo {} failed:\n{}",
                args.join(" "),
                String::from_utf8_lossy(&out.stderr)
            );
        }

        fn report(dir: &Path, name: &str) -> String {
            let path = dir.join(name);
            cargo(
                dir,
                &[
                    "llvm-cov",
                    "report",
                    "--lcov",
                    "--output-path",
                    &path.display().to_string(),
                ],
                None,
            );
            std::fs::read_to_string(path).unwrap()
        }

        #[test]
        fn toolchain_t2_t3_coverage_accumulates_and_covers_spawned_binaries() {
            let fixture = workspace_root().join("xtask/testdata/toolchain");
            let dir = scratch_dir("toolchain-t2-t3");
            crate::version::copy_tree(&fixture, &dir).unwrap();
            let lib = std::fs::read_to_string(dir.join("tlib/src/lib.rs")).unwrap();
            let (a, b, via_bin) = (
                body_line(&lib, "pub fn a()"),
                body_line(&lib, "pub fn b()"),
                body_line(&lib, "pub fn only_via_bin()"),
            );
            let lib_hits = |lcov: &str, line: u64| {
                line_hits(lcov, "tlib/src/lib.rs")
                    .get(&line)
                    .copied()
                    .unwrap_or(0)
            };

            // T-2: two --no-report runs accumulate, and one report merges them.
            cargo(&dir, &["llvm-cov", "clean", "--workspace"], None);
            let run = |filter: &str| {
                cargo(
                    &dir,
                    &[
                        "llvm-cov",
                        "nextest",
                        "--workspace",
                        "--lib",
                        "--no-report",
                        "--locked",
                        "--offline",
                        "-E",
                        filter,
                    ],
                    None,
                );
            };
            run("test(=tests::a)");
            let first = report(&dir, "run1.lcov");
            assert!(
                lib_hits(&first, a) > 0,
                "a not covered after run 1:\n{first}"
            );
            assert_eq!(lib_hits(&first, b), 0, "b covered before its run");
            run("test(=tests::b)");
            let second = report(&dir, "run2.lcov");
            assert!(lib_hits(&second, a) > 0, "run 1 was lost:\n{second}");
            assert!(lib_hits(&second, b) > 0, "run 2 was not counted:\n{second}");
            assert_eq!(lib_hits(&second, via_bin), 0);

            // T-3: a binary spawned through CARGO_BIN_EXE_<name> contributes coverage.
            cargo(
                &dir,
                &[
                    "llvm-cov",
                    "nextest",
                    "--workspace",
                    "--test",
                    "integration",
                    "--no-report",
                    "--locked",
                    "--offline",
                ],
                Some("integration"),
            );
            let merged = report(&dir, "merged.lcov");
            let main_hits = line_hits(&merged, "tbin/src/main.rs");
            assert!(
                main_hits.values().any(|c| *c > 0),
                "tbin/src/main.rs not covered:\n{merged}"
            );
            assert!(
                lib_hits(&merged, via_bin) > 0,
                "only_via_bin not covered:\n{merged}"
            );
            // The parsed report attributes the binary's lines like any other file.
            let records = lcov::parse(&merged).unwrap();
            assert!(
                records
                    .iter()
                    .any(|r| r.path.ends_with("tbin/src/main.rs") && r.lines.hit > 0)
            );
            std::fs::remove_dir_all(dir).unwrap();
        }
    }
}
