//! `cargo xtask test-budget [--max-ms <n>] [--total-s <n>]`: the fast tier's time budget
//! (spec 11 §5.1, §5.2).
//!
//! The fast tier (`cargo nextest run --workspace --lib`, nextest profile `default`) must stay quick
//! enough to run after every change: at most 100 ms per test and at most 5 s for the whole run, warm,
//! on the dev machine. nextest's own `slow-timeout` is only a hang guard, so this subcommand enforces
//! the budget from the JUnit report the `default` profile writes to
//! `target/nextest/default/junit.xml`:
//!
//! - every test whose recorded time is above `--max-ms` (default 100) fails the check;
//! - the run's wall-clock total (the `time` of `<testsuites>`) above `--total-s` (default 5) fails it;
//!   `--total-s 0` turns the total check off.
//!
//! CI passes `--max-ms 300 --total-s 0` to absorb shared-runner noise. A test over budget moves to a
//! module named `slow` (so the `slow` profile runs it instead) or gets faster; there is no allowlist.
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
use crate::verify::exec::workspace_root;

pub mod junit;

/// Where the `default` nextest profile writes its JUnit report, relative to the workspace root
/// (`[store] dir` plus `[profile.default.junit] path` in `.config/nextest.toml`).
pub const DEFAULT_JUNIT: &str = "target/nextest/default/junit.xml";

/// Arguments of `cargo xtask test-budget`.
#[derive(Debug, Clone, PartialEq, Eq, Args)]
pub struct TestBudgetArgs {
    /// Per-test budget in milliseconds (CI passes 300).
    #[arg(long, default_value_t = 100, value_name = "MS")]
    pub max_ms: u64,
    /// Total budget in seconds, measured warm; 0 means not checked (CI passes 0).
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

/// The result of checking one report against the budgets.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Verdict {
    /// Number of test cases in the report.
    pub tests: usize,
    /// Tests above the per-test budget, slowest first: (full name, time).
    pub over: Vec<(String, Duration)>,
    /// The slowest test, if any test recorded a time.
    pub slowest: Option<(String, Duration)>,
    /// The run's total time, if recorded.
    pub total: Option<Duration>,
    /// Set when the total check ran and failed.
    pub total_exceeded: bool,
    /// Set when the total check was requested but the report has no total.
    pub total_missing: bool,
}

impl Verdict {
    /// True when no budget was exceeded.
    pub fn passed(&self) -> bool {
        self.over.is_empty() && !self.total_exceeded && !self.total_missing
    }
}

/// Checks a parsed report against the budgets. Pure; [`run`] does the file handling and printing.
pub fn check(report: &junit::Report, args: &TestBudgetArgs) -> Verdict {
    let max = Duration::from_millis(args.max_ms);
    let mut timed: Vec<(String, Duration)> = report
        .cases
        .iter()
        .filter_map(|case| case.time.map(|t| (case.full_name(), t)))
        .collect();
    // Slowest first; ties in name order so the output is stable.
    timed.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    let over = timed.iter().filter(|(_, t)| *t > max).cloned().collect();
    let (total_exceeded, total_missing) = if args.total_s == 0 {
        (false, false)
    } else {
        match report.total {
            Some(total) => (total > Duration::from_secs(args.total_s), false),
            None => (false, true),
        }
    };
    Verdict {
        tests: report.cases.len(),
        over,
        slowest: timed.first().cloned(),
        total: report.total,
        total_exceeded,
        total_missing,
    }
}

/// Renders the verdict as the lines [`run`] prints.
pub fn render(verdict: &Verdict, args: &TestBudgetArgs, source: &Path) -> Vec<String> {
    let mut lines = Vec::new();
    let total = verdict.total.map_or_else(
        || "unknown".to_owned(),
        |t| format!("{:.3} s", t.as_secs_f64()),
    );
    let total_budget = if args.total_s == 0 {
        "not checked".to_owned()
    } else {
        format!("budget {} s", args.total_s)
    };
    lines.push(format!(
        "test-budget: {} tests in {}; total {total} ({total_budget}); per-test budget {} ms",
        verdict.tests,
        source.display(),
        args.max_ms
    ));
    if let Some((name, time)) = &verdict.slowest {
        lines.push(format!("  slowest: {} ms  {name}", time.as_millis()));
    }
    for (name, time) in &verdict.over {
        lines.push(format!(
            "  OVER BUDGET: {:.3} s  {name}  (budget {} ms)",
            time.as_secs_f64(),
            args.max_ms
        ));
    }
    if verdict.total_exceeded {
        lines.push(format!(
            "  OVER BUDGET: the whole run took {total}, budget {} s",
            args.total_s
        ));
    }
    if verdict.total_missing {
        lines.push("  the report has no total time (`time` on <testsuites>)".to_owned());
    }
    lines
}

/// Runs the budget check on `target/nextest/default/junit.xml`.
///
/// # Errors
///
/// When the report is missing or unreadable, or a budget is exceeded.
pub fn run(args: TestBudgetArgs) -> anyhow::Result<()> {
    run_on(&workspace_root().join(DEFAULT_JUNIT), &args)
}

