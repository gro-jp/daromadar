//! The three inputs of `cargo xtask invariants` (spec 11 §10.3): spec 14's invariant headings and
//! security test catalogue, spec 11 §10.2's placement table, and `xtask/redteam.toml`.
//!
//! Every parser returns what it understood plus a list of problems, so one run reports every problem.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::sync::LazyLock;

use regex::Regex;
use serde::Deserialize;

use crate::probes::registry::is_milestone;

/// The threat model, relative to the workspace root.
pub const SPEC14_PATH: &str = "specs/14-THREAT-MODEL.md";
/// The build plan, whose §10.2 holds the placement table.
pub const SPEC11_PATH: &str = "specs/11-BUILD-PLAN-AND-QUALITY-GATES.md";
/// The placement file.
pub const REDTEAM_PATH: &str = "xtask/redteam.toml";

/// A test tier of spec 14 §10's Tier column.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Tier {
    /// Fast: a test under `crates/*/src/` or `xtask/src/`.
    F,
    /// Slow: same location as `F`.
    S,
    /// Integration: a test under `crates/*/tests/`.
    I,
    /// Live: a test under `crates/*/tests/` inside a `live` module.
    L,
}

impl Tier {
    fn parse(text: &str) -> Option<Tier> {
        match text {
            "F" => Some(Tier::F),
            "S" => Some(Tier::S),
            "I" => Some(Tier::I),
            "L" => Some(Tier::L),
            _ => None,
        }
    }
}

impl fmt::Display for Tier {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let name = match self {
            Tier::F => "F",
            Tier::S => "S",
            Tier::I => "I",
            Tier::L => "L",
        };
        f.write_str(name)
    }
}

/// One row of spec 14 §10's catalogue.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SecRow {
    /// `SEC-<AREA>-<nn>`, optionally with a one-letter suffix (`SEC-INJ-02b`).
    pub id: String,
    /// The invariant numbers of the Inv column.
    pub invariants: Vec<u8>,
    /// The tiers of the Tier column.
    pub tiers: BTreeSet<Tier>,
}

impl SecRow {
    /// The test-name prefix of the row: the lowercase id with `-` replaced by `_` (`sec_apr_03`).
    pub fn prefix(&self) -> String {
        test_prefix(&self.id)
    }

    /// Whether the row lists the live tier together with another one (a mixed row, whose L tier is
    /// required only at M8).
    pub fn is_mixed_live(&self) -> bool {
        self.tiers.contains(&Tier::L) && self.tiers.len() > 1
    }
}

/// The test-name prefix of a SEC id (`SEC-INJ-02b` → `sec_inj_02b`).
pub fn test_prefix(id: &str) -> String {
    id.to_ascii_lowercase().replace('-', "_")
}

/// Whether `name` is a test of the row with prefix `prefix`: equal to it, or starting with it followed
/// by `_` (so `sec_inj_02b_x` counts for SEC-INJ-02b and never for SEC-INJ-02).
pub fn name_matches(name: &str, prefix: &str) -> bool {
    name == prefix
        || name
            .strip_prefix(prefix)
            .is_some_and(|rest| rest.starts_with('_'))
}

/// Spec 14's invariants and catalogue.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ThreatModel {
    /// The `INV-NN` numbers of the `### INV-NN` headings, in order.
    pub invariants: Vec<u8>,
    /// The catalogue rows, in order.
    pub rows: Vec<SecRow>,
}

static INV_HEADING: LazyLock<Regex> = LazyLock::new(|| {
    #[allow(clippy::expect_used)]
    Regex::new(r"^### INV-(\d{2})\b").expect("valid regex")
});
static SEC_ROW: LazyLock<Regex> = LazyLock::new(|| {
    #[allow(clippy::expect_used)]
    Regex::new(r"^\|\s*(SEC-[A-Z]+-\d{2}[a-z]?)\s*\|([^|]*)\|([^|]*)\|").expect("valid regex")
});
static SEC_ID: LazyLock<Regex> = LazyLock::new(|| {
    #[allow(clippy::expect_used)]
    Regex::new(r"^SEC-[A-Z]+-\d{2}[a-z]?$").expect("valid regex")
});

