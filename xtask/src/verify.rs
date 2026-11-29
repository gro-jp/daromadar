//! `cargo xtask verify [--ci] [--full] [--release]`: the verification loop (spec 11 §7, the command
//! list of spec 00 §14).
//!
//! **Per task** (`cargo xtask verify`, spec 11 §7.1), in this order, stopping at the first failure:
//!
//! ```text
//! cargo fmt --all -- --check
//! cargo clippy --workspace --all-targets --all-features --locked -- -D warnings
//! cargo deny check
//! cargo xtask asset-licences
//! cargo xtask dag
//! cargo xtask lint-deploy
//! cargo xtask invariants
//! cargo nextest run --workspace --lib --locked
//! cargo xtask test-budget
//! cargo xtask coverage fast
//! ```
//!
//! **`--ci`** uses CI's budget flags (`test-budget --max-ms 300 --total-s 0`), then adds the doctests
//! (`cargo test --workspace --doc --exclude tijori-cli --locked`, then `cargo test -p tijori-cli
//! --doc --locked`) and the MSRV check of the CI `lint` job (`cargo +1.94 check --workspace
//! --all-targets --all-features --locked`), so one local command reproduces CI's `lint`, `test` and
//! `coverage` jobs.
//!
//! **`--full`** (spec 11 §7.2, the local gate before a code pull request is merged) loads
//! `.config/it.env` when it exists and always sets `DAROMADAR_IT_REQUIRED=1` on top of it (an it.env
//! value included), so `it-setup`, the merged coverage run and every child process treat a missing
//! integration service as an error instead of skipping it: the full gate never passes on skipped
//! integration tests. It runs the per-task loop, then: the doctests; the slow tier; the MSRV check;
//! the planted-violation check; `it-setup`; the merged coverage run; `invariants --listed`;
//! `schema-snapshot --check`; `fixtures check`; `probes list --check`; `ci-images --check`.
//!
//! **`--release`** (spec 11 §7.4) checks that the shipped binaries carry no test or dev code; see
//! [`release`]. Alone it runs only that check; with `--ci` or `--full` it runs after them. Until
//! M2 it prints "skipped until M2".
//!
//! The `cargo xtask <name>` steps run in this process (no second build of xtask). A summary table
//! with each step's result and time is printed at the end, also after a failure.
//!
//! Before the first step, verify samples what `test-budget` judges the total against: `CI` and
//! the 1-minute load on the physical cores (spec 11 §5.2). It prints the sample and hands it to
//! the `test-budget` step, so the load exemption sees outside load, not the load of verify's own
//! fmt, clippy and fast-tier builds. Every step, the recheck of `test-budget` included, spawns
//! through the one executor of [`SystemRunner`] and sees its environment.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use anyhow::Context as _;
use clap::{Args, Parser as _};

use crate::output;
use crate::test_budget::{LoadReading, Machine, TestBudgetArgs};

pub mod exec;
pub mod planted;
pub mod release;

use exec::{Cmd, EnvView, Exec, SystemExec, workspace_root};

/// Where `verify --full` reads local integration settings (git-ignored, spec 11 §5.3).
pub const IT_ENV_FILE: &str = ".config/it.env";

/// Arguments of `cargo xtask verify`.
#[derive(Debug, Clone, Default, Args)]
pub struct VerifyArgs {
    /// CI budget flags plus the doctests and the MSRV check (spec 11 §7.1, §8.1).
    #[arg(long)]
    pub ci: bool,
    /// The full local gate: slow tier, MSRV, integration, merged coverage and more (spec 11 §7.2).
    #[arg(long)]
    pub full: bool,
    /// The release check: no test or dev features in the shipped binaries (spec 11 §7.4).
    #[arg(long)]
    pub release: bool,
}

/// What a step does.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Action {
    /// Run an external command.
    Command(Cmd),
    /// Run another xtask subcommand in this process, from its argument vector (`["dag"]`).
    Xtask(Vec<String>),
    /// `cargo xtask test-budget` with these budgets.
    TestBudget(TestBudgetArgs),
    /// `cargo xtask coverage fast` (runs the llvm-cov commands of spec 11 §6.3).
    CoverageFast,
    /// `cargo xtask coverage merged` (the merged commands of spec 11 §6.3).
    CoverageMerged,
    /// `cargo xtask it-setup`.
    ItSetup,
    /// `cargo xtask ci-images --check`.
    CiImages,
    /// The planted-violation check of spec 00 §Tests.
    PlantedViolation,
    /// Step 1 of the release check.
    ReleaseFeatures,
    /// Step 3 of the release check.
    ServeCheck,
    /// A step that belongs to a later milestone: printed as "skipped until <milestone>".
    Skip {
        /// The milestone that enables the step.
        milestone: &'static str,
    },
}

