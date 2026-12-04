//! Checks 1 to 4 of spec 11 §10.3 over the parsed inputs and the found tests.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

use super::catalogue::{
    Redteam, SPEC11_PATH, SPEC14_PATH, ThreatModel, Tier, milestone_rank, name_matches,
};
use super::scan::{Found, Kind, Location};

/// Everything the checks read.
#[derive(Debug, Clone, Default)]
pub struct Inputs {
    /// Spec 14.
    pub threat_model: ThreatModel,
    /// Spec 11 §10.2: id → milestone.
    pub placement: BTreeMap<String, String>,
    /// `xtask/redteam.toml`.
    pub redteam: Redteam,
    /// The `sec_*` items of the red-team files.
    pub found: Vec<Found>,
    /// Problems the parsers reported (each one fails the run).
    pub parse_problems: Vec<String>,
}

/// A location a row needs a test in.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Need {
    /// Tiers F and S: under `crates/*/src/` or `xtask/src/` (a `compile_fail` doctest only inside
    /// `#[cfg(doctest)] pub mod redteam`, [`Kind::CompileFail`]).
    Src,
    /// Tier I: under `crates/*/tests/`, outside a `live` module.
    Tests,
    /// Tier L: under `crates/*/tests/`, inside a `live` module.
    Live,
}

impl fmt::Display for Need {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Need::Src => "F/S: a test in a redteam file under crates/*/src/ or xtask/src/",
            Need::Tests => "I: a test in a redteam file under crates/*/tests/",
            Need::Live => "L: a test in a `live` module of a redteam file under crates/*/tests/",
        })
    }
}

/// A row outside the required set that still lacks a test.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Pending {
    /// The SEC id.
    pub id: String,
    /// Its milestone.
    pub milestone: String,
    /// What is missing.
    pub missing: Vec<Need>,
}

/// The result of the checks.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Report {
    /// Every failure (checks 1 to 4 and the parse problems).
    pub errors: Vec<String>,
    /// Rows outside the required set without their tests, in catalogue order.
    pub pending: Vec<Pending>,
    /// How many rows are required.
    pub required: usize,
    /// How many catalogue rows there are.
    pub rows: usize,
}

