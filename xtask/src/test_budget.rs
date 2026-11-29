//! `cargo xtask test-budget [--max-ms <n>] [--total-s <n>]`: the fast tier's time budget
//! (spec 11 §5.1, §5.2, decision 52).
//!
//! The fast tier (`cargo nextest run --workspace --lib`, nextest profile `default`) must stay quick
//! enough to run after every change: at most 100 ms per test and at most 5 s for the whole run, warm,
//! on the dev machine. nextest's own `slow-timeout` is only a hang guard, so this subcommand enforces
//! the budget from the JUnit report the `default` profile writes to
//! `target/nextest/default/junit.xml`.
//!
//! nextest runs every test in its own process, so a JUnit time is process start-up plus the test,
//! and machine load inflates both: under heavy unrelated load trivial tests measure several hundred
//! milliseconds although they take well under 100 ms alone. Locally the checks therefore are:
//!
//! - **per test, flag then confirm**: every test that passed in the parallel run above
//!   `--max-ms` (default 100) is a candidate (failed and skipped tests never are); test-budget
//!   re-runs all candidates one at a time in the nextest profile `budget-recheck` (see
//!   [`recheck`]), re-runs the ones still above `--max-ms` once more, and fails only those whose
//!   faster isolated run is above `--max-ms` (load only adds time, so the minimum is the better
//!   estimate of a test's own cost). The output lists each candidate's parallel and isolated times;
//! - **total**: the run's wall-clock total (the `time` of `<testsuites>`) above `--total-s`
//!   (default 5) fails, and `--total-s 0` turns the check off. When the machine was already busy
//!   (the 1-minute load average above half the number of physical cores, see [`load`]), the total
//!   is reported `NOT MEASURABLE (load X on N physical cores)` as a warning and not judged.
//!   The load is sampled when test-budget starts; under `cargo xtask verify` it is sampled when
//!   verify starts, before fmt, clippy or the fast tier build anything, so the exemption judges
//!   outside load rather than verify's own builds ([`run_with`]). A load that cannot be read leaves
//!   the total judged.
//!
//! With `CI` set (GitHub Actions sets `CI=true`) test-budget is the rule CI always had: raw
//! per-test times, no recheck, the total judged whatever the load, and no load reading. CI passes
//! `--max-ms 300 --total-s 0` to absorb shared-runner noise. A test over budget moves to a module
//! named `slow` (so the `slow` profile runs it instead) or gets faster; there is no allowlist.
//!
//! Run it right after the fast tier:
//!
//! ```sh
//! cargo nextest run --workspace --lib --locked
//! cargo xtask test-budget
//! ```

use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::Context as _;
use clap::Args;

use crate::output;
use crate::verify::exec::{EnvView, Exec, SystemExec, workspace_root};

pub mod junit;
pub mod load;
pub mod recheck;

use recheck::{Candidate, ReportFile};

/// Where the `default` nextest profile writes its JUnit report, relative to the workspace root
/// (`[store] dir` plus `[profile.default.junit] path` in `.config/nextest.toml`).
pub const DEFAULT_JUNIT: &str = "target/nextest/default/junit.xml";

/// Arguments of `cargo xtask test-budget`.
#[derive(Debug, Clone, PartialEq, Eq, Args)]
pub struct TestBudgetArgs {
    /// Per-test budget in milliseconds; locally a test over it in the parallel run is re-run alone
    /// and fails only if still over (CI passes 300 and judges raw times).
    #[arg(long, default_value_t = 100, value_name = "MS")]
    pub max_ms: u64,
    /// Total budget in seconds, measured warm; 0 means not checked (CI passes 0). Not judged while
    /// the 1-minute load average is above half the physical cores, unless `CI` is set.
    #[arg(long, default_value_t = 5, value_name = "S")]
    pub total_s: u64,
}

impl Default for TestBudgetArgs {
    fn default() -> Self {
        Self {
            max_ms: 100,
            total_s: 5,
        }
    }
}

/// The machine load as far as test-budget needs it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LoadReading {
    /// Not read: under `CI`, or with the total check off.
    NotRead,
    /// Read at measurement time.
    Known(load::Load),
    /// Reading failed (the reason); the total is judged as if the machine were idle.
    Unknown(String),
}

/// Where the report was measured.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Machine {
    /// `CI` is set: raw per-test times, no recheck, and load never exempts the total.
    pub ci: bool,
    /// The load when test-budget ran.
    pub load: LoadReading,
}

impl Machine {
    /// A developer machine whose load was not read: recheck on, total judged.
    pub const LOCAL: Self = Self {
        ci: false,
        load: LoadReading::NotRead,
    };

    /// CI: raw times, no recheck, no load reading.
    pub const CI: Self = Self {
        ci: true,
        load: LoadReading::NotRead,
    };

    /// Reads `CI` from `env` and, when the load can matter (not CI, total check on), the load
    /// through `read_load`.
    pub fn probe(
        env: &EnvView,
        args: &TestBudgetArgs,
        read_load: impl FnOnce() -> anyhow::Result<load::Load>,
    ) -> Self {
        let ci = load::is_ci(env.get("CI").as_deref());
        let load = if ci || args.total_s == 0 {
            LoadReading::NotRead
        } else {
            match read_load() {
                Ok(load) => LoadReading::Known(load),
                Err(err) => LoadReading::Unknown(format!("{err:#}")),
            }
        };
        Self { ci, load }
    }

