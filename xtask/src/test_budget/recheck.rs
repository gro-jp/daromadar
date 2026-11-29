//! The local per-test check: flag, then confirm with the best of two isolated runs (spec 11 §5.2,
//! decision 52).
//!
//! In the parallel fast-tier run a JUnit time is process start-up plus the test, and machine load
//! inflates both. So locally every test above `--max-ms` in that run is only a *candidate*.
//! test-budget re-runs all candidates one at a time, in the nextest profile `budget-recheck`
//! (`test-threads = 1`, its own JUnit report, the `default` profile's filter):
//!
//! ```sh
//! cargo nextest run --workspace --lib --locked --profile budget-recheck --no-tests=fail \
//!     -E 'binary_id(=xtask) & (test(=a::tests::one) | test(=a::tests::two))' -E '…'
//! ```
//!
//! A run alone on a loaded machine still has a noise tail, so the candidates that are still above
//! `--max-ms` get one more isolated run ([`ROUNDS`] in all), and a candidate fails only when the
//! *faster* of its isolated runs is above `--max-ms`. Load only adds time, so the minimum is the
//! better estimate of the test's own cost; a genuinely slow test is slow in both runs. A run whose
//! report lacks the candidate gives no time; a candidate with no isolated time at all fails.
//!
//! The expression is one group per binary (`binary_id(=…)` with its tests'
//! `test(=…)`), split so that no `-E` argument exceeds [`MAX_FILTERSET_BYTES`] and the arguments of
//! one invocation stay under [`MAX_BATCH_BYTES`]; more candidates mean more invocations. nextest
//! takes the union of several `-E` arguments. The run goes through [`Exec`], so unit tests use a
//! fake executor and a fake report file.

use std::collections::BTreeMap;
use std::io;
use std::path::PathBuf;
use std::time::Duration;

use anyhow::Context as _;

use super::junit;
use crate::verify::exec::{Cmd, Exec, run_checked};

/// The nextest profile of the recheck (`.config/nextest.toml`).
pub const PROFILE: &str = "budget-recheck";

/// Where that profile writes its JUnit report, relative to the workspace root.
pub const JUNIT: &str = "target/nextest/budget-recheck/junit.xml";

/// The largest `-E` argument. Linux limits one argument to 128 KiB (`MAX_ARG_STRLEN`).
pub const MAX_FILTERSET_BYTES: usize = 16 * 1024;

/// The largest total of `-E` arguments in one invocation, well under macOS's 1 MiB `ARG_MAX`
/// (arguments and environment together).
pub const MAX_BATCH_BYTES: usize = 128 * 1024;

/// How many isolated runs a candidate can get: all candidates once, then the ones still above
/// the budget once more.
pub const ROUNDS: usize = 2;

/// A test above the per-test budget in the parallel run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Candidate {
    /// nextest's binary id (`classname`).
    pub binary: String,
    /// The test path inside the binary.
    pub name: String,
    /// Its time in the parallel run.
    pub parallel: Duration,
    /// Its time in each recheck round it took part in, in order; `None` when that round's report
    /// lacks it. Empty before the first round.
    pub alone: Vec<Option<Duration>>,
}

impl Candidate {
    /// `<binary> <name>`, the way nextest prints a test.
    pub fn full_name(&self) -> String {
        format!("{} {}", self.binary, self.name)
    }

    /// The fastest of its isolated runs, if any recorded a time.
    pub fn best_alone(&self) -> Option<Duration> {
        self.alone.iter().flatten().min().copied()
    }

    /// True when the rechecks so far confirm the candidate: its fastest isolated run is above
    /// `max`, or no isolated run measured it.
    pub fn confirmed(&self, max: Duration) -> bool {
        self.best_alone().is_none_or(|t| t > max)
    }
}

/// The indices of the candidates that recheck round `round` (0-based) runs: every candidate in
/// round 0; afterwards those that took part in every earlier round and are still confirmed.
/// Empty from round [`ROUNDS`] on.
pub fn round_selection(candidates: &[Candidate], round: usize, max: Duration) -> Vec<usize> {
    if round >= ROUNDS {
        return Vec::new();
    }
    candidates
        .iter()
        .enumerate()
        .filter(|(_, c)| c.alone.len() == round && (round == 0 || c.confirmed(max)))
        .map(|(index, _)| index)
        .collect()
}