/// Parses spec 14: the `### INV-NN` headings and the `| SEC-<AREA>-<nn> | <Inv> | <Tier> | …` rows.
/// Problems: a row whose Inv or Tier column does not parse, an id defined twice.
pub fn parse_threat_model(text: &str) -> (ThreatModel, Vec<String>) {
    let mut tm = ThreatModel::default();
    let mut problems = Vec::new();
    let mut seen = BTreeSet::new();
    for (n, line) in text.lines().enumerate() {
        let lineno = n + 1;
        if let Some(c) = INV_HEADING.captures(line) {
            if let Ok(num) = c[1].parse::<u8>() {
                tm.invariants.push(num);
            }
            continue;
        }
        let Some(c) = SEC_ROW.captures(line) else {
            continue;
        };
        let id = c[1].to_owned();
        let mut invariants = Vec::new();
        for part in c[2].split(',').map(str::trim) {
            match (part.len(), part.parse::<u8>()) {
                (2, Ok(num)) => invariants.push(num),
                _ => problems.push(format!(
                    "{SPEC14_PATH}:{lineno}: {id}: Inv column entry `{part}` is not a two-digit invariant number"
                )),
            }
        }
        let mut tiers = BTreeSet::new();
        for part in c[3].split(',').map(str::trim) {
            match Tier::parse(part) {
                Some(t) => {
                    tiers.insert(t);
                }
                None => problems.push(format!(
                    "{SPEC14_PATH}:{lineno}: {id}: Tier column entry `{part}` is not one of F, S, I, L"
                )),
            }
        }
        if !seen.insert(id.clone()) {
            problems.push(format!(
                "{SPEC14_PATH}:{lineno}: {id} is defined twice in spec 14"
            ));
            continue;
        }
        tm.rows.push(SecRow {
            id,
            invariants,
            tiers,
        });
    }
    (tm, problems)
}

/// The rank of a placement milestone (`M0` … `M8` → 0 … 8).
pub fn milestone_rank(milestone: &str) -> Option<u8> {
    let digit = milestone.strip_prefix('M')?;
    match digit.parse::<u8>() {
        Ok(n) if n <= 8 && digit.len() == 1 => Some(n),
        _ => None,
    }
}

static PLACEMENT_ROW: LazyLock<Regex> = LazyLock::new(|| {
    #[allow(clippy::expect_used)]
    Regex::new(r"^\|\s*(M\d)\s*\|(.*)\|\s*$").expect("valid regex")
});
static ID_TOKEN: LazyLock<Regex> = LazyLock::new(|| {
    #[allow(clippy::expect_used)]
    Regex::new(r"(?:^|[^A-Za-z0-9])\+?([A-Z]+)-(\d{2}[a-z]?)(?:\s*(?:…|\.\.\.)\s*(\d{2}))?\b")
        .expect("valid regex")
});
static NUMBER_TOKEN: LazyLock<Regex> = LazyLock::new(|| {
    #[allow(clippy::expect_used)]
    Regex::new(r"^\+?(\d{2}[a-z]?)(?:\s*(?:…|\.\.\.)\s*(\d{2}))?$").expect("valid regex")
});

/// Parses spec 11 §10.2's placement table into id → milestone.
///
/// Each cell lists ids as `AREA-nn`, ranges `AREA-nn … mm`, and bare numbers continuing the last area
/// (`DSP-01 … 03, 05`), separated by `,` and `;`; text in parentheses is a note and is ignored, and so are
/// words without an id (`every L row re-run for every provider`). An id named in several rows is placed
/// at the earliest: a row split by provider is placed at its first milestone, and M8's "the L tier of …"
/// only repeats rows placed earlier (spec 11 §10.2).
pub fn parse_placement(spec11: &str) -> (BTreeMap<String, String>, Vec<String>) {
    let mut placement: BTreeMap<String, String> = BTreeMap::new();
    let mut problems = Vec::new();
    let mut in_section = false;
    let mut rows = 0;
    for (n, line) in spec11.lines().enumerate() {
        if line.starts_with("### 10.2 ") {
            in_section = true;
            continue;
        }
        if in_section && (line.starts_with("### ") || line.starts_with("## ")) {
            break;
        }
        if !in_section {
            continue;
        }
        let Some(c) = PLACEMENT_ROW.captures(line) else {
            continue;
        };
        rows += 1;
        let milestone = c[1].to_owned();
        let Some(rank) = milestone_rank(&milestone) else {
            problems.push(format!(
                "{SPEC11_PATH}:{}: `{milestone}` is not a milestone",
                n + 1
            ));
            continue;
        };
        for id in cell_ids(&c[2], n + 1, &mut problems) {
            let earlier = placement
                .get(&id)
                .and_then(|m| milestone_rank(m))
                .is_some_and(|r| r <= rank);
            if !earlier {
                placement.insert(id, milestone.clone());
            }
        }
    }
    if rows == 0 {
        problems.push(format!(
            "{SPEC11_PATH}: no placement table found under `### 10.2`"
        ));
    }
    (placement, problems)
}