    /// `CI` from `env` and, when it can matter, the load right now, read through `exec`.
    pub fn sample(env: &EnvView, args: &TestBudgetArgs, exec: &mut dyn Exec) -> Self {
        Self::probe(env, args, || read_load(exec))
    }

    /// The load when it exempts the total check: busy (above half the cores), and not CI.
    pub fn exempting_load(&self) -> Option<load::Load> {
        match &self.load {
            LoadReading::Known(load) if !self.ci && load.busy() => Some(*load),
            _ => None,
        }
    }
}

/// The outcome of the total check.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TotalCheck {
    /// `--total-s 0`.
    Off,
    /// The report has no total; fails.
    Missing,
    /// Within budget.
    Pass,
    /// Above budget; fails.
    Fail,
    /// The machine was busy, so the wall-clock total says nothing; a warning, not a failure.
    NotMeasurable(load::Load),
}

/// One recheck round as the verdict reports it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RoundSummary {
    /// How many candidates the round re-ran.
    pub selected: usize,
    /// nextest wall time of the round's invocations together.
    pub wall: Duration,
    /// How many nextest invocations ran.
    pub runs: usize,
    /// Candidates still confirmed after the round.
    pub still_over: usize,
}

/// The result of checking one report against the budgets.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Verdict {
    /// Number of test cases in the report.
    pub tests: usize,
    /// `CI` set: candidates fail on their parallel time; there is no recheck.
    pub ci: bool,
    /// The slowest test of the parallel run, if any test recorded a time.
    pub slowest: Option<(String, Duration)>,
    /// Tests above `--max-ms` in the parallel run, slowest first, with their isolated times.
    pub candidates: Vec<Candidate>,
    /// The recheck rounds that ran (none under CI or without candidates).
    pub rounds: Vec<RoundSummary>,
    /// The per-test budget.
    pub max: Duration,
    /// The run's total time, if recorded.
    pub total: Option<Duration>,
    /// The total check.
    pub total_check: TotalCheck,
    /// The load reading the total check used.
    pub load: LoadReading,
}

impl Verdict {
    /// The candidates that fail: all of them under CI, else those the recheck confirmed.
    pub fn over(&self) -> Vec<&Candidate> {
        self.candidates
            .iter()
            .filter(|c| self.ci || c.confirmed(self.max))
            .collect()
    }

    /// True when no budget was exceeded. A `NOT MEASURABLE` total does not fail.
    pub fn passed(&self) -> bool {
        self.over().is_empty()
            && !matches!(self.total_check, TotalCheck::Missing | TotalCheck::Fail)
    }
}

/// Checks a parsed report against the budgets, with the results of the recheck rounds that ran
/// (round 1 re-ran every candidate, round 2 the ones round 1 confirmed). Pure; [`run_on`] reads
/// the files and runs the rounds. Locally, a candidate with no isolated time counts as confirmed.
pub fn check(
    report: &junit::Report,
    args: &TestBudgetArgs,
    machine: &Machine,
    rounds: &[recheck::Recheck],
) -> Verdict {
    let max = Duration::from_millis(args.max_ms);
    let mut candidates = recheck::candidates(report, max);
    let rounds = if machine.ci { &[][..] } else { rounds };
    let mut summaries = Vec::new();
    for (round, result) in rounds.iter().enumerate() {
        let selected = recheck::round_selection(&candidates, round, max).len();
        recheck::record_round(&mut candidates, round, max, &result.report);
        summaries.push(RoundSummary {
            selected,
            wall: result.wall,
            runs: result.runs,
            still_over: candidates.iter().filter(|c| c.confirmed(max)).count(),
        });
    }
    let slowest = report
        .cases
        .iter()
        .filter_map(|case| case.time.map(|t| (case.full_name(), t)))
        .min_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    let total_check = if args.total_s == 0 {
        TotalCheck::Off
    } else {
        match (report.total, machine.exempting_load()) {
            (None, _) => TotalCheck::Missing,
            (Some(_), Some(load)) => TotalCheck::NotMeasurable(load),
            (Some(total), None) if total > Duration::from_secs(args.total_s) => TotalCheck::Fail,
            (Some(_), None) => TotalCheck::Pass,
        }
    };
    Verdict {
        tests: report.cases.len(),
        ci: machine.ci,
        slowest,
        candidates,
        rounds: summaries,
        max,
        total: report.total,
        total_check,
        load: machine.load.clone(),
    }
}

fn seconds(duration: Duration) -> String {
    format!("{:.3} s", duration.as_secs_f64())
}

fn plural(count: usize, one: &str, many: &str) -> String {
    format!("{count} {}", if count == 1 { one } else { many })
}

/// `420 ms in parallel, 138 ms then 89 ms alone`: the parallel time and each isolated run.
fn all_times(candidate: &Candidate) -> String {
    let parallel = candidate.parallel.as_millis();
    if candidate.best_alone().is_none() {
        return format!("{parallel} ms in parallel, not in the recheck report");
    }
    let alone: Vec<String> = candidate
        .alone
        .iter()
        .map(|t| t.map_or_else(|| "missing".to_owned(), |t| format!("{} ms", t.as_millis())))
        .collect();
    format!("{parallel} ms in parallel, {} alone", alone.join(" then "))
}

