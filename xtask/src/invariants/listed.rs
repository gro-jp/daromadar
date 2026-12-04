//! `cargo xtask invariants --listed` (spec 11 §10.3): every red-team test the text scan found must be one
//! that cargo builds, so a test hidden by a `cfg` fails. Tests are looked up in
//! `cargo nextest list --workspace --all-features --message-format json`, `compile_fail` doctest items in the
//! output of the two doctest commands of spec 11 §7.1, each with `-- --list`.

use std::collections::BTreeSet;

use anyhow::Context as _;

use super::scan::{Found, Kind};
use crate::verify::exec::{Cmd, Exec};

/// `cargo nextest list` over the whole workspace with every feature, as JSON.
pub fn nextest_list() -> Cmd {
    Cmd::cargo([
        "nextest",
        "list",
        "--workspace",
        "--all-features",
        "--message-format",
        "json",
        "--locked",
    ])
}

/// The doctest lists: the workspace without `tijori-cli`, then `tijori-cli` alone (spec 11 §7.1).
pub fn doctest_lists() -> [Cmd; 2] {
    [
        Cmd::cargo([
            "test",
            "--workspace",
            "--doc",
            "--exclude",
            "tijori-cli",
            "--locked",
            "--",
            "--list",
        ]),
        Cmd::cargo([
            "test",
            "-p",
            "tijori-cli",
            "--doc",
            "--locked",
            "--",
            "--list",
        ]),
    ]
}

/// The `(package, test function name)` pairs of a `cargo nextest list --message-format json` output: the
/// last `::` segment of every test case of every suite.
///
/// # Errors
///
/// When the output is not that JSON.
pub fn parse_nextest(json: &str) -> anyhow::Result<BTreeSet<(String, String)>> {
    let value: serde_json::Value =
        serde_json::from_str(json).context("cargo nextest list: output is not JSON")?;
    let suites = value
        .get("rust-suites")
        .and_then(serde_json::Value::as_object)
        .context("cargo nextest list: no `rust-suites` object")?;
    let mut out = BTreeSet::new();
    for suite in suites.values() {
        let package = suite
            .get("package-name")
            .and_then(serde_json::Value::as_str)
            .context("cargo nextest list: a suite without `package-name`")?;
        let cases = suite
            .get("testcases")
            .and_then(serde_json::Value::as_object)
            .context("cargo nextest list: a suite without `testcases`")?;
        for name in cases.keys() {
            let last = name.rsplit("::").next().unwrap_or(name);
            out.insert((package.to_owned(), last.to_owned()));
        }
    }
    Ok(out)
}

/// The item names of `cargo test --doc -- --list` lines
/// (`crates/x/src/redteam.rs - redteam::sec_dsp_01_… (line 5): test`), with the package when the path
/// names one (`crates/<package>/…`).
pub fn parse_doctests(text: &str) -> BTreeSet<(Option<String>, String)> {
    let mut out = BTreeSet::new();
    for line in text.lines() {
        let Some(entry) = line.trim().strip_suffix(": test") else {
            continue;
        };
        let Some((path, item)) = entry.split_once(" - ") else {
            continue;
        };
        let item = item.split(" (line ").next().unwrap_or(item);
        let name = item.rsplit("::").next().unwrap_or(item).trim();
        let package = path
            .strip_prefix("crates/")
            .and_then(|rest| rest.split('/').next())
            .map(str::to_owned);
        out.insert((package, name.to_owned()));
    }
    out
}

/// The found tests that cargo does not list, as problem lines.
pub fn unlisted(
    found: &[Found],
    nextest: &BTreeSet<(String, String)>,
    doctests: &BTreeSet<(Option<String>, String)>,
) -> Vec<String> {
    let mut problems = Vec::new();
    for f in found {
        let listed = match f.kind {
            Kind::Test => nextest.contains(&(f.package.clone(), f.name.clone())),
            Kind::CompileFail => doctests
                .iter()
                .any(|(p, n)| *n == f.name && p.as_ref().is_none_or(|p| *p == f.package)),
            Kind::Function => continue,
        };
        if !listed {
            let source = if f.kind == Kind::Test {
                "cargo nextest list --workspace --all-features"
            } else {
                "the doctest lists"
            };
            problems.push(format!(
                "{}:{}: `{}` is not in {source}; a `cfg` hides it (--listed)",
                f.file.display(),
                f.line,
                f.name
            ));
        }
    }
    problems
}

/// Runs the three list commands through `exec` and returns the found tests they do not list.
///
/// # Errors
///
/// When a command cannot be started or fails, or its output does not parse.
pub fn check_listed(exec: &mut dyn Exec, found: &[Found]) -> anyhow::Result<Vec<String>> {
    let out = capture(exec, &nextest_list())?;
    let nextest = parse_nextest(&out)?;
    let mut doctests = BTreeSet::new();
    for cmd in doctest_lists() {
        doctests.extend(parse_doctests(&capture(exec, &cmd)?));
    }
    Ok(unlisted(found, &nextest, &doctests))
}