/// One step of the loop.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Step {
    /// The command as shown to the user.
    pub label: String,
    /// What runs.
    pub action: Action,
}

impl Step {
    fn command(cmd: Cmd) -> Self {
        Self {
            label: cmd.display(),
            action: Action::Command(cmd),
        }
    }

    fn xtask(args: &[&str]) -> Self {
        Self {
            label: format!("cargo xtask {}", args.join(" ")),
            action: Action::Xtask(args.iter().map(|a| (*a).to_owned()).collect()),
        }
    }

    fn internal(label: &str, action: Action) -> Self {
        Self {
            label: label.to_owned(),
            action,
        }
    }
}

/// The doctest pair (spec 11 §7.1): `tijori-cli` separately, so `tijori-core/reveal` stays off
/// `tijori-core`'s own doctests.
fn doctests() -> [Step; 2] {
    [
        Step::command(Cmd::cargo([
            "test",
            "--workspace",
            "--doc",
            "--exclude",
            "tijori-cli",
            "--locked",
        ])),
        Step::command(Cmd::cargo([
            "test",
            "-p",
            "tijori-cli",
            "--doc",
            "--locked",
        ])),
    ]
}

fn msrv() -> Step {
    Step::command(Cmd::cargo([
        "+1.94",
        "check",
        "--workspace",
        "--all-targets",
        "--all-features",
        "--locked",
    ]))
}

/// The per-task loop of spec 11 §7.1 with the given budgets.
fn per_task(budget: &TestBudgetArgs) -> Vec<Step> {
    let budget_label = if *budget == TestBudgetArgs::default() {
        "cargo xtask test-budget".to_owned()
    } else {
        format!(
            "cargo xtask test-budget --max-ms {} --total-s {}",
            budget.max_ms, budget.total_s
        )
    };
    vec![
        Step::command(Cmd::cargo(["fmt", "--all", "--", "--check"])),
        Step::command(Cmd::cargo([
            "clippy",
            "--workspace",
            "--all-targets",
            "--all-features",
            "--locked",
            "--",
            "-D",
            "warnings",
        ])),
        Step::command(Cmd::cargo(["deny", "check"])),
        Step::xtask(&["asset-licences"]),
        Step::xtask(&["dag"]),
        Step::xtask(&["lint-deploy"]),
        Step::xtask(&["invariants"]),
        Step::command(Cmd::cargo([
            "nextest",
            "run",
            "--workspace",
            "--lib",
            "--locked",
        ])),
        Step::internal(&budget_label, Action::TestBudget(budget.clone())),
        Step::internal("cargo xtask coverage fast", Action::CoverageFast),
    ]
}

/// The release steps of spec 11 §7.4 (or one "skipped until M2" step before then).
fn release_steps(enabled: bool) -> Vec<Step> {
    if !enabled {
        return vec![Step::internal(
            "cargo xtask verify --release (spec 11 §7.4)",
            Action::Skip {
                milestone: release::RELEASE_CHECK_MILESTONE,
            },
        )];
    }
    let mut steps = vec![Step::internal(
        "release feature check (cargo tree -e features for daromadar-cli, tijori-cli, daromadar-daemon × 4 targets)",
        Action::ReleaseFeatures,
    )];
    steps.extend(release::build_commands().into_iter().map(Step::command));
    steps.push(Step::internal(
        "daromadar serve --check with [dev] tools = true (expects exit 78)",
        Action::ServeCheck,
    ));
    steps
}

/// The full step list for a combination of flags.
pub fn plan(args: &VerifyArgs) -> Vec<Step> {
    plan_with(args, release::RELEASE_CHECK_ENABLED)
}

/// [`plan`] with the release switch as a parameter (tested both ways).
pub fn plan_with(args: &VerifyArgs, release_enabled: bool) -> Vec<Step> {
    if args.release && !args.ci && !args.full {
        return release_steps(release_enabled);
    }
    let budget = if args.ci {
        TestBudgetArgs {
            max_ms: 300,
            total_s: 0,
        }
    } else {
        TestBudgetArgs::default()
    };
    let mut steps = per_task(&budget);
    if args.ci || args.full {
        steps.extend(doctests());
    }
    if args.full {
        steps.push(Step::command(Cmd::cargo([
            "nextest",
            "run",
            "--workspace",
            "--lib",
            "--profile",
            "slow",
            "--locked",
            "--no-tests=warn",
        ])));
        steps.push(msrv());
        steps.push(Step::internal(
            "planted violation (reqwest in zaamin-core: dag R2 and deny bans must fail)",
            Action::PlantedViolation,
        ));
        steps.push(Step::internal("cargo xtask it-setup", Action::ItSetup));
        steps.push(Step::internal(
            "cargo xtask coverage merged",
            Action::CoverageMerged,
        ));
        steps.push(Step::xtask(&["invariants", "--listed"]));
        steps.push(Step::xtask(&["schema-snapshot", "--check"]));
        steps.push(Step::xtask(&["fixtures", "check"]));
        steps.push(Step::xtask(&["probes", "list", "--check"]));
        steps.push(Step::internal(
            "cargo xtask ci-images --check",
            Action::CiImages,
        ));
    } else if args.ci {
        steps.push(msrv());
    }
    if args.release {
        steps.extend(release_steps(release_enabled));
    }
    steps
}