/// The SEC ids named in one placement cell.
fn cell_ids(cell: &str, lineno: usize, problems: &mut Vec<String>) -> Vec<String> {
    let mut ids = Vec::new();
    for segment in strip_parentheses(cell).split(';') {
        let mut area: Option<String> = None;
        for token in segment.split(',').map(str::trim) {
            let (start, end) = if let Some(c) = ID_TOKEN.captures(token) {
                area = Some(c[1].to_owned());
                (c[2].to_owned(), c.get(3).map(|m| m.as_str().to_owned()))
            } else if let Some(c) = NUMBER_TOKEN.captures(token) {
                if area.is_none() {
                    problems.push(format!(
                        "{SPEC11_PATH}:{lineno}: `{token}` has no area before it"
                    ));
                    continue;
                }
                (c[1].to_owned(), c.get(2).map(|m| m.as_str().to_owned()))
            } else {
                continue;
            };
            let Some(area) = area.as_deref() else {
                continue;
            };
            match expand(&start, end.as_deref()) {
                Some(nums) => ids.extend(nums.into_iter().map(|n| format!("SEC-{area}-{n}"))),
                None => problems.push(format!(
                    "{SPEC11_PATH}:{lineno}: `{token}` is not a valid id range"
                )),
            }
        }
    }
    ids
}

/// `start` alone, or the numbers `start` … `end` (two digits each, no suffix in a range).
fn expand(start: &str, end: Option<&str>) -> Option<Vec<String>> {
    let Some(end) = end else {
        return Some(vec![start.to_owned()]);
    };
    let (a, b) = (start.parse::<u8>().ok()?, end.parse::<u8>().ok()?);
    (a <= b).then(|| (a..=b).map(|n| format!("{n:02}")).collect())
}

/// `text` without parenthesised notes (nesting allowed).
fn strip_parentheses(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut depth = 0usize;
    for c in text.chars() {
        match c {
            '(' => depth += 1,
            ')' => depth = depth.saturating_sub(1),
            _ if depth == 0 => out.push(c),
            _ => {}
        }
    }
    out
}

/// One `[[row]]` of `xtask/redteam.toml`.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RedteamRow {
    /// The SEC id.
    pub id: String,
    /// The milestone whose close must pass it.
    pub milestone: String,
}

/// `xtask/redteam.toml`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Redteam {
    /// The milestones closed so far.
    pub closed: Vec<String>,
    /// One row per SEC id.
    #[serde(default)]
    pub row: Vec<RedteamRow>,
}