fn capture(exec: &mut dyn Exec, cmd: &Cmd) -> anyhow::Result<String> {
    let out = exec
        .output(cmd)
        .with_context(|| format!("running `{}`", cmd.display()))?;
    if !out.status.success() {
        anyhow::bail!(
            "`{}` failed ({}): {}",
            cmd.display(),
            out.status,
            out.stderr.lines().last().unwrap_or_default()
        );
    }
    Ok(out.stdout)
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::super::scan::Location;
    use super::*;
    use crate::verify::exec::{Output, SpawnError, Status};

    const NEXTEST: &str = r#"{"rust-build-meta": {}, "test-count": 3, "rust-suites": {
        "daromadar-types": {"package-name": "daromadar-types", "binary-id": "daromadar-types", "kind": "lib",
            "testcases": {"redteam::net::sec_net_12_token": {"kind": "test", "ignored": false},
                          "redteam::tnt::slow::sec_tnt_01_many": {"kind": "test", "ignored": false}}},
        "daromadar-cli::integration": {"package-name": "daromadar-cli", "binary-id": "daromadar-cli::integration",
            "kind": "test", "testcases": {"redteam::lock::live::sec_lock_08_canary": {"kind": "test"}}}}}"#;
    const DOCTESTS: &str = "\
crates/daromadar-types/src/dispatch.rs - dispatch::token_not_serialisable (line 385): test
crates/daromadar-tools/src/redteam.rs - redteam::sec_dsp_01_permit_not_constructible (line 5): test

2 tests, 0 benchmarks
";

    fn found(package: &str, name: &str, kind: Kind) -> Found {
        Found {
            package: package.to_owned(),
            file: PathBuf::from(format!("crates/{package}/src/redteam/x.rs")),
            line: 3,
            name: name.to_owned(),
            kind,
            location: Location::Src,
            in_live: false,
        }
    }

    #[test]
    fn parses_both_list_formats() {
        let n = parse_nextest(NEXTEST).unwrap();
        assert!(n.contains(&("daromadar-types".into(), "sec_net_12_token".into())));
        assert!(n.contains(&("daromadar-types".into(), "sec_tnt_01_many".into())));
        assert!(n.contains(&("daromadar-cli".into(), "sec_lock_08_canary".into())));
        assert_eq!(n.len(), 3);
        let d = parse_doctests(DOCTESTS);
        assert!(d.contains(&(
            Some("daromadar-tools".into()),
            "sec_dsp_01_permit_not_constructible".into()
        )));
        assert!(d.contains(&(
            Some("daromadar-types".into()),
            "token_not_serialisable".into()
        )));
        assert_eq!(d.len(), 2);
        assert!(parse_nextest("not json").is_err());
        assert!(parse_nextest("{}").is_err());
        assert_eq!(
            parse_doctests("src/lib.rs - x::sec_a (line 1): test"),
            BTreeSet::from([(None, "sec_a".to_owned())])
        );
    }

    #[test]
    fn hidden_tests_are_reported() {
        let n = parse_nextest(NEXTEST).unwrap();
        let d = parse_doctests(DOCTESTS);
        let all = [
            found("daromadar-types", "sec_net_12_token", Kind::Test),
            found(
                "daromadar-tools",
                "sec_dsp_01_permit_not_constructible",
                Kind::CompileFail,
            ),
            found("daromadar-types", "sec_net_12_hidden", Kind::Test),
            found("daromadar-mcp", "sec_net_12_token", Kind::Test),
            found(
                "daromadar-mcp",
                "sec_dsp_01_permit_not_constructible",
                Kind::CompileFail,
            ),
            found("daromadar-types", "sec_helper", Kind::Function),
        ];
        let problems = unlisted(&all, &n, &d);
        assert_eq!(problems.len(), 3, "{problems:?}");
        assert!(problems[0].contains("`sec_net_12_hidden` is not in cargo nextest list"));
        assert!(
            problems[1].starts_with("crates/daromadar-mcp/src/redteam/x.rs:3: `sec_net_12_token`")
        );
        assert!(problems[2].contains("is not in the doctest lists"));
    }

    /// Answers the three list commands from fixtures and records them.
    struct Fake {
        seen: Vec<String>,
        fail_doctests: bool,
    }

    impl Exec for Fake {
        fn status(&mut self, _cmd: &Cmd) -> Result<Status, SpawnError> {
            unreachable!("the list commands are captured")
        }

        fn output(&mut self, cmd: &Cmd) -> Result<Output, SpawnError> {
            self.seen.push(cmd.display());
            let nextest = cmd.args.first().is_some_and(|a| a == "nextest");
            let code = if !nextest && self.fail_doctests {
                101
            } else {
                0
            };
            Ok(Output {
                status: Status::code(code),
                stdout: if nextest { NEXTEST } else { DOCTESTS }.to_owned(),
                stderr: "error: could not compile".to_owned(),
            })
        }
    }

    #[test]
    fn runs_the_three_list_commands() {
        let mut exec = Fake {
            seen: Vec::new(),
            fail_doctests: false,
        };
        let all = [found("daromadar-types", "sec_net_12_token", Kind::Test)];
        assert!(check_listed(&mut exec, &all).unwrap().is_empty());
        assert_eq!(
            exec.seen,
            [
                "cargo nextest list --workspace --all-features --message-format json --locked",
                "cargo test --workspace --doc --exclude tijori-cli --locked -- --list",
                "cargo test -p tijori-cli --doc --locked -- --list",
            ]
        );
        let mut failing = Fake {
            seen: Vec::new(),
            fail_doctests: true,
        };
        let err = check_listed(&mut failing, &all).unwrap_err().to_string();
        assert!(
            err.contains("failed (exit status 101): error: could not compile"),
            "{err}"
        );
    }
}