/// [`run`] on an explicit report path.
///
/// # Errors
///
/// As [`run`].
pub fn run_on(path: &Path, args: &TestBudgetArgs) -> anyhow::Result<()> {
    let verdict = check_file(path, args)?;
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

/// Reads, parses and checks one report.
///
/// # Errors
///
/// When the report is missing, unreadable or malformed.
pub fn check_file(path: &Path, args: &TestBudgetArgs) -> anyhow::Result<Verdict> {
    let xml = std::fs::read_to_string(path).with_context(|| {
        format!(
            "no readable JUnit report at {}; run the fast tier first: \
             `cargo nextest run --workspace --lib --locked` (its `default` profile writes the report)",
            path.display()
        )
    })?;
    let report =
        junit::parse(&xml).with_context(|| format!("parsing JUnit report {}", path.display()))?;
    Ok(check(&report, args))
}

/// The path relative to the workspace root when it lies inside it, for shorter messages.
fn display_path(path: &Path) -> PathBuf {
    path.strip_prefix(workspace_root())
        .map_or_else(|_| path.to_path_buf(), Path::to_path_buf)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn report(times_ms: &[(&str, u64)], total_ms: Option<u64>) -> junit::Report {
        junit::Report {
            total: total_ms.map(Duration::from_millis),
            cases: times_ms
                .iter()
                .map(|(name, ms)| junit::TestCase {
                    binary: "xtask".to_owned(),
                    name: (*name).to_owned(),
                    time: Some(Duration::from_millis(*ms)),
                    outcome: junit::Outcome::Passed,
                })
                .collect(),
        }
    }

    fn args(max_ms: u64, total_s: u64) -> TestBudgetArgs {
        TestBudgetArgs { max_ms, total_s }
    }

    #[test]
    fn defaults_match_spec_11() {
        let args = TestBudgetArgs::default();
        assert_eq!((args.max_ms, args.total_s), (100, 5));
    }

    #[test]
    fn a_101_ms_test_fails_at_max_ms_100() {
        let verdict = check(&report(&[("a", 101), ("b", 5)], Some(500)), &args(100, 5));
        assert!(!verdict.passed());
        assert_eq!(
            verdict.over,
            vec![("xtask a".to_owned(), Duration::from_millis(101))]
        );
    }

    #[test]
    fn exactly_100_ms_is_within_budget() {
        let verdict = check(&report(&[("a", 100)], Some(500)), &args(100, 5));
        assert!(verdict.passed(), "{verdict:?}");
        assert_eq!(
            verdict.slowest,
            Some(("xtask a".to_owned(), Duration::from_millis(100)))
        );
    }

    #[test]
    fn total_above_budget_fails_and_zero_skips_the_check() {
        let slow_run = report(&[("a", 10)], Some(5_001));
        assert!(check(&slow_run, &args(100, 5)).total_exceeded);
        assert!(!check(&slow_run, &args(100, 5)).passed());
        assert!(check(&slow_run, &args(100, 0)).passed());
        assert!(check(&report(&[("a", 10)], Some(5_000)), &args(100, 5)).passed());
    }

    #[test]
    fn missing_total_fails_only_when_checked() {
        let no_total = report(&[("a", 10)], None);
        assert!(check(&no_total, &args(100, 5)).total_missing);
        assert!(!check(&no_total, &args(100, 5)).passed());
        assert!(check(&no_total, &args(100, 0)).passed());
    }

    #[test]
    fn ci_flags_absorb_runner_noise() {
        let verdict = check(&report(&[("a", 250)], Some(60_000)), &args(300, 0));
        assert!(verdict.passed());
    }

    #[test]
    fn over_budget_tests_are_listed_slowest_first() {
        let verdict = check(
            &report(&[("b", 150), ("a", 150), ("c", 400)], Some(1)),
            &args(100, 5),
        );
        let names: Vec<&str> = verdict.over.iter().map(|(n, _)| n.as_str()).collect();
        assert_eq!(names, ["xtask c", "xtask a", "xtask b"]);
        let lines = render(&verdict, &args(100, 5), Path::new("junit.xml"));
        assert!(lines[0].contains("3 tests in junit.xml"));
        assert!(lines[1].contains("slowest: 400 ms  xtask c"));
        assert!(lines[2].contains("OVER BUDGET: 0.400 s  xtask c"));
    }

    #[test]
    fn render_mentions_total_problems() {
        let verdict = check(&report(&[], Some(9_000)), &args(100, 5));
        let lines = render(&verdict, &args(100, 5), Path::new("j.xml"));
        assert!(lines.iter().any(|l| l.contains("whole run took 9.000 s")));
        let verdict = check(&report(&[], None), &args(100, 5));
        let lines = render(&verdict, &args(100, 5), Path::new("j.xml"));
        assert!(lines.iter().any(|l| l.contains("no total time")));
        assert!(lines[0].contains("total unknown"));
        let lines = render(&verdict, &args(100, 0), Path::new("j.xml"));
        assert!(lines[0].contains("not checked"));
    }

    #[test]
    fn missing_report_names_the_command_to_run() {
        let err = run_on(
            Path::new("/nonexistent/junit.xml"),
            &TestBudgetArgs::default(),
        )
        .unwrap_err();
        assert!(format!("{err:#}").contains("cargo nextest run --workspace --lib --locked"));
    }

    #[test]
    fn files_are_read_and_checked() {
        let dir = crate::verify::exec::scratch_dir("test-budget");
        let path = dir.join("junit.xml");
        std::fs::write(
            &path,
            r#"<testsuites time="0.5"><testsuite name="xtask">
               <testcase name="ok" classname="xtask" time="0.010"/>
               </testsuite></testsuites>"#,
        )
        .unwrap();
        assert!(run_on(&path, &TestBudgetArgs::default()).is_ok());
        std::fs::write(
            &path,
            r#"<testsuites time="0.5"><testcase name="slow" classname="xtask" time="0.101"/></testsuites>"#,
        )
        .unwrap();
        let err = run_on(&path, &TestBudgetArgs::default()).unwrap_err();
        assert!(err.to_string().contains("over budget"));
        std::fs::write(&path, "<testcase").unwrap();
        assert!(run_on(&path, &TestBudgetArgs::default()).is_err());
        std::fs::remove_dir_all(dir).unwrap();
    }
}
