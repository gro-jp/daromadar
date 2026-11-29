//! Fixture-driven tests of R1–R12 (spec 00 §Tests, spec 11 §3.1 Exit and §Tests).
//!
//! Each file in `xtask/testdata/dag/graphs/` holds named cases. A case describes a small synthetic workspace
//! (members with their declared dependencies and features, optional manifest and crate-root text), zero or
//! more resolved graphs, the recorded `cargo tree` output the per-package checks will ask for, and the rule
//! ids it must produce: `expect` (errors) and `warnings` (`warning (unified-only)`), compared as sets, so a
//! case also proves that no other rule fires. `contains` lists text that must appear in the printed lines.
//!
//! Defaults keep fixtures short: a member without `manifest` gets a conforming manifest, without `roots` a
//! conforming `src/lib.rs`, without `license` `MIT OR Apache-2.0`, and `publishable` follows R10 (false for
//! `daromadar-*` and `xtask`). A case without `deny_toml` / `clippy_toml` uses the repository's files;
//! `null` means the file is missing. Graph packages default to version `1.0.0` (members `0.0.0`) and are
//! created from the edge list when not listed.

mod redteam;

use std::collections::{BTreeMap, BTreeSet};

use anyhow::{Context, anyhow};
use serde::{Deserialize, Deserializer};

use super::{ADAPTERS, ALLOWED_DEPS, CORE_SET, Kind, LICENSE};
use crate::dag::check;
use crate::dag::load::{parse_tree_packages, parse_tree_parents};
use crate::dag::model::{
    DeclaredDep, Edge, EdgeKind, Graph, KindSet, Member, Package, SourceFile, TreeEdges,
    TreePackage, TreeSource, Workspace,
};
use crate::dag::report::{Report, Severity};
use crate::dag::rules::{self, check_crate_map, deny_content_problems};

/// The repository's `deny.toml` and `clippy.toml`, the defaults of every case.
pub(super) const REPO_DENY: &str = include_str!("../../../../../deny.toml");
pub(super) const REPO_CLIPPY: &str = include_str!("../../../../../clippy.toml");
const REPO_MANIFEST: &str = include_str!("../../../../../Cargo.toml");

pub(super) const R01: &str = include_str!("../../../../testdata/dag/graphs/r01-allowed-edges.json");
pub(super) const R02: &str =
    include_str!("../../../../testdata/dag/graphs/r02-core-io-closure.json");
pub(super) const R03: &str =
    include_str!("../../../../testdata/dag/graphs/r03-core-tokio-features.json");
pub(super) const R04_R06: &str =
    include_str!("../../../../testdata/dag/graphs/r04-r06-declarers.json");
pub(super) const R07: &str = include_str!("../../../../testdata/dag/graphs/r07-native-build.json");
pub(super) const R08: &str = include_str!("../../../../testdata/dag/graphs/r08-test-features.json");
pub(super) const R09: &str =
    include_str!("../../../../testdata/dag/graphs/r09-arbitrary-precision.json");
pub(super) const R10: &str = include_str!("../../../../testdata/dag/graphs/r10-manifests.json");
pub(super) const R11: &str =
    include_str!("../../../../testdata/dag/graphs/r11-deny-exceptions.json");
pub(super) const R12: &str =
    include_str!("../../../../testdata/dag/graphs/r12-dispatcher-only.json");
pub(super) const SEC_VLT_09: &str =
    include_str!("../../../../testdata/dag/graphs/redteam-sec-vlt-09.json");

const DEFAULT_TARGET: &str = "x86_64-apple-darwin";

#[derive(Debug, Deserialize)]
struct FixtureFile {
    cases: Vec<Case>,
}