/// Runs one step's action. Implemented by the real [`SystemRunner`] and by test fakes.
pub trait StepRunner {
    /// Runs the action; an `Err` fails the step.
    ///
    /// # Errors
    ///
    /// Whatever the step reports.
    fn run(&mut self, action: &Action) -> anyhow::Result<()>;
}

/// How one step ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StepResult {
    /// Exit 0 / `Ok`.
    Passed,
    /// The step failed with this message.
    Failed(String),
    /// A later milestone's step.
    Skipped(&'static str),
    /// Not reached because an earlier step failed.
    NotRun,
}

/// One row of the summary.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Outcome {
    /// The step's label.
    pub label: String,
    /// How it ended.
    pub result: StepResult,
    /// Wall-clock time (zero for skipped and not-run steps).
    pub elapsed: Duration,
}

/// Runs `steps` in order and stops at the first failure; every step appears in the result.
pub fn execute(steps: &[Step], runner: &mut dyn StepRunner) -> Vec<Outcome> {
    let mut outcomes = Vec::with_capacity(steps.len());
    let mut failed = false;
    let total = steps.len();
    for (index, step) in steps.iter().enumerate() {
        if failed {
            outcomes.push(Outcome {
                label: step.label.clone(),
                result: StepResult::NotRun,
                elapsed: Duration::ZERO,
            });
            continue;
        }
        if let Action::Skip { milestone } = step.action {
            output::notice(&format!(
                "==> [{}/{total}] {}: skipped until {milestone}",
                index + 1,
                step.label
            ));
            outcomes.push(Outcome {
                label: step.label.clone(),
                result: StepResult::Skipped(milestone),
                elapsed: Duration::ZERO,
            });
            continue;
        }
        output::notice(&format!("==> [{}/{total}] {}", index + 1, step.label));
        let started = Instant::now();
        let result = match runner.run(&step.action) {
            Ok(()) => StepResult::Passed,
            Err(err) => {
                failed = true;
                StepResult::Failed(format!("{err:#}"))
            }
        };
        outcomes.push(Outcome {
            label: step.label.clone(),
            result,
            elapsed: started.elapsed(),
        });
    }
    outcomes
}

/// The summary table printed after the run.
pub fn render_summary(outcomes: &[Outcome]) -> Vec<String> {
    let mut lines = vec!["verify summary:".to_owned()];
    for outcome in outcomes {
        let (status, time) = match &outcome.result {
            StepResult::Passed => ("PASS".to_owned(), format_elapsed(outcome.elapsed)),
            StepResult::Failed(_) => ("FAIL".to_owned(), format_elapsed(outcome.elapsed)),
            StepResult::Skipped(milestone) => (format!("SKIP until {milestone}"), String::new()),
            StepResult::NotRun => ("not run".to_owned(), String::new()),
        };
        lines.push(format!("  {status:<14} {time:>8}  {}", outcome.label));
    }
    let count = |f: fn(&StepResult) -> bool| outcomes.iter().filter(|o| f(&o.result)).count();
    let passed = count(|r| matches!(r, StepResult::Passed));
    let skipped = count(|r| matches!(r, StepResult::Skipped(_)));
    let not_run = count(|r| matches!(r, StepResult::NotRun));
    match outcomes.iter().find_map(|o| match &o.result {
        StepResult::Failed(message) => Some((o.label.as_str(), message.as_str())),
        _ => None,
    }) {
        Some((label, message)) => {
            lines.push(format!(
                "verify: FAILED at `{label}` ({passed} passed, {not_run} not run, {skipped} skipped)"
            ));
            lines.push(format!("  reason: {message}"));
        }
        None => lines.push(format!(
            "verify: all {passed} step(s) passed ({skipped} skipped until a later milestone)"
        )),
    }
    lines
}

fn format_elapsed(elapsed: Duration) -> String {
    format!("{:.1}s", elapsed.as_secs_f64())
}

/// The real [`StepRunner`]: runs every step through one executor (a [`SystemExec`] carrying the
/// env overlay, or a fake in tests) and the [`EnvView`] of this verify run.
#[derive(Debug)]
pub struct SystemRunner<E: Exec = SystemExec> {
    exec: E,
    env: EnvView,
    root: PathBuf,
    /// What `test-budget` judges the total against: `CI` and the load sampled when verify
    /// started, before any step built anything (spec 11 §5.2). `None` samples at the step.
    machine: Option<Machine>,
}