/// The recheck lines of a local verdict.
fn render_recheck(verdict: &Verdict, max_ms: u64, lines: &mut Vec<String>) {
    if verdict.candidates.is_empty() {
        lines.push(format!(
            "  recheck: not needed, no test above {max_ms} ms in the parallel run"
        ));
        return;
    }
    if verdict.rounds.is_empty() {
        lines.push(format!(
            "  recheck: did not run; {} count as confirmed",
            plural(verdict.candidates.len(), "candidate", "candidates")
        ));
    }
    for (round, summary) in verdict.rounds.iter().enumerate() {
        let what = if round == 0 {
            format!(
                "{} above {max_ms} ms in the parallel run, re-run one at a time",
                plural(summary.selected, "candidate", "candidates")
            )
        } else {
            format!("those {} re-run once more", summary.selected)
        };
        lines.push(format!(
            "  recheck {}: {what} in {} ({}); {} still above {max_ms} ms",
            round + 1,
            seconds(summary.wall),
            plural(summary.runs, "nextest run", "nextest runs"),
            summary.still_over
        ));
    }
    if !verdict.rounds.is_empty() {
        let wall: Duration = verdict.rounds.iter().map(|r| r.wall).sum();
        lines.push(format!(
            "  recheck: {}, {} confirmed (the faster isolated run above {max_ms} ms); {} in {}",
            plural(verdict.candidates.len(), "candidate", "candidates"),
            verdict.over().len(),
            seconds(wall),
            plural(verdict.rounds.len(), "round", "rounds")
        ));
    }
    for candidate in verdict
        .candidates
        .iter()
        .filter(|c| !c.confirmed(verdict.max))
    {
        lines.push(format!(
            "  within budget alone: {}  {}",
            all_times(candidate),
            candidate.full_name()
        ));
    }
    let mut confirmed = verdict.over();
    // Slowest best isolated time first; candidates never re-measured last.
    confirmed.sort_by_key(|c| std::cmp::Reverse(c.best_alone()));
    for candidate in confirmed {
        lines.push(format!(
            "  OVER BUDGET: {}  {}  (budget {max_ms} ms)",
            all_times(candidate),
            candidate.full_name()
        ));
    }
}

/// Renders the verdict as the lines [`run_on`] prints.
pub fn render(verdict: &Verdict, args: &TestBudgetArgs, source: &Path) -> Vec<String> {
    let mut lines = Vec::new();
    let total = verdict.total.map_or_else(|| "unknown".to_owned(), seconds);
    let total_budget = if args.total_s == 0 {
        "not checked".to_owned()
    } else {
        format!("budget {} s", args.total_s)
    };
    let mode = if verdict.ci {
        "raw (CI, no recheck)"
    } else {
        "confirmed one test at a time"
    };
    lines.push(format!(
        "test-budget: {} tests in {}; total {total} ({total_budget}); per-test budget {} ms {mode}",
        verdict.tests,
        source.display(),
        args.max_ms
    ));
    if let Some((name, time)) = &verdict.slowest {
        lines.push(format!("  slowest: {} ms  {name}", time.as_millis()));
    }
    if verdict.ci {
        for candidate in verdict.over() {
            lines.push(format!(
                "  OVER BUDGET: {}  {}  (budget {} ms)",
                seconds(candidate.parallel),
                candidate.full_name(),
                args.max_ms
            ));
        }
    } else {
        render_recheck(verdict, args.max_ms, &mut lines);
    }
    let load_note = match (&verdict.load, verdict.ci) {
        (_, true) => " (CI: load not considered)".to_owned(),
        (LoadReading::Known(load), false) => format!(" ({load})"),
        (LoadReading::Unknown(reason), false) => format!(" (load unknown: {reason})"),
        (LoadReading::NotRead, false) => String::new(),
    };
    match &verdict.total_check {
        TotalCheck::Off => {}
        TotalCheck::Missing => lines.push(
            "  total: FAIL, the report has no total time (`time` on <testsuites>)".to_owned(),
        ),
        TotalCheck::Pass => lines.push(format!("  total: PASS{load_note}")),
        TotalCheck::Fail => lines.push(format!(
            "  OVER BUDGET: the whole run took {total}, budget {} s{load_note}",
            args.total_s
        )),
        TotalCheck::NotMeasurable(load) => lines.push(format!(
            "  WARNING: total NOT MEASURABLE ({load}): the run took {total} against a budget of \
             {} s, but the 1-minute load average was above half the physical cores, so the total \
             measures the cores that were left, not the tests; re-run on a quieter machine to \
             check the total",
            args.total_s
        )),
    }
    lines
}

/// Reads the machine load now: the 1-minute average and the physical core count of this OS,
/// through `exec` (macOS `sysctl`) and the file system (Linux `/proc`).
///
/// # Errors
///
/// When the logical CPUs cannot be counted or the load average cannot be read.
pub fn read_load(exec: &mut dyn Exec) -> anyhow::Result<load::Load> {
    let logical = std::thread::available_parallelism()
        .context("counting logical CPUs")?
        .get();
    load::read(
        std::env::consts::OS,
        exec,
        &|path: &Path| std::fs::read_to_string(path),
        logical,
    )
}

/// `cargo xtask test-budget` on its own: reads `CI` and the load at its start, then checks
/// `target/nextest/default/junit.xml`, re-running candidates through nextest.
///
/// # Errors
///
/// When a report is missing or unreadable, the recheck fails, or a budget is exceeded.
pub fn run(args: TestBudgetArgs) -> anyhow::Result<()> {
    let mut exec = SystemExec::new();
    let machine = Machine::sample(&EnvView::process(), &args, &mut exec);
    run_with(&mut exec, &machine, &workspace_root(), &args)
}