/// `Some(None)` for an explicit `null`, `Some(Some(text))` for a string, `None` (via `default`) when absent.
fn explicit<'de, D: Deserializer<'de>>(d: D) -> Result<Option<Option<String>>, D::Error> {
    Option::<String>::deserialize(d).map(Some)
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Case {
    pub(super) name: String,
    #[serde(default)]
    expect: Vec<String>,
    #[serde(default)]
    warnings: Vec<String>,
    #[serde(default)]
    contains: Vec<String>,
    #[serde(default)]
    members: Vec<FixtureMember>,
    #[serde(default)]
    graphs: Vec<FixtureGraph>,
    #[serde(default)]
    trees: Vec<FixtureTree>,
    #[serde(default)]
    parents: Vec<FixtureParents>,
    #[serde(default)]
    files: Vec<SourceFile>,
    #[serde(default, deserialize_with = "explicit")]
    deny_toml: Option<Option<String>>,
    #[serde(default, deserialize_with = "explicit")]
    clippy_toml: Option<Option<String>>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct FixtureMember {
    name: String,
    #[serde(default)]
    license: Option<String>,
    #[serde(default)]
    publishable: Option<bool>,
    #[serde(default)]
    deps: Vec<DeclaredDep>,
    #[serde(default)]
    features: BTreeMap<String, Vec<String>>,
    #[serde(default)]
    manifest: Option<String>,
    #[serde(default)]
    roots: Option<Vec<SourceFile>>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct FixturePackage {
    name: String,
    #[serde(default)]
    version: Option<String>,
    #[serde(default)]
    features: Vec<String>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct FixtureGraph {
    #[serde(default)]
    target: Option<String>,
    #[serde(default)]
    packages: Vec<FixturePackage>,
    /// `[from, to, kind]`; a package is `name` or `name@version`.
    #[serde(default)]
    edges: Vec<(String, String, EdgeKind)>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct FixtureTree {
    #[serde(rename = "crate")]
    krate: String,
    #[serde(default)]
    target: Option<String>,
    edges: String,
    output: String,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct FixtureParents {
    #[serde(rename = "crate")]
    krate: String,
    #[serde(default)]
    target: Option<String>,
    /// `name@version`.
    of: String,
    output: String,
}

/// A conforming manifest for `name` (R10).
fn default_manifest(name: &str) -> String {
    format!(
        "[package]\nname = \"{name}\"\nversion.workspace = true\nedition.workspace = true\nrust-version.workspace = \
         true\nlicense.workspace = true\n\n[lints]\nworkspace = true\n"
    )
}

/// Where a member lives in the repository.
fn crate_dir(name: &str) -> String {
    if name == "xtask" {
        "xtask".to_owned()
    } else {
        format!("crates/{name}")
    }
}

fn member(m: &FixtureMember) -> Member {
    let dir = crate_dir(&m.name);
    Member {
        name: m.name.clone(),
        license: Some(m.license.clone().unwrap_or_else(|| LICENSE.to_owned())),
        publishable: m
            .publishable
            .unwrap_or(!(m.name.starts_with("daromadar-") || m.name == "xtask")),
        deps: m.deps.clone(),
        features: m.features.clone(),
        manifest_path: format!("{dir}/Cargo.toml"),
        manifest_text: m
            .manifest
            .clone()
            .unwrap_or_else(|| default_manifest(&m.name)),
        roots: m.roots.clone().unwrap_or_else(|| {
            vec![SourceFile {
                path: format!("{dir}/src/lib.rs"),
                text: format!("//! The {} crate.\n#![forbid(unsafe_code)]\n", m.name),
            }]
        }),
    }
}

fn workspace(case: &Case) -> Workspace {
    let text = |value: &Option<Option<String>>, repo: &str| match value {
        None => Some(repo.to_owned()),
        Some(explicit) => explicit.clone(),
    };
    Workspace {
        members: case.members.iter().map(member).collect(),
        registry_scan: case
            .files
            .iter()
            .filter(|f| f.text.contains(rules::text::REGISTRY_CALL))
            .cloned()
            .collect(),
        deny_toml: text(&case.deny_toml, REPO_DENY),
        clippy_toml: text(&case.clippy_toml, REPO_CLIPPY),
    }
}

fn graph(case: &Case, g: &FixtureGraph) -> anyhow::Result<Graph> {
    let members: BTreeSet<&str> = case.members.iter().map(|m| m.name.as_str()).collect();
    let mut packages: Vec<Package> = Vec::new();
    let add = |packages: &mut Vec<Package>,
               name: &str,
               version: Option<&str>,
               features: &[String]|
     -> usize {
        let member = members.contains(name);
        let version = version.map_or_else(
            || if member { "0.0.0" } else { "1.0.0" }.to_owned(),
            str::to_owned,
        );
        if let Some(i) = packages
            .iter()
            .position(|p| p.name == name && p.version == version)
        {
            return i;
        }
        packages.push(Package {
            name: name.to_owned(),
            version,
            features: features.iter().cloned().collect(),
            member,
        });
        packages.len() - 1
    };
    for p in &g.packages {
        add(&mut packages, &p.name, p.version.as_deref(), &p.features);
    }
    for name in &members {
        if !packages.iter().any(|p| p.name == *name) {
            add(&mut packages, name, None, &[]);
        }
    }
    let resolve = |packages: &mut Vec<Package>, spec: &str| -> usize {
        let (name, version) = match spec.split_once('@') {
            Some((n, v)) => (n, Some(v)),
            None => (spec, None),
        };
        match version {
            Some(v) => add(packages, name, Some(v), &[]),
            None => packages
                .iter()
                .position(|p| p.name == name)
                .unwrap_or_else(|| add(packages, name, None, &[])),
        }
    };
    let mut edges: Vec<(usize, usize, EdgeKind)> = Vec::new();
    for (from, to, kind) in &g.edges {
        let from = resolve(&mut packages, from);
        let to = resolve(&mut packages, to);
        edges.push((from, to, *kind));
    }
    let mut adjacency: Vec<Vec<Edge>> = vec![Vec::new(); packages.len()];
    for (from, to, kind) in edges {
        let list = adjacency
            .get_mut(from)
            .context("edge source out of range")?;
        match list.iter_mut().find(|e| e.to == to) {
            Some(edge) => edge.kinds.insert(kind),
            None => list.push(Edge {
                to,
                kinds: KindSet::of(kind),
            }),
        }
    }
    Ok(Graph {
        target: g
            .target
            .clone()
            .unwrap_or_else(|| DEFAULT_TARGET.to_owned()),
        packages,
        edges: adjacency,
    })
}

/// Replays recorded `cargo tree` output; asking for a recording the case lacks is an error, so every
/// per-package call a rule makes is visible in the fixture.
struct Recorded<'a> {
    case: &'a Case,
}

impl TreeSource for Recorded<'_> {
    fn packages(
        &mut self,
        krate: &str,
        target: &str,
        edges: TreeEdges,
    ) -> anyhow::Result<Vec<TreePackage>> {
        let tree = self
            .case
            .trees
            .iter()
            .find(|t| {
                t.krate == krate
                    && t.target.as_deref().unwrap_or(DEFAULT_TARGET) == target
                    && t.edges == edges.as_arg()
            })
            .ok_or_else(|| {
                anyhow!(
                    "case `{}` has no recorded cargo tree for {krate} [{target}] --edges {}",
                    self.case.name,
                    edges.as_arg()
                )
            })?;
        parse_tree_packages(&tree.output)
    }

    fn parents(
        &mut self,
        krate: &str,
        target: &str,
        name: &str,
        version: &str,
    ) -> anyhow::Result<Vec<String>> {
        let of = format!("{name}@{version}");
        let recorded = self
            .case
            .parents
            .iter()
            .find(|p| {
                p.krate == krate
                    && p.target.as_deref().unwrap_or(DEFAULT_TARGET) == target
                    && p.of == of
            })
            .ok_or_else(|| {
                anyhow!(
                    "case `{}` has no recorded cargo tree -i {of} for {krate} [{target}]",
                    self.case.name
                )
            })?;
        Ok(parse_tree_parents(&recorded.output))
    }
}

/// Parses a fixture file.
pub(super) fn cases(text: &str) -> Vec<Case> {
    let file: FixtureFile = serde_json::from_str(text).expect("fixture file parses");
    file.cases
}

/// Runs every rule on one case (without the crate-map check, since fixtures hold a few members only).
pub(super) fn run_case(case: &Case) -> Report {
    let ws = workspace(case);
    let graphs: Vec<Graph> = case
        .graphs
        .iter()
        .map(|g| graph(case, g).expect("fixture graph builds"))
        .collect();
    let mut trees = Recorded { case };
    check(&ws, &graphs, &mut trees, false).unwrap_or_else(|e| panic!("case `{}`: {e:#}", case.name))
}

fn rule_set(report: &Report, severity: Severity) -> BTreeSet<String> {
    report
        .sorted()
        .iter()
        .filter(|v| v.severity == severity)
        .map(|v| v.rule.to_owned())
        .collect()
}

/// Asserts a case's expectations.
pub(super) fn assert_case(case: &Case) -> Report {
    let report = run_case(case);
    let lines = report.lines().join("\n");
    let expect: BTreeSet<String> = case.expect.iter().cloned().collect();
    let warnings: BTreeSet<String> = case.warnings.iter().cloned().collect();
    assert_eq!(
        rule_set(&report, Severity::Error),
        expect,
        "case `{}` errors:\n{lines}",
        case.name
    );
    assert_eq!(
        rule_set(&report, Severity::Warning),
        warnings,
        "case `{}` warnings:\n{lines}",
        case.name
    );
    for needle in &case.contains {
        assert!(
            lines.contains(needle.as_str()),
            "case `{}`: output lacks `{needle}`:\n{lines}",
            case.name
        );
    }
    report
}

/// Asserts every case of a fixture file and that it has at least one passing and one failing case.
fn assert_file(text: &str) {
    let all = cases(text);
    assert!(
        all.iter().any(|c| c.expect.is_empty()),
        "fixture file needs a passing case"
    );
    assert!(
        all.iter().any(|c| !c.expect.is_empty()),
        "fixture file needs a failing case"
    );
    for case in &all {
        assert_case(case);
    }
}

/// The case named `name` of a fixture file.
pub(super) fn case_named(text: &str, name: &str) -> Case {
    cases(text)
        .into_iter()
        .find(|c| c.name == name)
        .unwrap_or_else(|| panic!("no fixture case `{name}`"))
}

#[test]
fn r01_allowed_workspace_edges() {
    assert_file(R01);
}

#[test]
fn r02_core_io_closure() {
    assert_file(R02);
}

#[test]
fn r03_core_tokio_features() {
    assert_file(R03);
}

#[test]
fn r04_r05_r06_declarers() {
    let all = cases(R04_R06);
    for rule in ["R4", "R5", "R6"] {
        let prefix = format!("{rule}:");
        let mine: Vec<&Case> = all.iter().filter(|c| c.name.starts_with(&prefix)).collect();
        assert!(
            mine.iter().any(|c| c.expect.is_empty()),
            "{rule} needs a passing case"
        );
        assert!(
            mine.iter().any(|c| c.expect.contains(&rule.to_owned())),
            "{rule} needs a failing case"
        );
    }
    assert_file(R04_R06);
}

#[test]
fn r07_native_build_edges() {
    assert_file(R07);
}

#[test]
fn r08_test_features_stay_off_shipped_builds() {
    assert_file(R08);
}

#[test]
fn r09_serde_json_arbitrary_precision() {
    assert_file(R09);
}

#[test]
fn r10_manifests_and_crate_roots() {
    assert_file(R10);
}

#[test]
fn r11_deny_toml_licence_exceptions() {
    assert_file(R11);
}

#[test]
fn r12_dispatcher_only() {
    assert_file(R12);
}

#[test]
fn unified_only_hit_is_a_warning_and_does_not_fail() {
    let case = case_named(
        R02,
        "unified-only hit not confirmed by per-package resolution is a warning and passes",
    );
    let report = assert_case(&case);
    assert_eq!(report.error_count(), 0);
    assert_eq!(report.warning_count(), 1);
}

/// R2 re-checks a name the normal pass left unconfirmed: the dev pass confirms it as an error, and a name
/// neither pass confirms is one warning, not one per pass.
#[test]
fn unified_only_normal_hit_is_rechecked_in_the_dev_closure() {
    let confirmed = assert_case(&case_named(
        R02,
        "unified-only normal hit does not hide a confirmed dev hit",
    ));
    assert_eq!((confirmed.error_count(), confirmed.warning_count()), (1, 1));
    let unconfirmed = assert_case(&case_named(
        R02,
        "unified-only reqwest in a core's normal and dev closure is one warning",
    ));
    assert_eq!(
        (unconfirmed.error_count(), unconfirmed.warning_count()),
        (0, 1)
    );
}

#[test]
fn a_missing_recording_is_an_error_not_a_pass() {
    let mut case = case_named(
        R02,
        "reqwest in a core's normal closure fails, with the shortest path",
    );
    case.trees.clear();
    let ws = workspace(&case);
    let graphs = vec![graph(&case, &case.graphs[0]).unwrap()];
    let mut trees = Recorded { case: &case };
    let err = check(&ws, &graphs, &mut trees, false).unwrap_err();
    assert!(err.to_string().contains("no recorded cargo tree"));
}

fn full_workspace() -> Workspace {
    Workspace {
        members: ALLOWED_DEPS
            .iter()
            .map(|r| {
                member(&FixtureMember {
                    name: r.name.to_owned(),
                    license: None,
                    publishable: None,
                    deps: Vec::new(),
                    features: BTreeMap::new(),
                    manifest: None,
                    roots: None,
                })
            })
            .collect(),
        registry_scan: Vec::new(),
        deny_toml: Some(REPO_DENY.to_owned()),
        clippy_toml: Some(REPO_CLIPPY.to_owned()),
    }
}

#[test]
fn crate_map_matches_a_complete_member_list() {
    let ws = full_workspace();
    assert!(check_crate_map(&ws).is_empty());
    assert!(rules::check_declared(&ws).is_empty());
}

#[test]
fn crate_map_detects_missing_and_unknown_members() {
    let mut ws = full_workspace();
    ws.members.retain(|m| m.name != "daromadar-relay");
    let mut extra = ws.members[0].clone();
    extra.name = "daromadar-channels".to_owned();
    ws.members.push(extra);
    let found = check_crate_map(&ws);
    let mut crates: Vec<&str> = found.iter().map(|v| v.krate.as_str()).collect();
    // Each problem is reported once against `CRATES` and once against the spec 00 §2 rows.
    assert_eq!(crates.len(), 4);
    crates.sort_unstable();
    crates.dedup();
    assert_eq!(crates, ["daromadar-channels", "daromadar-relay"]);
    assert!(found.iter().all(|v| v.rule == "MAP"));
}

/// `CRATES` (xtask/src/crates.rs) must name every member once with its spec 00 §2 kind (spec 11 §6.2).
#[test]
fn crate_table_mismatches_fail_the_map_check() {
    use crate::crates::{CRATES, CrateEntry, Kind};
    let ws = full_workspace();
    assert!(super::declared::check_crate_table(&ws, CRATES).is_empty());

    let mut wrong_kind: Vec<CrateEntry> = CRATES.to_vec();
    wrong_kind[0].kind = Kind::Lib; // zaamin-core is core in spec 00 §2
    let found = super::declared::check_crate_table(&ws, &wrong_kind);
    assert_eq!(found.len(), 1);
    assert_eq!(
        (found[0].rule, found[0].krate.as_str()),
        ("MAP", "zaamin-core")
    );
    assert!(found[0].message.contains("kind"), "{}", found[0].message);

    let mut missing_and_extra: Vec<CrateEntry> = CRATES.to_vec();
    missing_and_extra.retain(|e| e.name != "daromadar-relay");
    let mut extra = CRATES[0];
    extra.name = "daromadar-channels";
    missing_and_extra.push(extra);
    let found = super::declared::check_crate_table(&ws, &missing_and_extra);
    let crates: Vec<&str> = found.iter().map(|v| v.krate.as_str()).collect();
    // the relay member is missing from the table; the extra entry is neither a member nor a row
    assert_eq!(
        crates,
        [
            "daromadar-relay",
            "daromadar-channels",
            "daromadar-channels"
        ]
    );
}

/// The member list of the root `Cargo.toml` (spec 00 §4) equals spec 00 §2's crate map, in row order.
#[test]
fn crate_map_equals_the_root_manifest_members() {
    let manifest: toml::Table = toml::from_str(REPO_MANIFEST).unwrap();
    let members: Vec<String> = manifest["workspace"]["members"]
        .as_array()
        .unwrap()
        .iter()
        .map(|m| m.as_str().unwrap().rsplit('/').next().unwrap().to_owned())
        .collect();
    let rows: Vec<&str> = ALLOWED_DEPS.iter().map(|r| r.name).collect();
    assert_eq!(members, rows);
}

/// The derived tables agree with the kinds of spec 00 §2 (spec 11 §6.2: the core, core-ish and pure rows are
/// the set R2/R3 check), and rows are numbered 1–33 in order.
#[test]
fn derived_tables_agree_with_the_kinds() {
    let core: Vec<&str> = ALLOWED_DEPS
        .iter()
        .filter(|r| matches!(r.kind, Kind::Core | Kind::CoreIsh | Kind::Pure))
        .map(|r| r.name)
        .collect();
    assert_eq!(core, CORE_SET);
    let adapters: Vec<&str> = ALLOWED_DEPS
        .iter()
        .filter(|r| r.kind == Kind::Adapter)
        .map(|r| r.name)
        .collect();
    assert_eq!(adapters, ADAPTERS);
    for (i, r) in ALLOWED_DEPS.iter().enumerate() {
        assert_eq!(usize::from(r.row), i + 1, "{}", r.name);
    }
    let binaries: Vec<&str> = ALLOWED_DEPS
        .iter()
        .filter(|r| r.kind == Kind::Binary)
        .map(|r| r.name)
        .collect();
    assert_eq!(
        binaries,
        ["tijori-cli", "daromadar-relay", "daromadar-cli", "xtask"]
    );
}

/// Spec 11 §3.1 Exit: `deny.toml` contains every required deny entry, and the licence allowlist equals brief
/// §11 (CLAUDE.md §1.1) exactly.
#[test]
fn repository_deny_toml_has_every_required_entry() {
    assert_eq!(deny_content_problems(REPO_DENY), Vec::<String>::new());
    assert!(rules::text::r11(REPO_DENY).is_empty());
}

#[test]
fn deny_content_check_catches_each_kind_of_gap() {
    let without_openssl = REPO_DENY.replace(
        "{ crate = \"openssl-sys\",",
        "{ crate = \"openssl-sys-renamed\",",
    );
    assert!(
        deny_content_problems(&without_openssl)
            .iter()
            .any(|p| p.contains("openssl-sys"))
    );
    let with_mpl = REPO_DENY.replace("  \"CC0-1.0\",\n", "  \"CC0-1.0\",\n  \"MPL-2.0\",\n");
    let problems = deny_content_problems(&with_mpl);
    assert!(
        problems.iter().any(|p| p.contains("must equal exactly")),
        "{problems:?}"
    );
    assert!(
        problems
            .iter()
            .any(|p| p.contains("denied licence `MPL-2.0`")),
        "{problems:?}"
    );
    let without_zlib = REPO_DENY.replace("  \"Zlib\",\n", "");
    assert!(
        deny_content_problems(&without_zlib)
            .iter()
            .any(|p| p.contains("must equal exactly"))
    );
    let gpl_exception =
        format!("{REPO_DENY}\n[[licenses.exceptions]]\ncrate = \"x\"\nallow = [\"GPL-3.0\"]\n");
    let problems = deny_content_problems(&gpl_exception);
    assert!(
        problems.iter().any(|p| p.contains("has no reason")),
        "{problems:?}"
    );
    assert!(
        problems.iter().any(|p| p.contains("GPL-3.0")),
        "{problems:?}"
    );
    assert_eq!(deny_content_problems("[bans\n").len(), 1);
    let bsd0_exception = format!(
        "{REPO_DENY}\n# reason: vendored htmx\n[[licenses.exceptions]]\ncrate = \"x\"\nallow = [\"0BSD\"]\n"
    );
    let problems = deny_content_problems(&bsd0_exception);
    assert!(
        problems.iter().any(|p| p.contains("`0BSD`")),
        "{problems:?}"
    );
}

#[test]
fn repository_clippy_toml_disallows_the_registry_constructor() {
    assert!(rules::text::r12c(REPO_CLIPPY).is_empty());
}

#[test]
fn every_test_feature_and_restricted_feature_is_named_in_spec_order() {
    assert_eq!(
        rules::TEST_FEATURES,
        ["test-util", "testkit", "mock", "dev-tools", "scripted-cli"]
    );
    assert_eq!(rules::RESTRICTED_FEATURES[0].0, "tijori-core");
    assert_eq!(rules::RESTRICTED_FEATURES[0].2, ["tijori-cli"]);
    assert!(
        rules::is_engine("tijori-cli")
            && !rules::is_engine("daromadar-types")
            && !rules::is_engine("xtask")
    );
    assert_eq!(rules::family("xtask"), "xtask");
}