/// Records round `round`'s report: each candidate of [`round_selection`] gets the time the report
/// holds for it (matched by binary and test path), or `None` when the report lacks it.
pub fn record_round(
    candidates: &mut [Candidate],
    round: usize,
    max: Duration,
    report: &junit::Report,
) {
    for index in round_selection(candidates, round, max) {
        let candidate = &mut candidates[index];
        let time = report
            .cases
            .iter()
            .find(|case| case.binary == candidate.binary && case.name == candidate.name)
            .and_then(|case| case.time);
        candidate.alone.push(time);
    }
}

/// Every timed test that passed in `report` above `max`, slowest first (ties in name order).
/// Skipped tests did not run, and a failed test is the fast tier's own failure, not a budget
/// question, so neither is ever a candidate.
pub fn candidates(report: &junit::Report, max: Duration) -> Vec<Candidate> {
    let mut found: Vec<Candidate> = report
        .cases
        .iter()
        .filter(|case| case.outcome == junit::Outcome::Passed)
        .filter_map(|case| {
            case.time.filter(|t| *t > max).map(|parallel| Candidate {
                binary: case.binary.clone(),
                name: case.name.clone(),
                parallel,
                alone: Vec::new(),
            })
        })
        .collect();
    found.sort_by(|a, b| {
        b.parallel
            .cmp(&a.parallel)
            .then_with(|| a.full_name().cmp(&b.full_name()))
    });
    found
}

/// Escapes text for a filterset `=` matcher. nextest 0.9.152 accepts `\\`, `\,` and `\)` there and
/// rejects unknown escapes such as `\:`, so `::` in a test path stays as written.
pub fn escape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        if matches!(c, '\\' | ',' | ')') {
            out.push('\\');
        }
        out.push(c);
    }
    out
}

/// The nextest invocations (each a list of `-E` filtersets) that re-run exactly `selected`, within
/// [`MAX_FILTERSET_BYTES`] and [`MAX_BATCH_BYTES`].
pub fn plan<'a>(selected: impl IntoIterator<Item = &'a Candidate>) -> Vec<Vec<String>> {
    batches(filtersets(selected, MAX_FILTERSET_BYTES), MAX_BATCH_BYTES)
}

/// The filtersets selecting exactly `candidates`: per binary (in name order)
/// `binary_id(=<binary>) & (test(=<a>) | test(=<b>) | …)`, a binary's tests split over several
/// groups when one would exceed `max_bytes`. A single test longer than that gets a group alone.
pub fn filtersets<'a>(
    candidates: impl IntoIterator<Item = &'a Candidate>,
    max_bytes: usize,
) -> Vec<String> {
    let mut by_binary: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
    for candidate in candidates {
        by_binary
            .entry(candidate.binary.as_str())
            .or_default()
            .push(candidate.name.as_str());
    }
    let mut out = Vec::new();
    for (binary, mut names) in by_binary {
        names.sort_unstable();
        names.dedup();
        let head = format!("binary_id(={}) & (", escape(binary));
        let mut terms: Vec<String> = Vec::new();
        // Length of `head`, the terms, their ` | ` separators and the closing `)`.
        let mut length = head.len() + 1;
        for name in names {
            let term = format!("test(={})", escape(name));
            let added = term.len() + if terms.is_empty() { 0 } else { 3 };
            if !terms.is_empty() && length + added > max_bytes {
                out.push(format!("{head}{})", terms.join(" | ")));
                terms.clear();
                length = head.len() + 1;
            }
            length += term.len() + if terms.is_empty() { 0 } else { 3 };
            terms.push(term);
        }
        if !terms.is_empty() {
            out.push(format!("{head}{})", terms.join(" | ")));
        }
    }
    out
}

/// Groups filtersets into invocations whose `-E` arguments together stay under `max_bytes`; a
/// filterset larger than that runs alone.
pub fn batches(filtersets: Vec<String>, max_bytes: usize) -> Vec<Vec<String>> {
    let mut out: Vec<Vec<String>> = Vec::new();
    let mut size = 0;
    for filterset in filtersets {
        match out.last_mut() {
            Some(batch) if size + filterset.len() <= max_bytes => {
                size += filterset.len();
                batch.push(filterset);
            }
            _ => {
                size = filterset.len();
                out.push(vec![filterset]);
            }
        }
    }
    out
}