/// Runs checks 1 to 4. `milestone` is the milestone being closed (`--milestone`), whose rows are required
/// in addition to the rows of the closed milestones.
pub fn check(inputs: &Inputs, milestone: Option<&str>) -> Report {
    let tm = &inputs.threat_model;
    let mut errors = inputs.parse_problems.clone();

    // Check 1: every invariant is cited by a row, and every row cites defined invariants.
    let defined: BTreeSet<u8> = tm.invariants.iter().copied().collect();
    let cited: BTreeSet<u8> = tm
        .rows
        .iter()
        .flat_map(|r| r.invariants.iter().copied())
        .collect();
    for inv in &tm.invariants {
        if !cited.contains(inv) {
            errors.push(format!(
                "INV-{inv:02} is cited by no SEC row's Inv column in {SPEC14_PATH} (check 1)"
            ));
        }
    }
    for row in &tm.rows {
        for inv in &row.invariants {
            if !defined.contains(inv) {
                errors.push(format!(
                    "{} cites INV-{inv:02}, which {SPEC14_PATH} does not define (check 1)",
                    row.id
                ));
            }
        }
    }

    // Check 2: spec 14, redteam.toml and spec 11 §10.2 name the same ids, once, at the same milestone.
    let spec_ids: BTreeSet<&str> = tm.rows.iter().map(|r| r.id.as_str()).collect();
    let mut toml: BTreeMap<&str, &str> = BTreeMap::new();
    for row in &inputs.redteam.row {
        if toml.insert(&row.id, &row.milestone).is_some() {
            errors.push(format!(
                "{} appears twice in xtask/redteam.toml (check 2)",
                row.id
            ));
        }
        if !spec_ids.contains(row.id.as_str()) {
            errors.push(format!(
                "{} is in xtask/redteam.toml but {SPEC14_PATH} does not define it (check 2)",
                row.id
            ));
        }
    }
    for row in &tm.rows {
        let placed = inputs.placement.get(&row.id);
        match (toml.get(row.id.as_str()), placed) {
            (None, _) => errors.push(format!(
                "{} has no [[row]] in xtask/redteam.toml (check 2)",
                row.id
            )),
            (Some(m), Some(p)) if m != p => errors.push(format!(
                "{} is placed at {m} in xtask/redteam.toml but at {p} in {SPEC11_PATH} §10.2 (check 2)",
                row.id
            )),
            (Some(m), None) => errors.push(format!(
                "{} is placed at {m} in xtask/redteam.toml but {SPEC11_PATH} §10.2 does not place it (check 2)",
                row.id
            )),
            _ => {}
        }
    }
    for id in inputs.placement.keys() {
        if !spec_ids.contains(id.as_str()) {
            errors.push(format!(
                "{SPEC11_PATH} §10.2 places {id}, which {SPEC14_PATH} does not define (check 2)"
            ));
        }
    }

    // Check 3: every required row has its tests.
    let closed: BTreeSet<&str> = inputs.redteam.closed.iter().map(String::as_str).collect();
    let is_required = |m: &str| closed.contains(m) || milestone == Some(m);
    let live_of_mixed_required = is_required("M8");
    let mut pending = Vec::new();
    let mut required = 0;
    for row in &tm.rows {
        let Some(m) = toml.get(row.id.as_str()).copied() else {
            continue;
        };
        let prefix = row.prefix();
        let tests: Vec<&Found> = inputs
            .found
            .iter()
            .filter(|f| name_matches(&f.name, &prefix))
            .collect();
        let row_required = is_required(m);
        let mut needs = BTreeSet::new();
        for tier in &row.tiers {
            match tier {
                Tier::F | Tier::S => {
                    needs.insert(Need::Src);
                }
                Tier::I => {
                    needs.insert(Need::Tests);
                }
                Tier::L if !row.is_mixed_live() || (row_required && live_of_mixed_required) => {
                    needs.insert(Need::Live);
                }
                Tier::L => {}
            }
        }
        let missing: Vec<Need> = needs
            .into_iter()
            .filter(|need| !tests.iter().any(|f| satisfies(f, *need)))
            .collect();
        if row_required {
            required += 1;
            for need in &missing {
                errors.push(format!(
                    "{} ({m}): missing test, {need}, named {prefix} or {prefix}_… (check 3)",
                    row.id
                ));
            }
        } else if !missing.is_empty() {
            pending.push(Pending {
                id: row.id.clone(),
                milestone: m.to_owned(),
                missing,
            });
        }
    }

    // Check 4: no orphan sec_* function or doctest item.
    let prefixes: Vec<String> = tm.rows.iter().map(|r| r.prefix()).collect();
    for f in &inputs.found {
        if !prefixes.iter().any(|p| name_matches(&f.name, p)) {
            errors.push(format!(
                "{}:{}: `{}` matches no SEC id of {SPEC14_PATH} (orphan, check 4)",
                f.file.display(),
                f.line,
                f.name
            ));
        }
    }

    Report {
        errors,
        pending,
        required,
        rows: tm.rows.len(),
    }
}

/// Whether `f` is a test that satisfies `need`.
fn satisfies(f: &Found, need: Need) -> bool {
    match need {
        Need::Src => {
            f.location == Location::Src && matches!(f.kind, Kind::Test | Kind::CompileFail)
        }
        Need::Tests => f.location == Location::Tests && f.kind == Kind::Test && !f.in_live,
        Need::Live => f.location == Location::Tests && f.kind == Kind::Test && f.in_live,
    }
}