impl SystemRunner {
    /// A runner for the workspace at `root`; children get the overlay of `env`.
    pub fn new(root: PathBuf, env: EnvView) -> Self {
        let exec = SystemExec::with_env(&env);
        SystemRunner::with_exec(root, env, exec)
    }
}

impl<E: Exec> SystemRunner<E> {
    /// A runner that spawns through `exec`.
    pub fn with_exec(root: PathBuf, env: EnvView, exec: E) -> Self {
        Self {
            exec,
            env,
            root,
            machine: None,
        }
    }

    /// Hands `test-budget` the machine sampled at verify's start.
    #[must_use]
    pub fn with_machine(mut self, machine: Option<Machine>) -> Self {
        self.machine = machine;
        self
    }

    /// The executor, for tests that inspect what was spawned.
    pub fn exec(&self) -> &E {
        &self.exec
    }

    fn target_dir(&self) -> anyhow::Result<PathBuf> {
        let metadata = cargo_metadata::MetadataCommand::new()
            .manifest_path(self.root.join("Cargo.toml"))
            .no_deps()
            .other_options(vec!["--locked".to_owned()])
            .exec()
            .context("running `cargo metadata --no-deps --locked`")?;
        Ok(metadata.target_directory.into_std_path_buf())
    }
}

impl<E: Exec> StepRunner for SystemRunner<E> {
    fn run(&mut self, action: &Action) -> anyhow::Result<()> {
        match action {
            Action::Command(cmd) => exec::run_checked(&mut self.exec, cmd),
            Action::Xtask(args) => {
                let cli = crate::Cli::try_parse_from(exec::os_args(args))
                    .with_context(|| format!("parsing `cargo xtask {}`", args.join(" ")))?;
                crate::run(cli)
            }
            Action::TestBudget(budget) => {
                let machine = match &self.machine {
                    Some(machine) => machine.clone(),
                    None => Machine::sample(&self.env, budget, &mut self.exec),
                };
                crate::test_budget::run_with(&mut self.exec, &machine, &self.root, budget)
            }
            Action::CoverageFast => crate::coverage::fast(&mut self.exec, &self.root, None),
            Action::CoverageMerged => crate::coverage::merged(&mut self.exec, &self.root, None),
            Action::ItSetup => crate::it::setup(&mut self.exec, &self.env),
            Action::CiImages => crate::ci_images::check(&self.root),
            Action::PlantedViolation => planted::run(&mut self.exec, &self.root, &self.env),
            Action::ReleaseFeatures => release::check_features(&mut self.exec),
            Action::ServeCheck => {
                let target = self.target_dir()?;
                release::serve_check(&mut self.exec, &target)
            }
            Action::Skip { .. } => Ok(()),
        }
    }
}

/// The budgets of the plan's `test-budget` step, if it has one.
fn budget_of(steps: &[Step]) -> Option<&TestBudgetArgs> {
    steps.iter().find_map(|step| match &step.action {
        Action::TestBudget(budget) => Some(budget),
        _ => None,
    })
}

/// What the plan's `test-budget` step will judge the total against, sampled now (verify calls it
/// before the first step): `CI` from `env` and, when it can matter, the load through `read_load`.
/// `None` when the plan has no `test-budget` step; then nothing is read.
pub fn sample_machine(
    steps: &[Step],
    env: &EnvView,
    read_load: impl FnOnce() -> anyhow::Result<crate::test_budget::load::Load>,
) -> Option<Machine> {
    budget_of(steps).map(|budget| Machine::probe(env, budget, read_load))
}

/// The line verify prints about the sample.
pub fn describe_machine(machine: &Machine) -> String {
    if machine.ci {
        return "verify: CI is set: test-budget keeps CI's rule (raw times, no recheck, load not \
                read)"
            .to_owned();
    }
    match &machine.load {
        LoadReading::Known(load) => format!(
            "verify: load at start, before any build: {load}; test-budget {}",
            if machine.exempting_load().is_some() {
                "will report the total NOT MEASURABLE"
            } else {
                "will judge the total"
            }
        ),
        LoadReading::Unknown(reason) => {
            format!("verify: load at start unknown ({reason}); test-budget will judge the total")
        }
        LoadReading::NotRead => {
            "verify: load not read: test-budget does not check the total".to_owned()
        }
    }
}

/// Reads `.config/it.env` under `root` when it exists.
///
/// # Errors
///
/// When the file exists but cannot be read or parsed.
pub fn load_it_env(root: &Path) -> anyhow::Result<Option<BTreeMap<String, String>>> {
    let path = root.join(IT_ENV_FILE);
    match std::fs::read_to_string(&path) {
        Ok(text) => exec::parse_env_file(&text)
            .map(Some)
            .with_context(|| format!("parsing {}", path.display())),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(err) => Err(err).with_context(|| format!("reading {}", path.display())),
    }
}