/// The check on the reports under the workspace at `root`, judged on `machine` (sampled by the
/// caller; `cargo xtask verify` samples it when it starts, before it builds anything), re-running
/// candidates through `exec`.
///
/// # Errors
///
/// As [`run`].
pub fn run_with(
    exec: &mut dyn Exec,
    machine: &Machine,
    root: &Path,
    args: &TestBudgetArgs,
) -> anyhow::Result<()> {
    let mut report_file = recheck::FsReport(root.join(recheck::JUNIT));
    run_on(
        &root.join(DEFAULT_JUNIT),
        args,
        machine,
        exec,
        &mut report_file,
    )
}

/// [`run`] on an explicit report path, machine, executor and recheck report.
///
/// # Errors
///
/// As [`run`].
pub fn run_on(
    path: &Path,
    args: &TestBudgetArgs,
    machine: &Machine,
    exec: &mut dyn Exec,
    recheck_file: &mut dyn ReportFile,
) -> anyhow::Result<()> {
    let report = read_report(path)?;
    let max = Duration::from_millis(args.max_ms);
    let mut rounds = Vec::new();
    if !machine.ci {
        let mut candidates = recheck::candidates(&report, max);
        for round in 0..recheck::ROUNDS {
            let selected = recheck::round_selection(&candidates, round, max);
            if selected.is_empty() {
                break;
            }
            output::notice(&if round == 0 {
                format!(
                    "test-budget: {} above {} ms in the parallel run; re-running them one at a \
                     time (nextest profile `{}`)",
                    plural(selected.len(), "test", "tests"),
                    args.max_ms,
                    recheck::PROFILE
                )
            } else {
                format!(
                    "test-budget: {} still above {} ms alone; re-running once more, the faster \
                     isolated run counts",
                    plural(selected.len(), "test", "tests"),
                    args.max_ms
                )
            });
            let plan = recheck::plan(selected.iter().map(|&index| &candidates[index]));
            let result = recheck::run(exec, recheck_file, &plan)?;
            recheck::record_round(&mut candidates, round, max, &result.report);
            rounds.push(result);
        }
    }
    let verdict = check(&report, args, machine, &rounds);
    for line in render(&verdict, args, &display_path(path)) {
        output::notice(&line);
    }
    if verdict.passed() {
        Ok(())
    } else {
        anyhow::bail!(
            "test-budget: the fast tier is over budget. Move the test into a module named `slow` \
             (the `slow` nextest profile runs it) or make it faster; there is no allowlist (spec 11 §5.2)"
        )
    }
}

/// Reads and parses one report.
///
/// # Errors
///
/// When the report is missing, unreadable or malformed.
fn read_report(path: &Path) -> anyhow::Result<junit::Report> {
    let xml = std::fs::read_to_string(path).with_context(|| {
        format!(
            "no readable JUnit report at {}; run the fast tier first: \
             `cargo nextest run --workspace --lib --locked` (its `default` profile writes the report)",
            path.display()
        )
    })?;
    junit::parse(&xml).with_context(|| format!("parsing JUnit report {}", path.display()))
}

/// The path relative to the workspace root when it lies inside it, for shorter messages.
fn display_path(path: &Path) -> PathBuf {
    path.strip_prefix(workspace_root())
        .map_or_else(|_| path.to_path_buf(), Path::to_path_buf)
}

#[cfg(test)]
mod tests {
    use std::collections::VecDeque;
    use std::io;

    use super::load::{Cores, Load, LoadAverage};
    use super::*;
    use crate::verify::exec::fake::FakeExec;

    fn case(name: &str, ms: u64) -> junit::TestCase {
        junit::TestCase {
            binary: "xtask".to_owned(),
            name: name.to_owned(),
            time: Some(Duration::from_millis(ms)),
            outcome: junit::Outcome::Passed,
        }
    }

    /// A report whose cases all belong to the binary `xtask`.
    fn report(times_ms: &[(&str, u64)], total_ms: Option<u64>) -> junit::Report {
        junit::Report {
            total: total_ms.map(Duration::from_millis),
            cases: times_ms.iter().map(|(n, ms)| case(n, *ms)).collect(),
        }
    }

    /// One recheck round with these isolated times.
    fn rechecked(times_ms: &[(&str, u64)], wall_ms: u64) -> recheck::Recheck {
        recheck::Recheck {
            report: report(times_ms, Some(wall_ms)),
            wall: Duration::from_millis(wall_ms),
            runs: 1,
        }
    }