/// Parses `xtask/redteam.toml`. Problems: an id that is not a SEC id, a milestone that is not `M0` …
/// `M8`, a `closed` entry that is not a milestone.
///
/// # Errors
///
/// When the file is not valid TOML of this shape.
pub fn parse_redteam(text: &str) -> anyhow::Result<(Redteam, Vec<String>)> {
    let redteam: Redteam =
        toml::from_str(text).map_err(|e| anyhow::anyhow!("{REDTEAM_PATH}: {}", e.message()))?;
    let mut problems = Vec::new();
    for closed in &redteam.closed {
        if !is_milestone(closed) {
            problems.push(format!(
                "{REDTEAM_PATH}: closed = `{closed}` is not a milestone (P, M0 … M8)"
            ));
        }
    }
    for row in &redteam.row {
        if !SEC_ID.is_match(&row.id) {
            problems.push(format!("{REDTEAM_PATH}: `{}` is not a SEC id", row.id));
        }
        if milestone_rank(&row.milestone).is_none() {
            problems.push(format!(
                "{REDTEAM_PATH}: {}: milestone `{}` is not M0 … M8",
                row.id, row.milestone
            ));
        }
    }
    Ok((redteam, problems))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn threat_model_rows_and_headings() {
        let text = "### INV-01 One\n### INV-02 Two\n## 10. Catalogue\n| ID | Inv | Tier | x |\n\
                    |---|---|---|---|\n| SEC-APR-03 | 08 | I | a | b |\n| SEC-INJ-02b | 11 | F, I | a | b |\n\
                    | SEC-LEAK-01 | 01, 02 | I, L | a | b |\n| SEC-X-01 | 1 | Q | a |\n| SEC-APR-03 | 08 | F | a |\n\
                    | M2 | DSP-01 |\n";
        let (tm, problems) = parse_threat_model(text);
        assert_eq!(tm.invariants, [1, 2]);
        let ids: Vec<&str> = tm.rows.iter().map(|r| r.id.as_str()).collect();
        assert_eq!(
            ids,
            ["SEC-APR-03", "SEC-INJ-02b", "SEC-LEAK-01", "SEC-X-01"]
        );
        assert_eq!(tm.rows[2].invariants, [1, 2]);
        assert_eq!(
            tm.rows[1].tiers,
            BTreeSet::from([Tier::F, Tier::I]),
            "a suffixed id parses"
        );
        assert!(tm.rows[2].is_mixed_live() && !tm.rows[0].is_mixed_live());
        assert_eq!(tm.rows[1].prefix(), "sec_inj_02b");
        assert_eq!(problems.len(), 3, "{problems:?}");
        assert!(problems[0].contains("Inv column entry `1`"));
        assert!(problems[1].contains("Tier column entry `Q`"));
        assert!(problems[2].contains("SEC-APR-03 is defined twice"));
    }

    #[test]
    fn name_matching() {
        assert!(name_matches("sec_apr_03", "sec_apr_03"));
        assert!(name_matches("sec_apr_03_restart", "sec_apr_03"));
        assert!(!name_matches("sec_apr_030", "sec_apr_03"));
        assert!(name_matches("sec_inj_02b_x", "sec_inj_02b"));
        assert!(!name_matches("sec_inj_02b_x", "sec_inj_02"));
        assert_eq!(test_prefix("SEC-INJ-02b"), "sec_inj_02b");
    }

    #[test]
    fn placement_cells() {
        let text = "### 10.2 Placement\n\n| milestone | rows |\n|---|---|\n\
            | M2 | DSP-01 … 03, 05; LOCK-01, 13 (Claude; LOCK-12 is L); VND-01 … 03 (Claude); INJ-09 (F) |\n\
            | M5 | INJ-01 … 03 (I), 02b, 07; LEAK-01 (I) |\n\
            | M6 | VND-01 … 03 (Codex, agy), 04 |\n\
            | M8 | INJ-10 (L, live corpus); the L tier of LEAK-01, INJ-02 … 03, INJ-09; every L row re-run |\n\
            \n### 10.3 Next\n| M7 | APR-99 |\n";
        let (p, problems) = parse_placement(text);
        assert!(problems.is_empty(), "{problems:?}");
        let at = |id: &str| p.get(id).map(String::as_str);
        for id in [
            "SEC-DSP-01",
            "SEC-DSP-02",
            "SEC-DSP-03",
            "SEC-DSP-05",
            "SEC-LOCK-13",
        ] {
            assert_eq!(at(id), Some("M2"), "{id}");
        }
        assert_eq!(at("SEC-DSP-04"), None);
        assert_eq!(
            at("SEC-LOCK-12"),
            None,
            "notes in parentheses are not placements"
        );
        assert_eq!(
            at("SEC-VND-02"),
            Some("M2"),
            "split rows go to their first milestone"
        );
        assert_eq!(at("SEC-VND-04"), Some("M6"));
        assert_eq!(at("SEC-INJ-02b"), Some("M5"));
        assert_eq!(at("SEC-INJ-07"), Some("M5"));
        assert_eq!(
            at("SEC-LEAK-01"),
            Some("M5"),
            "M8's L tier note does not move it"
        );
        assert_eq!(at("SEC-INJ-09"), Some("M2"));
        assert_eq!(at("SEC-INJ-10"), Some("M8"));
        assert_eq!(at("SEC-APR-99"), None, "rows after the section are ignored");
    }

    #[test]
    fn placement_problems() {
        let (_, problems) = parse_placement("no table here");
        assert!(problems[0].contains("no placement table"));
        let text = "### 10.2 Placement\n| M2 | 05, DSP-03 … 01; INJ-02b … 04 |\n| M9 | DSP-01 |\n";
        let (p, problems) = parse_placement(text);
        assert_eq!(problems.len(), 4, "{problems:?}");
        assert!(problems[0].contains("`05` has no area"));
        assert!(problems[1].contains("`DSP-03 … 01`"));
        assert!(problems[2].contains("`INJ-02b … 04`"));
        assert!(problems[3].contains("`M9` is not a milestone"));
        assert!(p.is_empty());
    }

    #[test]
    fn redteam_file() {
        let (r, problems) = parse_redteam(
            "closed = [\"M0\", \"P\", \"m2-slice\"]\n[[row]]\nid = \"SEC-APR-03\"\nmilestone = \"M2\"\n\
             [[row]]\nid = \"APR-04\"\nmilestone = \"M9\"\n",
        )
        .unwrap();
        assert_eq!(r.closed, ["M0", "P", "m2-slice"]);
        assert_eq!(r.row.len(), 2);
        assert_eq!(problems.len(), 3, "{problems:?}");
        assert!(problems[0].contains("`m2-slice` is not a milestone"));
        assert!(problems[1].contains("`APR-04` is not a SEC id"));
        assert!(problems[2].contains("milestone `M9`"));
        assert!(parse_redteam("closed = []\n[[row]]\nid = \"SEC-A-01\"\nextra = 1\n").is_err());
        assert_eq!(milestone_rank("M8"), Some(8));
        assert_eq!(milestone_rank("M10"), None);
        assert_eq!(milestone_rank("P"), None);
    }
}