/// The environment of `verify --full`: the process environment, the values of `.config/it.env` (when
/// it exists) on top, and `DAROMADAR_IT_REQUIRED=1` on top of both.
pub fn full_env(it_env: Option<BTreeMap<String, String>>) -> EnvView {
    let mut overlay = it_env.unwrap_or_default();
    overlay.insert(crate::it::REQUIRED.to_owned(), "1".to_owned());
    EnvView::with_overlay(overlay)
}

/// Runs the verification loop.
///
/// # Errors
///
/// When a step fails (after the summary has been printed) or `.config/it.env` is invalid.
pub fn run(args: VerifyArgs) -> anyhow::Result<()> {
    let root = workspace_root();
    let env = if args.full {
        let it_env = load_it_env(&root)?;
        match &it_env {
            Some(values) => {
                // Names only: the values may hold passwords.
                let names: Vec<&str> = values.keys().map(String::as_str).collect();
                output::notice(&format!(
                    "verify: loaded {IT_ENV_FILE} ({})",
                    if names.is_empty() {
                        "empty".to_owned()
                    } else {
                        names.join(", ")
                    }
                ));
            }
            None => output::notice(&format!(
                "verify: no {IT_ENV_FILE}; integration services come from the environment only"
            )),
        }
        output::notice(&format!(
            "verify: --full sets {}=1: a missing integration service fails the gate",
            crate::it::REQUIRED
        ));
        full_env(it_env)
    } else {
        EnvView::process()
    };
    let steps = plan(&args);
    // Sample the load before the first step: fmt, clippy and the fast tier build, and on the dev
    // machine a build alone lifts the 1-minute load above all 8 physical cores, far over the
    // half-the-cores threshold (spec 11 §5.2).
    let mut exec = SystemExec::with_env(&env);
    let machine = sample_machine(&steps, &env, || crate::test_budget::read_load(&mut exec));
    if let Some(machine) = &machine {
        output::notice(&describe_machine(machine));
    }
    let mut runner = SystemRunner::with_exec(root, env, exec).with_machine(machine);
    let outcomes = execute(&steps, &mut runner);
    for line in render_summary(&outcomes) {
        output::notice(&line);
    }
    match outcomes.iter().find_map(|o| match &o.result {
        StepResult::Failed(message) => Some((o.label.clone(), message.clone())),
        _ => None,
    }) {
        Some((label, message)) => anyhow::bail!("verify failed at `{label}`: {message}"),
        None => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn labels(steps: &[Step]) -> Vec<String> {
        steps.iter().map(|s| s.label.clone()).collect()
    }

    const PER_TASK: [&str; 10] = [
        "cargo fmt --all -- --check",
        "cargo clippy --workspace --all-targets --all-features --locked -- -D warnings",
        "cargo deny check",
        "cargo xtask asset-licences",
        "cargo xtask dag",
        "cargo xtask lint-deploy",
        "cargo xtask invariants",
        "cargo nextest run --workspace --lib --locked",
        "cargo xtask test-budget",
        "cargo xtask coverage fast",
    ];

    #[test]
    fn per_task_loop_is_spec_00_section_14_in_order() {
        assert_eq!(labels(&plan(&VerifyArgs::default())), PER_TASK);
    }

    #[test]
    fn ci_uses_ci_budgets_and_adds_doctests_and_msrv() {
        let steps = plan(&VerifyArgs {
            ci: true,
            ..VerifyArgs::default()
        });
        let got = labels(&steps);
        assert_eq!(got[..8], PER_TASK[..8]);
        assert_eq!(got[8], "cargo xtask test-budget --max-ms 300 --total-s 0");
        assert_eq!(
            steps[8].action,
            Action::TestBudget(TestBudgetArgs {
                max_ms: 300,
                total_s: 0
            })
        );
        assert_eq!(
            got[10..],
            [
                "cargo test --workspace --doc --exclude tijori-cli --locked",
                "cargo test -p tijori-cli --doc --locked",
                "cargo +1.94 check --workspace --all-targets --all-features --locked",
            ]
        );
    }

    #[test]
    fn full_adds_spec_11_section_7_2_in_order() {
        let got = labels(&plan(&VerifyArgs {
            full: true,
            ..VerifyArgs::default()
        }));
        assert_eq!(got[..10], PER_TASK);
        assert_eq!(
            got[10..],
            [
                "cargo test --workspace --doc --exclude tijori-cli --locked",
                "cargo test -p tijori-cli --doc --locked",
                "cargo nextest run --workspace --lib --profile slow --locked --no-tests=warn",
                "cargo +1.94 check --workspace --all-targets --all-features --locked",
                "planted violation (reqwest in zaamin-core: dag R2 and deny bans must fail)",
                "cargo xtask it-setup",
                "cargo xtask coverage merged",
                "cargo xtask invariants --listed",
                "cargo xtask schema-snapshot --check",
                "cargo xtask fixtures check",
                "cargo xtask probes list --check",
                "cargo xtask ci-images --check",
            ]
        );
    }

    #[test]
    fn ci_and_full_together_run_doctests_and_msrv_once() {
        let got = labels(&plan(&VerifyArgs {
            ci: true,
            full: true,
            release: false,
        }));
        assert_eq!(got.iter().filter(|l| l.contains("--doc")).count(), 2);
        assert_eq!(got.iter().filter(|l| l.contains("+1.94")).count(), 1);
        assert!(got.contains(&"cargo xtask test-budget --max-ms 300 --total-s 0".to_owned()));
    }

    #[test]
    fn release_is_skipped_until_m2() {
        let steps = plan_with(
            &VerifyArgs {
                release: true,
                ..VerifyArgs::default()
            },
            false,
        );
        assert_eq!(steps.len(), 1);
        assert_eq!(steps[0].action, Action::Skip { milestone: "M2" });
    }

    #[test]
    fn release_steps_when_enabled_build_each_package_separately() {
        let steps = plan_with(
            &VerifyArgs {
                release: true,
                ..VerifyArgs::default()
            },
            true,
        );
        let got = labels(&steps);
        assert_eq!(steps[0].action, Action::ReleaseFeatures);
        assert_eq!(
            got[1..3],
            [
                "cargo build --release --locked -p daromadar-cli",
                "cargo build --release --locked -p tijori-cli",
            ]
        );
        assert_eq!(steps[3].action, Action::ServeCheck);
        // Combined with --full, the release steps come last.
        let full = plan_with(
            &VerifyArgs {
                full: true,
                release: true,
                ci: false,
            },
            true,
        );
        assert_eq!(full.last().map(|s| &s.action), Some(&Action::ServeCheck));
    }

    /// Fails the step whose label contains `fail_on`; records every action it ran.
    struct Fake {
        fail_on: Option<&'static str>,
        ran: Vec<Action>,
        labels: Vec<String>,
    }

    impl StepRunner for Fake {
        fn run(&mut self, action: &Action) -> anyhow::Result<()> {
            self.ran.push(action.clone());
            let label = match action {
                Action::Command(cmd) => cmd.display(),
                Action::Xtask(args) => format!("cargo xtask {}", args.join(" ")),
                other => format!("{other:?}"),
            };
            self.labels.push(label.clone());
            match self.fail_on {
                Some(needle) if label.contains(needle) => anyhow::bail!("{needle} broke"),
                _ => Ok(()),
            }
        }
    }

    #[test]
    fn execute_stops_at_the_first_failure_and_reports_every_step() {
        let steps = plan(&VerifyArgs::default());
        let mut fake = Fake {
            fail_on: Some("xtask dag"),
            ran: Vec::new(),
            labels: Vec::new(),
        };
        let outcomes = execute(&steps, &mut fake);
        assert_eq!(fake.ran.len(), 5, "fmt, clippy, deny, asset-licences, dag");
        assert_eq!(outcomes.len(), steps.len());
        assert_eq!(
            outcomes[4].result,
            StepResult::Failed("xtask dag broke".to_owned())
        );
        assert!(outcomes[5..].iter().all(|o| o.result == StepResult::NotRun));
        let summary = render_summary(&outcomes);
        assert!(
            summary
                .iter()
                .any(|l| l.contains("FAILED at `cargo xtask dag`"))
        );
        assert!(
            summary
                .iter()
                .any(|l| l.contains("reason: xtask dag broke"))
        );
        assert!(summary.iter().any(|l| l.starts_with("  not run")));
    }

    #[test]
    fn execute_reports_skips_and_success() {
        let steps = vec![
            Step::xtask(&["dag"]),
            Step::internal("later", Action::Skip { milestone: "M2" }),
        ];
        let mut fake = Fake {
            fail_on: None,
            ran: Vec::new(),
            labels: Vec::new(),
        };
        let outcomes = execute(&steps, &mut fake);
        assert_eq!(fake.ran, vec![Action::Xtask(vec!["dag".to_owned()])]);
        assert_eq!(outcomes[1].result, StepResult::Skipped("M2"));
        let summary = render_summary(&outcomes);
        assert!(
            summary
                .iter()
                .any(|l| l.contains("SKIP until M2") && l.contains("later"))
        );
        assert!(
            summary
                .last()
                .unwrap()
                .contains("all 1 step(s) passed (1 skipped")
        );
    }

    #[test]
    fn it_env_is_optional_and_parsed() {
        let dir = exec::scratch_dir("verify-it-env");
        assert_eq!(load_it_env(&dir).unwrap(), None);
        std::fs::create_dir_all(dir.join(".config")).unwrap();
        std::fs::write(
            dir.join(IT_ENV_FILE),
            "DAROMADAR_IT_PG_URL=postgres://u@127.0.0.1:5432/postgres\n",
        )
        .unwrap();
        let values = load_it_env(&dir).unwrap().unwrap();
        assert_eq!(values.len(), 1);
        std::fs::write(dir.join(IT_ENV_FILE), "garbage\n").unwrap();
        assert!(load_it_env(&dir).is_err());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn full_env_always_requires_the_integration_services() {
        let it = crate::it::REQUIRED;
        assert!(full_env(None).flag(it));
        assert!(full_env(Some(BTreeMap::new())).flag(it));
        let opted_out: BTreeMap<String, String> = [(it.to_owned(), "0".to_owned())].into();
        let env = full_env(Some(opted_out));
        assert!(env.flag(it));
        assert_eq!(env.overlay().get(it).map(String::as_str), Some("1"));
        let with_url: BTreeMap<String, String> = [(
            "DAROMADAR_IT_PG_URL".to_owned(),
            "postgres://u@h/d".to_owned(),
        )]
        .into();
        let env = full_env(Some(with_url));
        assert_eq!(
            env.get("DAROMADAR_IT_PG_URL").as_deref(),
            Some("postgres://u@h/d")
        );
    }

    #[test]
    fn full_it_setup_fails_without_a_postgres_url() {
        // Empty values hide any URL of the process environment (an empty value counts as unset).
        let it_env: BTreeMap<String, String> = [
            ("DAROMADAR_IT_PG_URL".to_owned(), String::new()),
            ("DAROMADAR_IT_PG_ADMIN_URL".to_owned(), String::new()),
        ]
        .into();
        let mut runner = SystemRunner::new(workspace_root(), full_env(Some(it_env)));
        let err = runner.run(&Action::ItSetup).unwrap_err().to_string();
        assert!(
            err.contains("DAROMADAR_IT_PG_URL is unset and DAROMADAR_IT_REQUIRED=1"),
            "{err}"
        );
        // The --full plan still prepares the services before the merged coverage run.
        let got = labels(&plan(&VerifyArgs {
            full: true,
            ..VerifyArgs::default()
        }));
        let setup = got
            .iter()
            .position(|l| l == "cargo xtask it-setup")
            .unwrap();
        let merged = got
            .iter()
            .position(|l| l == "cargo xtask coverage merged")
            .unwrap();
        assert!(setup < merged);
    }

    #[test]
    fn system_runner_dispatches_in_process_xtask_steps() {
        let mut runner = SystemRunner::new(
            workspace_root(),
            EnvView::isolated(Vec::<(String, String)>::new()),
        );
        // `next-version`-style stubs and real subcommands both run through `crate::run`; an
        // unknown subcommand is a parse error, not a panic.
        let err = runner
            .run(&Action::Xtask(vec!["no-such-subcommand".to_owned()]))
            .unwrap_err();
        assert!(err.to_string().contains("no-such-subcommand"));
        assert!(runner.run(&Action::Skip { milestone: "M2" }).is_ok());
    }

    use crate::test_budget::load::{Cores, Load, LoadAverage};
    use crate::test_budget::recheck;

    fn load_of(hundredths: u32) -> Load {
        Load {
            one_minute: LoadAverage(hundredths),
            cores: Cores {
                count: 8,
                physical: true,
            },
        }
    }

    fn sampled(hundredths: u32) -> Machine {
        Machine {
            ci: false,
            load: LoadReading::Known(load_of(hundredths)),
        }
    }

    #[test]
    fn verify_samples_the_load_once_for_its_test_budget_step() {
        let no_ci = EnvView::isolated([("HOME", "/nowhere")]);
        let mut reads = 0;
        let machine = sample_machine(&plan(&VerifyArgs::default()), &no_ci, || {
            reads += 1;
            Ok(load_of(950))
        });
        assert_eq!(reads, 1);
        assert_eq!(machine, Some(sampled(950)));

        let never = || -> anyhow::Result<Load> { panic!("the load must not be read") };
        // CI: the load is never read.
        let ci = EnvView::isolated([("CI", "true")]);
        let machine = sample_machine(&plan(&VerifyArgs::default()), &ci, never);
        assert_eq!(machine, Some(Machine::CI));
        // `--ci` budgets do not check the total, so the load is not needed.
        let ci_flags = plan(&VerifyArgs {
            ci: true,
            ..VerifyArgs::default()
        });
        assert_eq!(
            sample_machine(&ci_flags, &no_ci, never),
            Some(Machine::LOCAL)
        );
        // A plan without test-budget samples nothing.
        let release = plan_with(
            &VerifyArgs {
                release: true,
                ..VerifyArgs::default()
            },
            true,
        );
        assert_eq!(sample_machine(&release, &no_ci, never), None);
    }

    #[test]
    fn verify_records_its_start_time_sample() {
        assert_eq!(
            describe_machine(&sampled(950)),
            "verify: load at start, before any build: load 9.50 on 8 physical cores; test-budget \
             will report the total NOT MEASURABLE"
        );
        assert!(describe_machine(&sampled(310)).ends_with("test-budget will judge the total"));
        assert!(describe_machine(&Machine::CI).contains("CI is set"));
        assert!(describe_machine(&Machine::LOCAL).contains("does not check the total"));
        let unknown = Machine {
            ci: false,
            load: LoadReading::Unknown("no reader for `plan9`".to_owned()),
        };
        assert!(describe_machine(&unknown).contains("unknown (no reader for `plan9`)"));
    }

    /// Records every command; answers a `budget-recheck` nextest run by writing `report` as that
    /// profile's JUnit file, the way nextest would.
    #[derive(Debug)]
    struct RecheckExec {
        root: PathBuf,
        report: String,
        seen: Vec<String>,
    }

    impl Exec for RecheckExec {
        fn status(&mut self, cmd: &Cmd) -> Result<exec::Status, exec::SpawnError> {
            self.seen.push(cmd.display());
            if cmd.args.iter().any(|arg| arg == recheck::PROFILE) {
                let path = self.root.join(recheck::JUNIT);
                std::fs::create_dir_all(path.parent().unwrap()).unwrap();
                std::fs::write(path, &self.report).unwrap();
            }
            Ok(exec::Status::code(0))
        }

        fn output(&mut self, cmd: &Cmd) -> Result<exec::Output, exec::SpawnError> {
            self.seen.push(cmd.display());
            Ok(exec::Output {
                status: exec::Status::code(0),
                stdout: String::new(),
                stderr: String::new(),
            })
        }
    }

    /// A scratch workspace whose fast tier wrote this JUnit report.
    fn workspace_with_report(name: &str, xml: &str) -> PathBuf {
        let root = exec::scratch_dir(name);
        let path = root.join(crate::test_budget::DEFAULT_JUNIT);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, xml).unwrap();
        root
    }

    fn runner(root: &Path, env: EnvView, report: &str) -> SystemRunner<RecheckExec> {
        let exec = RecheckExec {
            root: root.to_path_buf(),
            report: report.to_owned(),
            seen: Vec::new(),
        };
        SystemRunner::with_exec(root.to_path_buf(), env, exec)
    }

    #[test]
    fn test_budget_judges_the_total_on_the_load_sampled_at_start() {
        // No candidate, a 12 s total: only the start-time load decides.
        let root = workspace_with_report(
            "verify-budget-load",
            r#"<testsuites time="12.0"><testcase name="ok" classname="xtask" time="0.010"/></testsuites>"#,
        );
        let budget = Action::TestBudget(TestBudgetArgs::default());
        let env = || EnvView::isolated([("HOME", "/nowhere")]);
        let mut busy = runner(&root, env(), "").with_machine(Some(sampled(950)));
        assert!(busy.run(&budget).is_ok(), "NOT MEASURABLE is a warning");
        assert!(busy.exec().seen.is_empty(), "the load is not read again");
        let mut quiet = runner(&root, env(), "").with_machine(Some(sampled(310)));
        let err = quiet.run(&budget).unwrap_err();
        assert!(err.to_string().contains("over budget"), "{err:#}");
        assert!(quiet.exec().seen.is_empty());
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn test_budget_rechecks_through_the_runner_executor_and_env() {
        let root = workspace_with_report(
            "verify-budget-recheck",
            r#"<testsuites time="0.5"><testsuite name="xtask">
               <testcase name="ok" classname="xtask" time="0.010"/>
               <testcase name="m::slow" classname="xtask" time="0.300"/>
               </testsuite></testsuites>"#,
        );
        let budget = Action::TestBudget(TestBudgetArgs::default());
        let fast_alone = r#"<testsuites time="0.1"><testcase name="m::slow" classname="xtask" time="0.040"/></testsuites>"#;
        let mut local = runner(&root, EnvView::isolated([("HOME", "/nowhere")]), fast_alone)
            .with_machine(Some(sampled(310)));
        assert!(local.run(&budget).is_ok());
        assert_eq!(
            local.exec().seen,
            [
                "cargo nextest run --workspace --lib --locked --profile budget-recheck \
              --no-tests=fail -E 'binary_id(=xtask) & (test(=m::slow))'"
            ]
        );
        // The runner's env says CI: sampled at the step, CI's raw rule applies and nothing runs.
        let mut ci = runner(&root, EnvView::isolated([("CI", "true")]), fast_alone);
        let err = ci.run(&budget).unwrap_err();
        assert!(err.to_string().contains("over budget"), "{err:#}");
        assert!(
            ci.exec().seen.is_empty(),
            "no recheck and no load reading under CI"
        );
        std::fs::remove_dir_all(root).unwrap();
    }
}