    /// A nextest JUnit report for the binary `xtask`, as XML.
    fn junit_xml(total_s: &str, times_s: &[(&str, &str)]) -> String {
        let cases: String = times_s
            .iter()
            .map(|(name, time)| {
                format!(r#"<testcase name="{name}" classname="xtask" time="{time}"/>"#)
            })
            .collect();
        format!(
            r#"<testsuites time="{total_s}"><testsuite name="xtask">{cases}</testsuite></testsuites>"#
        )
    }

    fn args(max_ms: u64, total_s: u64) -> TestBudgetArgs {
        TestBudgetArgs { max_ms, total_s }
    }

    fn load_of(hundredths: u32, cores: usize) -> Load {
        Load {
            one_minute: LoadAverage(hundredths),
            cores: Cores {
                count: cores,
                physical: true,
            },
        }
    }

    fn loaded(hundredths: u32, cores: usize, ci: bool) -> Machine {
        Machine {
            ci,
            load: LoadReading::Known(load_of(hundredths, cores)),
        }
    }

    fn over_names(verdict: &Verdict) -> Vec<String> {
        verdict.over().iter().map(|c| c.full_name()).collect()
    }

    /// Recheck reports handed out in order.
    #[derive(Default)]
    struct FakeReports(VecDeque<String>);

    impl FakeReports {
        fn of(reports: &[String]) -> Self {
            Self(reports.iter().cloned().collect())
        }
    }

    impl ReportFile for FakeReports {
        fn remove(&mut self) -> io::Result<()> {
            Ok(())
        }

        fn read(&mut self) -> io::Result<String> {
            self.0
                .pop_front()
                .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "no report"))
        }
    }

    #[test]
    fn defaults_match_spec_11() {
        let args = TestBudgetArgs::default();
        assert_eq!((args.max_ms, args.total_s), (100, 5));
    }

    #[test]
    fn a_candidate_fails_only_when_both_isolated_runs_are_over_budget() {
        let parallel = report(
            &[("a", 420), ("b", 400), ("c", 380), ("d", 100), ("e", 30)],
            Some(4_000),
        );
        assert_eq!(
            recheck::candidates(&parallel, Duration::from_millis(100)).len(),
            3,
            "d at exactly 100 ms is no candidate"
        );
        // Round 1: a is fast alone; b and c are not. Round 2 re-runs b and c only.
        let round_1 = rechecked(&[("a", 48), ("b", 138), ("c", 310)], 300);
        let verdict = check(
            &parallel,
            &args(100, 5),
            &Machine::LOCAL,
            &[round_1.clone(), rechecked(&[("b", 89), ("c", 305)], 200)],
        );
        assert_eq!(over_names(&verdict), ["xtask c"], "min(310, 305) > 100");
        assert!(!verdict.passed());
        let times: Vec<Vec<Option<Duration>>> =
            verdict.candidates.iter().map(|c| c.alone.clone()).collect();
        let ms = |t: u64| Some(Duration::from_millis(t));
        assert_eq!(
            times,
            [vec![ms(48)], vec![ms(138), ms(89)], vec![ms(310), ms(305)]]
        );
        // The faster run decides, whichever round it came from; exactly 100 ms passes.
        let verdict = check(
            &parallel,
            &args(100, 5),
            &Machine::LOCAL,
            &[round_1.clone(), rechecked(&[("b", 120), ("c", 100)], 200)],
        );
        assert_eq!(over_names(&verdict), ["xtask b"]);
        // After round 1 alone, both b and c are still confirmed.
        let verdict = check(&parallel, &args(100, 5), &Machine::LOCAL, &[round_1]);
        assert_eq!(over_names(&verdict), ["xtask b", "xtask c"]);
        assert_eq!(verdict.rounds[0].still_over, 2);
    }

    #[test]
    fn round_summaries_count_selected_and_still_over() {
        let parallel = report(&[("a", 420), ("b", 400), ("c", 380)], Some(1_000));
        let verdict = check(
            &parallel,
            &args(100, 5),
            &Machine::LOCAL,
            &[
                rechecked(&[("a", 48), ("b", 138), ("c", 310)], 300),
                rechecked(&[("b", 89), ("c", 305)], 200),
            ],
        );
        assert_eq!(
            verdict.rounds,
            [
                RoundSummary {
                    selected: 3,
                    wall: Duration::from_millis(300),
                    runs: 1,
                    still_over: 2
                },
                RoundSummary {
                    selected: 2,
                    wall: Duration::from_millis(200),
                    runs: 1,
                    still_over: 1
                },
            ]
        );
    }

    #[test]
    fn without_a_recheck_every_local_candidate_counts_as_confirmed() {
        let verdict = check(
            &report(&[("a", 101)], Some(500)),
            &args(100, 5),
            &Machine::LOCAL,
            &[],
        );
        assert_eq!(over_names(&verdict), ["xtask a"]);
        assert!(verdict.rounds.is_empty());
    }

    #[test]
    fn ci_judges_raw_times_and_ignores_any_recheck() {
        let parallel = report(&[("a", 350), ("b", 250), ("c", 5)], Some(60_000));
        let verdict = check(
            &parallel,
            &args(300, 0),
            &Machine::CI,
            &[rechecked(&[("a", 10)], 100)],
        );
        assert_eq!(over_names(&verdict), ["xtask a"]);
        assert!(verdict.rounds.is_empty());
        assert!(verdict.candidates[0].alone.is_empty());
        assert!(
            check(
                &report(&[("a", 300)], None),
                &args(300, 0),
                &Machine::CI,
                &[]
            )
            .passed()
        );
    }

    #[test]
    fn total_above_budget_fails_and_zero_skips_the_check() {
        let slow_run = report(&[("a", 10)], Some(5_001));
        let verdict = check(&slow_run, &args(100, 5), &Machine::LOCAL, &[]);
        assert_eq!(verdict.total_check, TotalCheck::Fail);
        assert!(!verdict.passed());
        let off = check(&slow_run, &args(100, 0), &Machine::LOCAL, &[]);
        assert_eq!(off.total_check, TotalCheck::Off);
        assert!(off.passed());
        let at_budget = check(
            &report(&[("a", 10)], Some(5_000)),
            &args(100, 5),
            &Machine::LOCAL,
            &[],
        );
        assert_eq!(at_budget.total_check, TotalCheck::Pass);
    }

    #[test]
    fn a_busy_machine_makes_the_total_not_measurable() {
        let slow_run = report(&[("a", 10), ("b", 20)], Some(9_000));
        let machine = loaded(1_011, 8, false);
        let verdict = check(&slow_run, &args(100, 5), &machine, &[]);
        assert_eq!(
            verdict.total_check,
            TotalCheck::NotMeasurable(load_of(1_011, 8))
        );
        // Just above half the cores is enough: 4.01 on 8.
        let just_above = check(&slow_run, &args(100, 5), &loaded(401, 8, false), &[]);
        assert_eq!(
            just_above.total_check,
            TotalCheck::NotMeasurable(load_of(401, 8))
        );
        assert!(just_above.passed());
        assert!(verdict.passed(), "a NOT MEASURABLE total is a warning");
        let quick = check(
            &report(&[("a", 10)], Some(1_000)),
            &args(100, 5),
            &machine,
            &[],
        );
        assert_eq!(
            quick.total_check,
            TotalCheck::NotMeasurable(load_of(1_011, 8))
        );
        // The per-test check still applies.
        let per_test = check(
            &report(&[("a", 10), ("b", 200)], Some(9_000)),
            &args(100, 5),
            &machine,
            &[rechecked(&[("b", 180)], 200), rechecked(&[("b", 170)], 200)],
        );
        assert_eq!(over_names(&per_test), ["xtask b"]);
        assert!(!per_test.passed());
    }

    #[test]
    fn load_at_or_below_half_the_cores_keeps_the_total_judged() {
        let slow_run = report(&[("a", 10)], Some(9_000));
        // Exactly half the cores (4.00 on 8, 3.50 on 7) is judged.
        for machine in [
            loaded(400, 8, false),
            loaded(300, 8, false),
            loaded(350, 7, false),
        ] {
            let verdict = check(&slow_run, &args(100, 5), &machine, &[]);
            assert_eq!(verdict.total_check, TotalCheck::Fail, "{machine:?}");
        }
        let unknown = Machine {
            ci: false,
            load: LoadReading::Unknown("no reader".to_owned()),
        };
        assert_eq!(
            check(&slow_run, &args(100, 5), &unknown, &[]).total_check,
            TotalCheck::Fail
        );
    }

    #[test]
    fn ci_never_exempts_the_total() {
        let slow_run = report(&[("a", 10)], Some(9_000));
        let verdict = check(&slow_run, &args(100, 5), &loaded(25_000, 8, true), &[]);
        assert_eq!(verdict.total_check, TotalCheck::Fail);
        assert!(!verdict.passed());
    }

    #[test]
    fn missing_total_fails_only_when_checked_whatever_the_load() {
        let no_total = report(&[("a", 10)], None);
        assert_eq!(
            check(&no_total, &args(100, 5), &Machine::LOCAL, &[]).total_check,
            TotalCheck::Missing
        );
        assert!(!check(&no_total, &args(100, 5), &loaded(5_000, 8, false), &[]).passed());
        assert!(check(&no_total, &args(100, 0), &Machine::LOCAL, &[]).passed());
    }

    #[test]
    fn probe_reads_ci_and_reads_the_load_only_when_it_can_matter() {
        let budget = TestBudgetArgs::default();
        let some_load = || Ok(load_of(2_000, 8));
        let local = Machine::probe(
            &EnvView::isolated([("HOME", "/nowhere")]),
            &budget,
            some_load,
        );
        assert!(!local.ci);
        assert_eq!(local.load, LoadReading::Known(load_of(2_000, 8)));
        assert!(local.exempting_load().is_some());

        let never = || -> anyhow::Result<Load> { panic!("the load must not be read") };
        let ci = Machine::probe(&EnvView::isolated([("CI", "true")]), &budget, never);
        assert_eq!(ci, Machine::CI);
        assert!(loaded(2_000, 8, true).exempting_load().is_none());
        let off = Machine::probe(&EnvView::isolated([("CI", "false")]), &args(100, 0), never);
        assert_eq!(off, Machine::LOCAL);

        let failed = Machine::probe(&EnvView::isolated([("CI", "")]), &budget, || {
            anyhow::bail!("no reader for `plan9`")
        });
        assert_eq!(
            failed.load,
            LoadReading::Unknown("no reader for `plan9`".to_owned())
        );
    }

    #[test]
    fn render_lists_each_candidate_with_all_its_times() {
        let parallel = report(
            &[("a", 420), ("b", 400), ("c", 380), ("d", 250), ("e", 30)],
            Some(1_000),
        );
        let verdict = check(
            &parallel,
            &args(100, 5),
            &loaded(300, 8, false),
            &[
                rechecked(&[("a", 48), ("b", 138), ("c", 310)], 1_250),
                rechecked(&[("b", 89), ("c", 305)], 400),
            ],
        );
        let lines = render(&verdict, &args(100, 5), Path::new("junit.xml"));
        assert_eq!(
            lines,
            [
                "test-budget: 5 tests in junit.xml; total 1.000 s (budget 5 s); per-test budget \
                 100 ms confirmed one test at a time",
                "  slowest: 420 ms  xtask a",
                "  recheck 1: 4 candidates above 100 ms in the parallel run, re-run one at a time \
                 in 1.250 s (1 nextest run); 3 still above 100 ms",
                "  recheck 2: those 3 re-run once more in 0.400 s (1 nextest run); 2 still above \
                 100 ms",
                "  recheck: 4 candidates, 2 confirmed (the faster isolated run above 100 ms); \
                 1.650 s in 2 rounds",
                "  within budget alone: 420 ms in parallel, 48 ms alone  xtask a",
                "  within budget alone: 400 ms in parallel, 138 ms then 89 ms alone  xtask b",
                "  OVER BUDGET: 380 ms in parallel, 310 ms then 305 ms alone  xtask c  (budget 100 ms)",
                "  OVER BUDGET: 250 ms in parallel, not in the recheck report  xtask d  (budget 100 ms)",
                "  total: PASS (load 3.00 on 8 physical cores)",
            ]
        );
    }

    #[test]
    fn render_without_candidates_or_recheck() {
        let quiet = check(
            &report(&[("a", 30)], Some(1_000)),
            &args(100, 5),
            &Machine::LOCAL,
            &[],
        );
        let lines = render(&quiet, &args(100, 5), Path::new("j.xml"));
        assert_eq!(
            lines[2],
            "  recheck: not needed, no test above 100 ms in the parallel run"
        );
        assert_eq!(lines[3], "  total: PASS");
        let unrun = check(
            &report(&[("a", 300)], Some(1_000)),
            &args(100, 5),
            &Machine::LOCAL,
            &[],
        );
        let lines = render(&unrun, &args(100, 5), Path::new("j.xml"));
        assert_eq!(
            lines[2],
            "  recheck: did not run; 1 candidate count as confirmed"
        );
        let mut two_runs = rechecked(&[("a", 50)], 3_000);
        two_runs.runs = 2;
        let verdict = check(
            &report(&[("a", 300)], Some(1_000)),
            &args(100, 5),
            &Machine::LOCAL,
            &[two_runs],
        );
        let lines = render(&verdict, &args(100, 5), Path::new("j.xml"));
        assert!(
            lines[2].ends_with("in 3.000 s (2 nextest runs); 0 still above 100 ms"),
            "{}",
            lines[2]
        );
        assert!(lines[3].ends_with("1 candidate, 0 confirmed (the faster isolated run above 100 ms); 3.000 s in 1 round"), "{}", lines[3]);
        // A run that lacked the test, then one that measured it.
        let late = check(
            &report(&[("a", 300)], Some(1_000)),
            &args(100, 5),
            &Machine::LOCAL,
            &[rechecked(&[], 10), rechecked(&[("a", 60)], 10)],
        );
        let lines = render(&late, &args(100, 5), Path::new("j.xml"));
        assert!(
            lines.contains(
                &"  within budget alone: 300 ms in parallel, missing then 60 ms alone  xtask a"
                    .to_owned()
            ),
            "{lines:?}"
        );
    }

    #[test]
    fn render_keeps_ci_output() {
        let verdict = check(
            &report(&[("a", 350), ("b", 5)], Some(1)),
            &args(300, 0),
            &Machine::CI,
            &[],
        );
        let lines = render(&verdict, &args(300, 0), Path::new("j.xml"));
        assert_eq!(
            lines,
            [
                "test-budget: 2 tests in j.xml; total 0.001 s (not checked); per-test budget 300 ms \
                 raw (CI, no recheck)",
                "  slowest: 350 ms  xtask a",
                "  OVER BUDGET: 0.350 s  xtask a  (budget 300 ms)",
            ]
        );
        let judged = check(
            &report(&[("a", 5)], Some(9_000)),
            &args(300, 5),
            &Machine::CI,
            &[],
        );
        let lines = render(&judged, &args(300, 5), Path::new("j.xml"));
        assert_eq!(
            lines.last().unwrap(),
            "  OVER BUDGET: the whole run took 9.000 s, budget 5 s (CI: load not considered)"
        );
    }

    #[test]
    fn render_reports_each_total_outcome() {
        let lines_for = |total_ms: Option<u64>, machine: &Machine| {
            let verdict = check(&report(&[], total_ms), &args(100, 5), machine, &[]);
            render(&verdict, &args(100, 5), Path::new("j.xml"))
        };
        let lines = lines_for(Some(9_000), &loaded(300, 8, false));
        assert_eq!(
            lines.last().unwrap(),
            "  OVER BUDGET: the whole run took 9.000 s, budget 5 s (load 3.00 on 8 physical cores)"
        );
        let lines = lines_for(Some(9_000), &loaded(1_011, 8, false));
        let warning = lines.last().unwrap();
        assert!(
            warning.starts_with(
                "  WARNING: total NOT MEASURABLE (load 10.11 on 8 physical cores): the run took \
                 9.000 s against a budget of 5 s"
            ),
            "{warning}"
        );
        let unknown = Machine {
            ci: false,
            load: LoadReading::Unknown("no reader for `plan9`".to_owned()),
        };
        assert_eq!(
            lines_for(Some(1_000), &unknown).last().unwrap(),
            "  total: PASS (load unknown: no reader for `plan9`)"
        );
        let lines = lines_for(None, &Machine::LOCAL);
        assert!(lines[0].contains("total unknown"));
        assert!(lines.iter().any(|l| l.contains("no total time")));
        let verdict = check(&report(&[], None), &args(100, 0), &Machine::LOCAL, &[]);
        let lines = render(&verdict, &args(100, 0), Path::new("j.xml"));
        assert!(lines[0].contains("not checked"));
        assert_eq!(lines.len(), 2, "{lines:?}");
    }

    #[test]
    fn missing_report_names_the_command_to_run() {
        let err = run_on(
            Path::new("/nonexistent/junit.xml"),
            &TestBudgetArgs::default(),
            &Machine::LOCAL,
            &mut FakeExec::new(),
            &mut FakeReports::default(),
        )
        .unwrap_err();
        assert!(format!("{err:#}").contains("cargo nextest run --workspace --lib --locked"));
    }

    const RECHECK: &str = "cargo nextest run --workspace --lib --locked --profile budget-recheck \
                           --no-tests=fail -E";

    #[test]
    fn run_on_reruns_only_the_confirmed_candidates_a_second_time() {
        let dir = crate::verify::exec::scratch_dir("test-budget-rounds");
        let path = dir.join("junit.xml");
        std::fs::write(
            &path,
            junit_xml(
                "0.5",
                &[
                    ("ok", "0.010"),
                    ("m::noisy", "0.400"),
                    ("m::slow", "0.300"),
                    ("m::fine", "0.200"),
                ],
            ),
        )
        .unwrap();
        let budget = TestBudgetArgs::default();
        let round_1 = junit_xml(
            "0.3",
            &[
                ("m::noisy", "0.138"),
                ("m::slow", "0.310"),
                ("m::fine", "0.040"),
            ],
        );

        // Round 2 measures `noisy` fast: only `slow` stays over budget in both runs.
        let mut exec = FakeExec::new();
        let mut file = FakeReports::of(&[
            round_1.clone(),
            junit_xml("0.2", &[("m::noisy", "0.089"), ("m::slow", "0.305")]),
        ]);
        let err = run_on(&path, &budget, &Machine::LOCAL, &mut exec, &mut file).unwrap_err();
        assert!(err.to_string().contains("over budget"));
        assert_eq!(
            exec.lines(),
            [
                format!(
                    "{RECHECK} 'binary_id(=xtask) & (test(=m::fine) | test(=m::noisy) | \
                     test(=m::slow))'"
                ),
                format!("{RECHECK} 'binary_id(=xtask) & (test(=m::noisy) | test(=m::slow))'"),
            ]
        );

        // Both fast in round 2: passes after two invocations.
        let mut exec = FakeExec::new();
        let mut file = FakeReports::of(&[
            round_1,
            junit_xml("0.2", &[("m::noisy", "0.089"), ("m::slow", "0.095")]),
        ]);
        assert!(run_on(&path, &budget, &Machine::LOCAL, &mut exec, &mut file).is_ok());
        assert_eq!(exec.seen.len(), 2);

        // All fast in round 1: no second invocation.
        let mut exec = FakeExec::new();
        let mut file = FakeReports::of(&[junit_xml(
            "0.3",
            &[
                ("m::noisy", "0.050"),
                ("m::slow", "0.060"),
                ("m::fine", "0.040"),
            ],
        )]);
        assert!(run_on(&path, &budget, &Machine::LOCAL, &mut exec, &mut file).is_ok());
        assert_eq!(exec.seen.len(), 1);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn run_on_errors_ci_and_the_total() {
        let dir = crate::verify::exec::scratch_dir("test-budget");
        let path = dir.join("junit.xml");
        let budget = TestBudgetArgs::default();
        let run = |exec: &mut FakeExec, reports: &[String], machine: &Machine| {
            run_on(&path, &budget, machine, exec, &mut FakeReports::of(reports))
        };
        std::fs::write(
            &path,
            junit_xml("0.5", &[("ok", "0.010"), ("m::slow_here", "0.300")]),
        )
        .unwrap();
        // A failing recheck invocation is an error.
        let mut exec = FakeExec::new();
        exec.reply(100, "", "");
        let fast_alone = junit_xml("0.2", &[("m::slow_here", "0.040")]);
        assert!(
            run(
                &mut exec,
                std::slice::from_ref(&fast_alone),
                &Machine::LOCAL
            )
            .is_err()
        );
        // CI never rechecks: the 300 ms test fails `--max-ms 100` and passes `--max-ms 300`.
        let mut exec = FakeExec::new();
        let err = run(&mut exec, &[], &Machine::CI).unwrap_err();
        assert!(err.to_string().contains("over budget"));
        assert!(exec.seen.is_empty());
        let mut file = FakeReports::default();
        assert!(run_on(&path, &args(300, 0), &Machine::CI, &mut exec, &mut file).is_ok());
        assert!(exec.seen.is_empty());

        // No candidate: no recheck; a busy machine turns an over-budget total into a warning.
        std::fs::write(&path, junit_xml("12.0", &[("ok", "0.010")])).unwrap();
        let mut exec = FakeExec::new();
        assert!(run(&mut exec, &[], &Machine::LOCAL).is_err());
        assert!(run(&mut exec, &[], &loaded(5_000, 8, false)).is_ok());
        assert!(run(&mut exec, &[], &loaded(5_000, 8, true)).is_err());
        assert!(exec.seen.is_empty());
        std::fs::write(&path, "<testcase").unwrap();
        assert!(run(&mut exec, &[], &Machine::LOCAL).is_err());
        std::fs::remove_dir_all(dir).unwrap();
    }
}