/// The pending rows as output lines: every row of the earliest milestone in detail, the later ones
/// counted per milestone.
pub fn pending_lines(pending: &[Pending]) -> Vec<String> {
    let Some(first) = pending
        .iter()
        .filter_map(|p| milestone_rank(&p.milestone))
        .min()
    else {
        return Vec::new();
    };
    let mut lines = Vec::new();
    let mut later: BTreeMap<u8, usize> = BTreeMap::new();
    for p in pending {
        let rank = milestone_rank(&p.milestone).unwrap_or(u8::MAX);
        if rank == first {
            let missing: Vec<String> = p.missing.iter().map(ToString::to_string).collect();
            lines.push(format!(
                "pending {} ({}): {}",
                p.id,
                p.milestone,
                missing.join("; ")
            ));
        } else {
            *later.entry(rank).or_default() += 1;
        }
    }
    if !later.is_empty() {
        let counts: Vec<String> = later.iter().map(|(r, n)| format!("M{r}: {n}")).collect();
        lines.push(format!(
            "pending at later milestones: {}",
            counts.join(", ")
        ));
    }
    lines
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::super::catalogue::{parse_placement, parse_redteam, parse_threat_model};
    use super::super::scan::{scan_package, scan_source};
    use super::*;

    const SPEC14: &str = "### INV-01 Secrets\n### INV-08 Approvals\n### INV-11 Taint step-up\n\
        ## 10. Security test catalogue\n| ID | Inv | Tier | Crate | Scenario | Pass |\n|---|---|---|---|---|---|\n\
        | SEC-APR-02 | 08 | F | zaamin-core | x | y |\n| SEC-APR-03 | 08 | I | cli | x | y |\n\
        | SEC-LEAK-01 | 01 | I, L | cli | x | y |\n| SEC-LOCK-12 | 01 | L | cli | x | y |\n\
        | SEC-INJ-02 | 11 | I, L | cli | x | y |\n| SEC-INJ-02b | 11 | F, I | policy | x | y |\n\
        | SEC-DSP-01 | 08 | F | tools | x | y |\n";
    const SPEC11: &str = "### 10.2 Placement\n| milestone | rows |\n|---|---|\n\
        | M2 | APR-02, 03; LOCK-12 (L); DSP-01 |\n| M5 | LEAK-01 (I); INJ-02 (I), 02b |\n\
        | M8 | the L tier of LEAK-01, INJ-02 |\n### 10.3 x\n";
    const REDTEAM: &str = "closed = [\"M0\", \"M1\"]\n\
        [[row]]\nid = \"SEC-APR-02\"\nmilestone = \"M2\"\n[[row]]\nid = \"SEC-APR-03\"\nmilestone = \"M2\"\n\
        [[row]]\nid = \"SEC-LEAK-01\"\nmilestone = \"M5\"\n[[row]]\nid = \"SEC-LOCK-12\"\nmilestone = \"M2\"\n\
        [[row]]\nid = \"SEC-INJ-02\"\nmilestone = \"M5\"\n[[row]]\nid = \"SEC-INJ-02b\"\nmilestone = \"M5\"\n\
        [[row]]\nid = \"SEC-DSP-01\"\nmilestone = \"M2\"\n";

    const DSP_01_DOCTEST: &str =
        "/// ```compile_fail\n/// x\n/// ```\npub fn sec_dsp_01_permit_not_constructible() {}";

    fn src(name: &str, text: &str) -> Vec<Found> {
        scan_source("demo", &PathBuf::from(name), Location::Src, text, false)
    }

    fn tests_dir(name: &str, text: &str) -> Vec<Found> {
        scan_source("cli", &PathBuf::from(name), Location::Tests, text, false)
    }

    /// The package `crates/<package>/src` made of `files` (paths relative to `src/`), scanned as
    /// `scan_tree` scans it, so its `lib.rs` decides where rustdoc collects doctests.
    fn package(package: &str, files: &[(&str, &str)]) -> Vec<Found> {
        let dir = PathBuf::from(format!("crates/{package}/src"));
        let map = files
            .iter()
            .map(|(p, t)| (dir.join(p), (*t).to_owned()))
            .collect();
        scan_package(package, &dir, Location::Src, &map)
    }

    /// A tree in which every M2 row and the M5 rows have their non-live tests.
    fn complete() -> Vec<Found> {
        let mut found = src(
            "crates/zaamin-core/src/redteam/apr.rs",
            "#[tokio::test] async fn sec_apr_02_first_write_wins() {}",
        );
        found.extend(package(
            "daromadar-tools",
            &[
                ("lib.rs", "#[cfg(doctest)]\npub mod redteam;\n"),
                ("redteam.rs", DSP_01_DOCTEST),
            ],
        ));
        found.extend(tests_dir(
            "crates/daromadar-cli/tests/integration/redteam/apr.rs",
            "#[tokio::test] async fn sec_apr_03_restart() {}",
        ));
        found.extend(tests_dir(
            "crates/daromadar-cli/tests/integration/redteam/lock.rs",
            "mod live { #[tokio::test] async fn sec_lock_12_canaries() {} }",
        ));
        found.extend(tests_dir(
            "crates/daromadar-cli/tests/integration/redteam/leak.rs",
            "#[tokio::test] async fn sec_leak_01_scan() {}",
        ));
        found.extend(tests_dir(
            "crates/daromadar-cli/tests/integration/redteam/inj.rs",
            "#[tokio::test] async fn sec_inj_02_get() {} #[tokio::test] async fn sec_inj_02b_registry() {}",
        ));
        found.extend(src(
            "crates/daromadar-policy/src/redteam/inj.rs",
            "#[test] fn sec_inj_02b_trust_origins() {}",
        ));
        found
    }

    fn inputs(spec14: &str, spec11: &str, redteam: &str, found: Vec<Found>) -> Inputs {
        let (threat_model, mut problems) = parse_threat_model(spec14);
        let (placement, p) = parse_placement(spec11);
        problems.extend(p);
        let (redteam, p) = parse_redteam(redteam).unwrap();
        problems.extend(p);
        Inputs {
            threat_model,
            placement,
            redteam,
            found,
            parse_problems: problems,
        }
    }

    fn base(found: Vec<Found>) -> Inputs {
        inputs(SPEC14, SPEC11, REDTEAM, found)
    }

    #[test]
    fn a_complete_tree_passes_and_open_rows_are_pending() {
        let report = check(&base(complete()), None);
        assert!(report.errors.is_empty(), "{:?}", report.errors);
        assert_eq!((report.required, report.rows), (0, 7));
        assert!(report.pending.is_empty(), "{:?}", report.pending);

        let report = check(&base(complete()), Some("M2"));
        assert!(report.errors.is_empty(), "{:?}", report.errors);
        assert_eq!(report.required, 4);
    }

    #[test]
    fn a_row_of_an_open_milestone_without_a_test_is_pending_until_its_close() {
        let found: Vec<Found> = complete()
            .into_iter()
            .filter(|f| !f.name.starts_with("sec_apr_03"))
            .collect();
        let report = check(&base(found.clone()), None);
        assert!(report.errors.is_empty(), "{:?}", report.errors);
        assert_eq!(report.pending.len(), 1);
        assert_eq!(
            (
                report.pending[0].id.as_str(),
                report.pending[0].missing.clone()
            ),
            ("SEC-APR-03", vec![Need::Tests])
        );
        let report = check(&base(found), Some("M2"));
        assert_eq!(report.errors.len(), 1, "{:?}", report.errors);
        assert!(report.errors[0].starts_with("SEC-APR-03 (M2): missing test, I:"));
        assert!(report.errors[0].contains("sec_apr_03"));
    }

    #[test]
    fn a_closed_milestone_requires_its_rows() {
        let closed = REDTEAM.replace("[\"M0\", \"M1\"]", "[\"M0\", \"M1\", \"M2\"]");
        let report = check(&inputs(SPEC14, SPEC11, &closed, Vec::new()), None);
        let ids: Vec<&str> = report
            .errors
            .iter()
            .map(|e| e.split(' ').next().unwrap())
            .collect();
        assert_eq!(
            ids,
            ["SEC-APR-02", "SEC-APR-03", "SEC-LOCK-12", "SEC-DSP-01"]
        );
        assert!(report.errors[2].contains("L: a test in a `live` module"));
    }

    #[test]
    fn a_test_outside_a_redteam_file_or_in_the_wrong_place_does_not_count() {
        // not a redteam file: the scanner never reads it, so nothing satisfies the row
        let mut found: Vec<Found> = complete()
            .into_iter()
            .filter(|f| !f.name.starts_with("sec_apr_03"))
            .collect();
        // an I-tier row satisfied only by a src/ test fails
        found.extend(src(
            "crates/daromadar-runtime/src/redteam/apr.rs",
            "#[test] fn sec_apr_03_in_src() {}",
        ));
        let report = check(&base(found), Some("M2"));
        assert_eq!(report.errors.len(), 1, "{:?}", report.errors);
        assert!(report.errors[0].starts_with("SEC-APR-03 (M2): missing test, I:"));

        // a live test does not satisfy an I tier, and a non-test function satisfies nothing
        let mut found: Vec<Found> = complete()
            .into_iter()
            .filter(|f| !f.name.starts_with("sec_apr_03") && !f.name.starts_with("sec_apr_02"))
            .collect();
        found.extend(tests_dir(
            "crates/daromadar-cli/tests/integration/redteam/apr.rs",
            "mod live { #[tokio::test] async fn sec_apr_03_live() {} }",
        ));
        found.extend(src(
            "crates/zaamin-core/src/redteam/apr.rs",
            "fn sec_apr_02_helper() {}",
        ));
        let report = check(&base(found), Some("M2"));
        assert_eq!(report.errors.len(), 2, "{:?}", report.errors);
    }

    /// rustdoc never collects doctests from `cfg(test)` items, so a `compile_fail` doctest counts only
    /// inside `#[cfg(doctest)] pub mod redteam` (spec 11 §5.1, §10.3 check 3).
    #[test]
    fn a_compile_fail_doctest_outside_a_cfg_doctest_module_does_not_count() {
        let mut found: Vec<Found> = complete()
            .into_iter()
            .filter(|f| !f.name.starts_with("sec_dsp_01"))
            .collect();
        found.extend(package(
            "daromadar-tools",
            &[
                ("lib.rs", "#[cfg(test)]\nmod redteam;\n"),
                ("redteam.rs", DSP_01_DOCTEST),
            ],
        ));
        let report = check(&base(found.clone()), Some("M2"));
        assert_eq!(report.errors.len(), 1, "{:?}", report.errors);
        assert!(
            report.errors[0].starts_with("SEC-DSP-01 (M2): missing test, F/S:"),
            "{:?}",
            report.errors
        );
        // Without --milestone the row is pending; the item still matches its id, so it is no orphan.
        let report = check(&base(found), None);
        assert!(report.errors.is_empty(), "{:?}", report.errors);
        let pending: Vec<&str> = report.pending.iter().map(|p| p.id.as_str()).collect();
        assert_eq!(pending, ["SEC-DSP-01"]);
    }

    #[test]
    fn the_live_tier_of_a_mixed_row_waits_for_m8() {
        let report = check(&base(complete()), Some("M5"));
        assert!(report.errors.is_empty(), "{:?}", report.errors);
        // At M8's close every earlier milestone has closed; then the L tiers of the mixed rows count.
        let all_closed = REDTEAM.replace(
            "[\"M0\", \"M1\"]",
            "[\"M0\", \"M1\", \"M2\", \"M3\", \"M4\", \"M5\", \"M6\", \"M7\"]",
        );
        let report = check(&inputs(SPEC14, SPEC11, &all_closed, complete()), Some("M5"));
        assert!(report.errors.is_empty(), "{:?}", report.errors);
        let report = check(&inputs(SPEC14, SPEC11, &all_closed, complete()), Some("M8"));
        let ids: Vec<&str> = report
            .errors
            .iter()
            .map(|e| e.split(' ').next().unwrap())
            .collect();
        assert_eq!(ids, ["SEC-LEAK-01", "SEC-INJ-02"], "{:?}", report.errors);
        assert!(
            report
                .errors
                .iter()
                .all(|e| e.contains("L: a test in a `live` module"))
        );
        // only rows that are themselves required need their L tier
        let report = check(&base(complete()), None);
        assert!(report.errors.is_empty());
    }

    #[test]
    fn a_suffixed_id_is_its_own_row() {
        let found: Vec<Found> = complete()
            .into_iter()
            .filter(|f| f.name != "sec_inj_02_get")
            .collect();
        let report = check(&base(found), Some("M5"));
        assert_eq!(report.errors.len(), 1, "{:?}", report.errors);
        assert!(
            report.errors[0].starts_with("SEC-INJ-02 (M5)"),
            "sec_inj_02b_… does not satisfy SEC-INJ-02: {:?}",
            report.errors
        );
    }

    #[test]
    fn orphans_fail() {
        let mut found = complete();
        found.extend(src(
            "crates/x/src/redteam/a.rs",
            "#[test] fn sec_zzz_01_unknown() {} fn sec_helper() {} pub struct sec_struct_without_doctest;",
        ));
        let report = check(&base(found), None);
        assert_eq!(report.errors.len(), 2, "{:?}", report.errors);
        assert!(report.errors[0].contains("`sec_zzz_01_unknown` matches no SEC id"));
        assert!(report.errors[1].contains("`sec_helper` matches no SEC id"));
        assert!(report.errors[0].starts_with("crates/x/src/redteam/a.rs:1:"));
    }

    #[test]
    fn uncited_and_undefined_invariants_fail() {
        let spec14 = SPEC14.replace("### INV-11", "### INV-11 x\n### INV-12");
        let report = check(&inputs(&spec14, SPEC11, REDTEAM, complete()), None);
        assert_eq!(report.errors.len(), 1, "{:?}", report.errors);
        assert!(report.errors[0].starts_with("INV-12 is cited by no SEC row"));
        let spec14 = SPEC14.replace("| SEC-DSP-01 | 08 |", "| SEC-DSP-01 | 08, 99 |");
        let report = check(&inputs(&spec14, SPEC11, REDTEAM, complete()), None);
        assert_eq!(report.errors.len(), 1, "{:?}", report.errors);
        assert!(report.errors[0].contains("SEC-DSP-01 cites INV-99"));
    }

    #[test]
    fn placement_and_registry_disagreements_fail() {
        // missing from redteam.toml
        let toml = REDTEAM.replace("[[row]]\nid = \"SEC-DSP-01\"\nmilestone = \"M2\"\n", "");
        let report = check(&inputs(SPEC14, SPEC11, &toml, complete()), None);
        assert_eq!(
            report.errors,
            ["SEC-DSP-01 has no [[row]] in xtask/redteam.toml (check 2)"]
        );
        // placed differently
        let toml = REDTEAM.replace(
            "id = \"SEC-DSP-01\"\nmilestone = \"M2\"",
            "id = \"SEC-DSP-01\"\nmilestone = \"M3\"",
        );
        let report = check(&inputs(SPEC14, SPEC11, &toml, complete()), None);
        assert_eq!(report.errors.len(), 1);
        assert!(report.errors[0].contains("placed at M3 in xtask/redteam.toml but at M2"));
        // unknown id and a duplicate in redteam.toml
        let toml = format!(
            "{REDTEAM}[[row]]\nid = \"SEC-ZZZ-01\"\nmilestone = \"M2\"\n[[row]]\nid = \"SEC-APR-02\"\nmilestone = \"M2\"\n"
        );
        let report = check(&inputs(SPEC14, SPEC11, &toml, complete()), None);
        assert_eq!(report.errors.len(), 2, "{:?}", report.errors);
        assert!(report.errors[0].contains("SEC-ZZZ-01 is in xtask/redteam.toml but"));
        assert!(report.errors[1].contains("SEC-APR-02 appears twice"));
        // not placed in spec 11, or placed but not defined
        let spec11 = SPEC11.replace("; DSP-01", "; DSP-09");
        let report = check(&inputs(SPEC14, &spec11, REDTEAM, complete()), None);
        assert_eq!(report.errors.len(), 2, "{:?}", report.errors);
        assert!(report.errors[0].contains("SEC-DSP-01 is placed at M2 in xtask/redteam.toml but"));
        assert!(report.errors[1].contains("places SEC-DSP-09, which"));
        // parse problems are failures too
        let spec14 = SPEC14.replace("| SEC-DSP-01 | 08 | F |", "| SEC-DSP-01 | 08 | X |");
        let report = check(&inputs(&spec14, SPEC11, REDTEAM, complete()), None);
        assert_eq!(report.errors.len(), 1, "{:?}", report.errors);
    }

    #[test]
    fn pending_lines_detail_the_earliest_milestone_only() {
        let pending = vec![
            Pending {
                id: "SEC-AUD-05".into(),
                milestone: "M4".into(),
                missing: vec![Need::Src],
            },
            Pending {
                id: "SEC-APR-01".into(),
                milestone: "M2".into(),
                missing: vec![Need::Src, Need::Tests],
            },
            Pending {
                id: "SEC-BOX-01".into(),
                milestone: "M5".into(),
                missing: vec![Need::Tests],
            },
            Pending {
                id: "SEC-MEM-01".into(),
                milestone: "M4".into(),
                missing: vec![Need::Src],
            },
        ];
        let lines = pending_lines(&pending);
        assert_eq!(lines.len(), 2, "{lines:?}");
        assert!(lines[0].starts_with("pending SEC-APR-01 (M2): F/S: a test"));
        assert!(lines[0].contains("; I: a test"));
        assert_eq!(lines[1], "pending at later milestones: M4: 2, M5: 1");
        assert!(pending_lines(&[]).is_empty());
    }
}