/// The recheck command for one batch of filtersets.
pub fn command(batch: &[String]) -> Cmd {
    let mut cmd = Cmd::cargo([
        "nextest",
        "run",
        "--workspace",
        "--lib",
        "--locked",
        "--profile",
        PROFILE,
        "--no-tests=fail",
    ]);
    for filterset in batch {
        cmd = cmd.arg("-E").arg(filterset.clone());
    }
    cmd
}

/// The recheck profile's JUnit report: removed before each run (so a stale report is never read
/// back) and read after it.
pub trait ReportFile {
    /// Removes the report; a missing report is not an error.
    ///
    /// # Errors
    ///
    /// Any other I/O error.
    fn remove(&mut self) -> io::Result<()>;

    /// Reads the report.
    ///
    /// # Errors
    ///
    /// When it is missing or unreadable.
    fn read(&mut self) -> io::Result<String>;
}

/// The report on disk.
#[derive(Debug, Clone)]
pub struct FsReport(pub PathBuf);

impl ReportFile for FsReport {
    fn remove(&mut self) -> io::Result<()> {
        match std::fs::remove_file(&self.0) {
            Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(()),
            other => other,
        }
    }

    fn read(&mut self) -> io::Result<String> {
        std::fs::read_to_string(&self.0)
    }
}

/// What the recheck measured.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Recheck {
    /// The test cases of every recheck run.
    pub report: junit::Report,
    /// The nextest wall time of the runs together (their `<testsuites>` times; build excluded).
    pub wall: Duration,
    /// How many nextest invocations ran.
    pub runs: usize,
}

/// Runs one nextest invocation per batch and merges their reports.
///
/// # Errors
///
/// When an invocation cannot start or exits non-zero (a test that passed in parallel failed alone,
/// or nothing matched), or its report is missing or malformed.
pub fn run(
    exec: &mut dyn Exec,
    file: &mut dyn ReportFile,
    batches: &[Vec<String>],
) -> anyhow::Result<Recheck> {
    let mut recheck = Recheck::default();
    for batch in batches {
        file.remove()
            .with_context(|| format!("removing the stale recheck report {JUNIT}"))?;
        let cmd = command(batch);
        run_checked(exec, &cmd).context(
            "the budget recheck run failed: a test that passed in the parallel run failed alone, \
             or the recheck selected no test",
        )?;
        let xml = file
            .read()
            .with_context(|| format!("reading the recheck report {JUNIT}"))?;
        let report =
            junit::parse(&xml).with_context(|| format!("parsing the recheck report {JUNIT}"))?;
        recheck.wall += report.total.unwrap_or(Duration::ZERO);
        recheck.report.cases.extend(report.cases);
        recheck.runs += 1;
    }
    recheck.report.total = Some(recheck.wall);
    Ok(recheck)
}

#[cfg(test)]
mod tests {
    use std::collections::VecDeque;

    use super::*;
    use crate::verify::exec::fake::FakeExec;

    fn case(binary: &str, name: &str, ms: u64) -> junit::TestCase {
        junit::TestCase {
            binary: binary.to_owned(),
            name: name.to_owned(),
            time: Some(Duration::from_millis(ms)),
            outcome: junit::Outcome::Passed,
        }
    }

    fn report(cases: Vec<junit::TestCase>) -> junit::Report {
        junit::Report {
            total: Some(Duration::from_secs(1)),
            cases,
        }
    }

    fn candidate(binary: &str, name: &str, ms: u64) -> Candidate {
        Candidate {
            binary: binary.to_owned(),
            name: name.to_owned(),
            parallel: Duration::from_millis(ms),
            alone: Vec::new(),
        }
    }

    /// A nextest-style report with these `<testcase>` elements.
    fn parsed(cases: &str) -> junit::Report {
        junit::parse(&format!(r#"<testsuites time="1.000">{cases}</testsuites>"#)).unwrap()
    }

    const MAX: Duration = Duration::from_millis(100);

    /// Report files handed out in order; counts removals.
    #[derive(Default)]
    struct FakeReports {
        queue: VecDeque<io::Result<String>>,
        removed: usize,
    }

    impl ReportFile for FakeReports {
        fn remove(&mut self) -> io::Result<()> {
            self.removed += 1;
            Ok(())
        }

        fn read(&mut self) -> io::Result<String> {
            self.queue
                .pop_front()
                .unwrap_or_else(|| Err(io::Error::new(io::ErrorKind::NotFound, "no report")))
        }
    }

    #[test]
    fn candidates_are_the_tests_over_budget_in_parallel_slowest_first() {
        let mut skipped = case("xtask", "skipped", 900);
        skipped.outcome = junit::Outcome::Skipped;
        let mut untimed = case("xtask", "untimed", 0);
        untimed.time = None;
        let parallel = report(vec![
            case("xtask", "b", 150),
            case("xtask", "fast", 40),
            case("xtask", "edge", 100),
            case("daromadar-types", "a", 150),
            case("xtask", "c", 420),
            skipped,
            untimed,
        ]);
        let found = candidates(&parallel, MAX);
        let names: Vec<String> = found.iter().map(Candidate::full_name).collect();
        assert_eq!(names, ["xtask c", "daromadar-types a", "xtask b"]);
        assert!(found.iter().all(|c| c.alone.is_empty()));
        assert!(candidates(&parallel, Duration::from_millis(500)).is_empty());
    }

    #[test]
    fn a_test_that_failed_in_parallel_is_never_a_candidate() {
        // Parsed as nextest writes it: a slow failure, a slow pass and a slow skip.
        let parallel = junit::parse(
            r#"<testsuites time="1.0"><testsuite name="xtask">
               <testcase name="broken" classname="xtask" time="0.900"><failure message="boom"/></testcase>
               <testcase name="errored" classname="xtask" time="0.800"><error message="panic"/></testcase>
               <testcase name="slow_pass" classname="xtask" time="0.300"/>
               <testcase name="skipped" classname="xtask" time="0.700"><skipped/></testcase>
               </testsuite></testsuites>"#,
        )
        .unwrap();
        let names: Vec<String> = candidates(&parallel, MAX)
            .iter()
            .map(Candidate::full_name)
            .collect();
        assert_eq!(names, ["xtask slow_pass"]);
        // So the recheck never selects them either.
        assert_eq!(
            plan(&candidates(&parallel, MAX)),
            [vec!["binary_id(=xtask) & (test(=slow_pass))".to_owned()]]
        );
    }

    #[test]
    fn escape_leaves_paths_and_escapes_matcher_syntax() {
        assert_eq!(escape("a::tests::b_1"), "a::tests::b_1");
        assert_eq!(escape(r"x,y)z\w"), r"x\,y\)z\\w");
        assert_eq!(
            escape("nuqta-embed::integration"),
            "nuqta-embed::integration"
        );
    }

    #[test]
    fn filtersets_group_by_binary() {
        let sets = filtersets(
            &[
                candidate("xtask", "m::tests::b", 300),
                candidate("daromadar-types", "ids::tests::a", 200),
                candidate("xtask", "m::tests::a", 150),
                candidate("xtask", "m::tests::a", 150),
            ],
            MAX_FILTERSET_BYTES,
        );
        assert_eq!(
            sets,
            [
                "binary_id(=daromadar-types) & (test(=ids::tests::a))",
                "binary_id(=xtask) & (test(=m::tests::a) | test(=m::tests::b))",
            ]
        );
        assert!(filtersets(std::iter::empty(), MAX_FILTERSET_BYTES).is_empty());
        assert!(plan(std::iter::empty()).is_empty());
    }

    #[test]
    fn filtersets_are_chunked_under_the_size_limit() {
        let many: Vec<Candidate> = (0..500)
            .map(|i| {
                candidate(
                    "xtask",
                    &format!("module_{i:03}::tests::a_reasonably_long_test_name"),
                    200,
                )
            })
            .collect();
        let sets = filtersets(&many, 2_000);
        assert!(sets.len() > 1, "{} sets", sets.len());
        for set in &sets {
            assert!(set.len() <= 2_000, "{} bytes", set.len());
            assert!(set.starts_with("binary_id(=xtask) & (test(="), "{set}");
            assert!(set.ends_with(')'));
        }
        // Every candidate appears exactly once across the chunks.
        let terms: usize = sets.iter().map(|s| s.matches("test(=").count()).sum();
        assert_eq!(terms, 500);
        let all = sets.join("\n");
        assert_eq!(all.matches("test(=module_042::tests::").count(), 1);

        // A test longer than the limit still gets a group of its own.
        let long = "x".repeat(300);
        let sets = filtersets(
            &[candidate("b", &long, 200), candidate("b", "short", 200)],
            100,
        );
        assert_eq!(sets.len(), 2);
        assert!(sets.iter().any(|s| s.contains(&long)));
    }

    #[test]
    fn batches_keep_each_invocation_under_the_argv_limit() {
        let sets: Vec<String> = ["aaaa", "bbbb", "cccc", "dddddddddd", "e"]
            .iter()
            .map(|s| (*s).to_owned())
            .collect();
        let got = batches(sets, 8);
        assert_eq!(
            got,
            [
                vec!["aaaa".to_owned(), "bbbb".to_owned()],
                vec!["cccc".to_owned()],
                vec!["dddddddddd".to_owned()],
                vec!["e".to_owned()],
            ]
        );
        assert!(batches(Vec::new(), 8).is_empty());
    }

    #[test]
    fn the_command_uses_the_recheck_profile_and_one_e_per_filterset() {
        let cmd = command(&["binary_id(=xtask) & (test(=a))".to_owned(), "f2".to_owned()]);
        assert_eq!(
            cmd.display(),
            "cargo nextest run --workspace --lib --locked --profile budget-recheck \
             --no-tests=fail -E 'binary_id(=xtask) & (test(=a))' -E f2"
        );
    }

    /// (name, isolated times in ms per round, confirmed) for each candidate.
    fn summary(found: &[Candidate]) -> Vec<(&str, Vec<Option<u128>>, bool)> {
        found
            .iter()
            .map(|c| {
                (
                    c.name.as_str(),
                    c.alone.iter().map(|t| t.map(|t| t.as_millis())).collect(),
                    c.confirmed(MAX),
                )
            })
            .collect()
    }

    #[test]
    fn the_best_of_two_isolated_runs_decides() {
        let parallel = parsed(
            r#"<testcase name="load_slowed" classname="xtask" time="0.420"/>
               <testcase name="noisy" classname="xtask" time="0.400"/>
               <testcase name="really_slow" classname="xtask" time="0.380"/>
               <testcase name="edge" classname="xtask" time="0.300"/>
               <testcase name="vanished" classname="xtask" time="0.250"/>
               <testcase name="gone" classname="xtask" time="0.200"/>
               <testcase name="fast" classname="xtask" time="0.030"/>"#,
        );
        let mut found = candidates(&parallel, MAX);
        assert_eq!(
            round_selection(&found, 0, MAX).len(),
            6,
            "every candidate runs once"
        );

        // Round 1: `vanished` and `gone` are missing (a same-named test of another binary does
        // not count).
        record_round(
            &mut found,
            0,
            MAX,
            &parsed(
                r#"<testcase name="load_slowed" classname="xtask" time="0.048"/>
                   <testcase name="noisy" classname="xtask" time="0.138"/>
                   <testcase name="really_slow" classname="xtask" time="0.310"/>
                   <testcase name="edge" classname="xtask" time="0.150"/>
                   <testcase name="gone" classname="other" time="0.010"/>"#,
            ),
        );
        let second: Vec<String> = round_selection(&found, 1, MAX)
            .into_iter()
            .map(|i| found[i].full_name())
            .collect();
        assert_eq!(
            second,
            [
                "xtask noisy",
                "xtask really_slow",
                "xtask edge",
                "xtask vanished",
                "xtask gone"
            ],
            "only the candidates still over budget run again"
        );

        // Round 2: the minimum of both isolated runs is judged.
        record_round(
            &mut found,
            1,
            MAX,
            &parsed(
                r#"<testcase name="noisy" classname="xtask" time="0.089"/>
                   <testcase name="really_slow" classname="xtask" time="0.305"/>
                   <testcase name="edge" classname="xtask" time="0.100"/>
                   <testcase name="vanished" classname="xtask" time="0.070"/>
                   <testcase name="load_slowed" classname="xtask" time="0.900"/>"#,
            ),
        );
        assert_eq!(
            summary(&found),
            [
                ("load_slowed", vec![Some(48)], false),
                ("noisy", vec![Some(138), Some(89)], false),
                ("really_slow", vec![Some(310), Some(305)], true),
                ("edge", vec![Some(150), Some(100)], false),
                ("vanished", vec![None, Some(70)], false),
                ("gone", vec![None, None], true),
            ]
        );
        assert_eq!(found[2].best_alone(), Some(Duration::from_millis(305)));
        assert!(
            round_selection(&found, 2, MAX).is_empty(),
            "two rounds at most"
        );
    }

    #[test]
    fn a_round_with_nothing_confirmed_ends_the_recheck() {
        let parallel = parsed(r#"<testcase name="a" classname="xtask" time="0.300"/>"#);
        let mut found = candidates(&parallel, MAX);
        record_round(
            &mut found,
            0,
            MAX,
            &parsed(r#"<testcase name="a" classname="xtask" time="0.040"/>"#),
        );
        assert!(round_selection(&found, 1, MAX).is_empty());
        assert_eq!(summary(&found), [("a", vec![Some(40)], false)]);
    }

    #[test]
    fn run_executes_each_batch_and_merges_the_reports() {
        let mut exec = FakeExec::new();
        let mut file = FakeReports::default();
        file.queue.push_back(Ok(r#"<testsuites time="1.250"><testcase name="a" classname="xtask" time="0.050"/></testsuites>"#.to_owned()));
        file.queue.push_back(Ok(r#"<testsuites time="0.750"><testcase name="b" classname="xtask" time="0.300"/></testsuites>"#.to_owned()));
        let plan = [
            vec!["f1".to_owned()],
            vec!["f2".to_owned(), "f3".to_owned()],
        ];
        let got = run(&mut exec, &mut file, &plan).unwrap();
        assert_eq!(got.runs, 2);
        assert_eq!(got.wall, Duration::from_secs(2));
        assert_eq!(got.report.total, Some(Duration::from_secs(2)));
        let names: Vec<&str> = got.report.cases.iter().map(|c| c.name.as_str()).collect();
        assert_eq!(names, ["a", "b"]);
        assert_eq!(file.removed, 2);
        assert_eq!(
            exec.lines(),
            [
                "cargo nextest run --workspace --lib --locked --profile budget-recheck --no-tests=fail -E f1",
                "cargo nextest run --workspace --lib --locked --profile budget-recheck --no-tests=fail -E f2 -E f3",
            ]
        );
    }

    #[test]
    fn run_fails_on_a_failed_invocation_or_a_missing_report() {
        let plan = [vec!["f1".to_owned()]];
        let mut exec = FakeExec::new();
        exec.reply(100, "", "");
        let err = run(&mut exec, &mut FakeReports::default(), &plan).unwrap_err();
        assert!(format!("{err:#}").contains("failed alone"), "{err:#}");

        let mut exec = FakeExec::new();
        let err = run(&mut exec, &mut FakeReports::default(), &plan).unwrap_err();
        assert!(
            format!("{err:#}").contains("reading the recheck report"),
            "{err:#}"
        );

        let mut file = FakeReports::default();
        file.queue.push_back(Ok("<testcase".to_owned()));
        let err = run(&mut FakeExec::new(), &mut file, &plan).unwrap_err();
        assert!(
            format!("{err:#}").contains("parsing the recheck report"),
            "{err:#}"
        );
    }

    #[test]
    fn the_file_report_ignores_a_missing_file() {
        let dir = crate::verify::exec::scratch_dir("test-budget-recheck");
        let mut file = FsReport(dir.join("junit.xml"));
        file.remove().unwrap();
        assert!(file.read().is_err());
        std::fs::write(&file.0, "<testsuites/>").unwrap();
        assert_eq!(file.read().unwrap(), "<testsuites/>");
        file.remove().unwrap();
        assert!(!file.0.exists());
        std::fs::remove_dir_all(dir).unwrap();
    }
}
