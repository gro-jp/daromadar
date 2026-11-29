//! Rules over the declared graph and the `[features]` tables: R1, R4, R5, R6, R8 (a)–(e) manifest part,
//! R12a declared part, and the crate-map check `MAP` (spec 11 §6.2).
//!
//! "Declared" means every entry of every dependency table: all kinds, all `[target.*]` tables, optional entries
//! included. A forbidden edge is a violation even if no build enables it (spec 00 §3.2 step 1).

use std::collections::{BTreeMap, BTreeSet};

use super::{
    ADAPTER_USERS, ADAPTERS, ALLOWED_DEPS, Allowed, AllowedSet, DEV_EXCEPTIONS,
    FAMILY_ADAPTER_USER, R6_ALL_FOUR_ALLOWED, R6_FOUR, RESTRICTED_FEATURES, RUNTIME_NEVER,
    TEST_FEATURE_EDGES, TOOLS_DECLARERS, family, is_engine, is_test_feature, row,
};
use crate::dag::model::{DeclaredDep, EdgeKind, Member, Workspace};
use crate::dag::report::Violation;

/// Runs every declared-graph and manifest rule: R1, R4, R5, R6, R8, R12a (declared) and the text rules
/// R10, R11, R12b, R12c. The crate-map check is separate ([`check_crate_map`]) because synthetic fixtures hold
/// only a few members.
#[must_use]
pub fn check_declared(ws: &Workspace) -> Vec<Violation> {
    let mut out = Vec::new();
    for member in &ws.members {
        r1(ws, member, &mut out);
        r5(ws, member, &mut out);
        r6(member, &mut out);
        r8(member, &mut out);
        r12a_declared(member, &mut out);
    }
    r4(ws, &mut out);
    out.extend(super::text::check_text(ws));
    out
}

/// `MAP`: the workspace members equal the crates of spec 00 §2, and `xtask/src/crates.rs` `CRATES` lists
/// the same crates with the same kinds (spec 11 §6.2: "`cargo xtask dag` fails if `CRATES` and the
/// workspace members of spec 00 §4 differ, and if a crate's `kind` differs from its spec 00 §2 row").
#[must_use]
pub fn check_crate_map(ws: &Workspace) -> Vec<Violation> {
    let mut out = check_crate_table(ws, crate::crates::CRATES);
    for member in &ws.members {
        if row(&member.name).is_none() {
            out.push(Violation::error(
                "MAP",
                &member.name,
                format!(
                    "workspace member `{}` has no row in spec 00 §2",
                    member.name
                ),
            ));
        }
    }
    for crate_row in ALLOWED_DEPS {
        if !ws.is_member(crate_row.name) {
            out.push(Violation::error(
                "MAP",
                crate_row.name,
                format!(
                    "spec 00 §2 row {} `{}` is not a workspace member",
                    crate_row.row, crate_row.name
                ),
            ));
        }
    }
    out
}

/// The `CRATES` half of [`check_crate_map`], over any table so the unit tests can plant a mismatch.
pub(super) fn check_crate_table(
    ws: &Workspace,
    table: &[crate::crates::CrateEntry],
) -> Vec<Violation> {
    let mut out = Vec::new();
    for member in &ws.members {
        if !table.iter().any(|e| e.name == member.name) {
            out.push(Violation::error(
                "MAP",
                &member.name,
                format!(
                    "workspace member `{}` is missing from xtask/src/crates.rs CRATES",
                    member.name
                ),
            ));
        }
    }
    for entry in table {
        if !ws.is_member(entry.name) {
            out.push(Violation::error(
                "MAP",
                entry.name,
                format!(
                    "xtask/src/crates.rs CRATES lists `{}`, which is not a workspace member",
                    entry.name
                ),
            ));
        }
        match row(entry.name) {
            Some(spec_row) if spec_row.kind != entry.kind => out.push(Violation::error(
                "MAP",
                entry.name,
                format!(
                    "xtask/src/crates.rs CRATES gives `{}` kind {:?}, spec 00 §2 row {} says {:?}",
                    entry.name, entry.kind, spec_row.row, spec_row.kind
                ),
            )),
            Some(_) => {}
            None => out.push(Violation::error(
                "MAP",
                entry.name,
                format!(
                    "xtask/src/crates.rs CRATES lists `{}`, which has no row in spec 00 §2",
                    entry.name
                ),
            )),
        }
    }
    out
}

/// The declared workspace edges of `member` (entries whose package name is a member).
fn workspace_deps<'a>(
    ws: &'a Workspace,
    member: &'a Member,
) -> impl Iterator<Item = &'a DeclaredDep> + 'a {
    member.deps.iter().filter(|d| ws.is_member(&d.name))
}

fn edge_text(from: &str, dep: &DeclaredDep) -> String {
    let mut text = format!("{from} -> {} ({}", dep.name, dep.kind);
    if dep.optional {
        text.push_str(", optional");
    }
    if let Some(target) = &dep.target {
        text.push_str(", target ");
        text.push_str(target);
    }
    text.push(')');
    text
}

fn edge_violation(rule: &'static str, from: &str, dep: &DeclaredDep, message: String) -> Violation {
    Violation::error(rule, from, message)
        .with_kind(dep.kind.as_str())
        .with_path(vec![from.to_owned(), dep.name.clone()])
}

/// The allowed-set entry for a normal or build edge `from -> to`, if any.
fn allowed_normal(ws: &Workspace, from: &str, to: &str, kind: EdgeKind) -> Option<Allowed> {
    // A TEST_FEATURE_EDGES entry is allowed as a normal edge only (a build edge falls through and fails).
    if kind == EdgeKind::Normal
        && let Some(&(_, name, feature)) = TEST_FEATURE_EDGES
            .iter()
            .find(|(f, t, _)| *f == from && *t == to)
    {
        return Some(Allowed {
            name,
            only_feature: Some(feature),
            no_default_features: true,
        });
    }
    match row(from)?.allowed {
        AllowedSet::Only(list) => list.iter().find(|a| a.name == to).copied(),
        // The composition root may declare every member but the excluded ones, without extra conditions.
        AllowedSet::AllMembersExcept(excluded) => {
            (to != from && !excluded.contains(&to) && ws.is_member(to)).then_some(Allowed {
                name: "*",
                only_feature: None,
                no_default_features: false,
            })
        }
    }
}

/// R1: every workspace edge is in the crate's allowed set (normal, build), follows the dev rule (dev), and no
/// engine crate depends on another family or on `daromadar-*`.
fn r1(ws: &Workspace, member: &Member, out: &mut Vec<Violation>) {
    let from = member.name.as_str();
    if row(from).is_none() {
        return; // reported by MAP
    }
    for dep in workspace_deps(ws, member) {
        let to = dep.name.as_str();
        if is_engine(from) && family(to) != family(from) {
            out.push(edge_violation(
                "R1",
                from,
                dep,
                format!(
                    "undeclared workspace edge {}: engine crates never depend on another family or on daromadar-*",
                    edge_text(from, dep)
                ),
            ));
            continue;
        }
        match dep.kind {
            EdgeKind::Normal | EdgeKind::Build => r1_normal(ws, member, dep, out),
            EdgeKind::Dev => r1_dev(member, dep, out),
        }
    }
}

fn r1_normal(ws: &Workspace, member: &Member, dep: &DeclaredDep, out: &mut Vec<Violation>) {
    let from = member.name.as_str();
    let Some(allowed) = allowed_normal(ws, from, &dep.name, dep.kind) else {
        out.push(edge_violation(
            "R1",
            from,
            dep,
            format!(
                "undeclared workspace edge {} (not in spec 00 §2's allowed set)",
                edge_text(from, dep)
            ),
        ));
        return;
    };
    if allowed.no_default_features && dep.uses_default_features {
        out.push(edge_violation(
            "R1",
            from,
            dep,
            format!(
                "workspace edge {} must set `default-features = false`",
                edge_text(from, dep)
            ),
        ));
    }
    if let Some(feature) = allowed.only_feature {
        if !dep.optional {
            out.push(edge_violation(
                "R1",
                from,
                dep,
                format!(
                    "workspace edge {} is allowed only as an `optional` dependency enabled by feature `{feature}`",
                    edge_text(from, dep)
                ),
            ));
        }
        for problem in gate_problems(&member.features, dep.key(), feature) {
            out.push(edge_violation(
                "R1",
                from,
                dep,
                format!("workspace edge {}: {problem}", edge_text(from, dep)),
            ));
        }
    }
}

fn r1_dev(member: &Member, dep: &DeclaredDep, out: &mut Vec<Violation>) {
    let from = member.name.as_str();
    let to = dep.name.as_str();
    if DEV_EXCEPTIONS.iter().any(|(f, t)| *f == from && *t == to) {
        if dep.uses_default_features {
            out.push(edge_violation(
                "R1",
                from,
                dep,
                format!(
                    "dev exception {} must set `default-features = false` (spec 00 §2 DEV_EXCEPTIONS)",
                    edge_text(from, dep)
                ),
            ));
        }
        return;
    }
    let in_normal_set = match row(from).map(|r| r.allowed) {
        Some(AllowedSet::Only(list)) => list.iter().any(|a| a.name == to),
        Some(AllowedSet::AllMembersExcept(excluded)) => to != from && !excluded.contains(&to),
        None => false,
    };
    let own_engine_family = is_engine(from) && family(from) == family(to);
    let core_contract = to.ends_with("-core");
    if !(in_normal_set || own_engine_family || core_contract) {
        let why = if ADAPTERS.contains(&to) {
            "a dev edge never reaches an adapter outside the crate's own family"
        } else {
            "dev edges add only the crate's own engine family, its normal set or `*-core` contract crates"
        };
        out.push(edge_violation(
            "R1",
            from,
            dep,
            format!("undeclared workspace edge {}: {why}", edge_text(from, dep)),
        ));
    }
}

/// Problems with an optional dependency `key` that only the feature `gate` may enable (R1, TEST_FEATURE_EDGES
/// and the `scripted-cli` edge of row 32). The features map includes the implicit `key = ["dep:key"]` feature
/// Cargo creates when no feature names `dep:key`, so an ungated optional dependency is reported too.
#[must_use]
pub fn gate_problems(
    features: &BTreeMap<String, Vec<String>>,
    key: &str,
    gate: &str,
) -> Vec<String> {
    let mut problems = Vec::new();
    for (name, values) in features {
        let enables = values.iter().any(|v| enables_dep(v, key));
        if enables && name != gate {
            problems.push(format!(
                "feature `{name}` enables it; only feature `{gate}` may"
            ));
        }
    }
    for name in features.keys() {
        if name != gate && !is_test_feature(name) && feature_closure(features, name).contains(gate)
        {
            problems.push(format!(
                "feature `{name}` (not a test feature) reaches `{gate}`"
            ));
        }
    }
    problems
}

/// Whether a feature value enables the dependency `key`: `dep:key` or `key/f` (but not `key?/f`).
fn enables_dep(value: &str, key: &str) -> bool {
    value.strip_prefix("dep:") == Some(key) || value.split_once('/').is_some_and(|(k, _)| k == key)
}

/// The own features reachable from `start` through feature values that name other own features (`start`
/// included).
#[must_use]
pub fn feature_closure<'a>(
    features: &'a BTreeMap<String, Vec<String>>,
    start: &'a str,
) -> BTreeSet<&'a str> {
    let mut seen = BTreeSet::new();
    let mut stack = vec![start];
    while let Some(name) = stack.pop() {
        if !seen.insert(name) {
            continue;
        }
        for value in features.get(name).map_or(&[][..], Vec::as_slice) {
            if features.contains_key(value.as_str()) {
                stack.push(value.as_str());
            }
        }
    }
    seen
}

/// `(dependency key, feature)` of a value `dep/f` or `dep?/f`.
fn dep_feature(value: &str) -> Option<(&str, &str)> {
    let (dep, feature) = value.split_once('/')?;
    Some((dep.strip_suffix('?').unwrap_or(dep), feature))
}

/// R4: only `daromadar-memory` declares (normal) both `silsila-core` and `nuqta-core`.
fn r4(ws: &Workspace, out: &mut Vec<Violation>) {
    for member in &ws.members {
        let normal: BTreeSet<&str> = member
            .deps
            .iter()
            .filter(|d| d.kind == EdgeKind::Normal)
            .map(|d| d.name.as_str())
            .collect();
        if normal.contains("silsila-core")
            && normal.contains("nuqta-core")
            && member.name != "daromadar-memory"
        {
            out.push(
                Violation::error(
                    "R4",
                    &member.name,
                    format!(
                        "{} declares both silsila-core and nuqta-core; only daromadar-memory may",
                        member.name
                    ),
                )
                .with_kind("normal"),
            );
        }
    }
}

/// R5: adapters are normal (or build) dependencies only of `daromadar-daemon`, `daromadar-cli` and, inside
/// the tijori family, `tijori-cli`; dev edges to an adapter come only from its own family or those three.
fn r5(ws: &Workspace, member: &Member, out: &mut Vec<Violation>) {
    let from = member.name.as_str();
    let (family_user, user_family) = FAMILY_ADAPTER_USER;
    for dep in workspace_deps(ws, member).filter(|d| ADAPTERS.contains(&d.name.as_str())) {
        let to = dep.name.as_str();
        let ok = match dep.kind {
            EdgeKind::Normal | EdgeKind::Build => {
                ADAPTER_USERS.contains(&from) || (from == family_user && family(to) == user_family)
            }
            EdgeKind::Dev => {
                family(from) == family(to) || ADAPTER_USERS.contains(&from) || from == family_user
            }
        };
        if !ok {
            out.push(edge_violation(
                "R5",
                from,
                dep,
                format!(
                    "adapter edge {}: adapters are dependencies only of daromadar-daemon, daromadar-cli or (tijori \
                     family) tijori-cli",
                    edge_text(from, dep)
                ),
            ));
        }
    }
}

/// R6: apart from the daemon only `daromadar-tools` declares all four of egress, sandbox, memory and
/// tijori-core; `daromadar-runtime` never declares `daromadar-sandbox` or `tijori-core` (any edge kind).
fn r6(member: &Member, out: &mut Vec<Violation>) {
    let from = member.name.as_str();
    let declared: BTreeSet<&str> = member
        .deps
        .iter()
        .filter(|d| d.kind != EdgeKind::Dev)
        .map(|d| d.name.as_str())
        .collect();
    if R6_FOUR.iter().all(|c| declared.contains(c)) && !R6_ALL_FOUR_ALLOWED.contains(&from) {
        out.push(Violation::error(
            "R6",
            from,
            format!(
                "{from} declares all four of daromadar-egress, daromadar-sandbox, daromadar-memory and tijori-core; \
                 only daromadar-tools (and the daemon) may"
            ),
        ));
    }
    if from == "daromadar-runtime" {
        for dep in member
            .deps
            .iter()
            .filter(|d| RUNTIME_NEVER.contains(&d.name.as_str()))
        {
            out.push(edge_violation(
                "R6",
                from,
                dep,
                format!(
                    "daromadar-runtime never declares {} (it reaches the scrubber through daromadar-tools): {}",
                    dep.name,
                    edge_text(from, dep)
                ),
            ));
        }
    }
}

/// R8 (a)–(e), manifest part. (e): a `[features]` entry outside `TEST_FEATURES` (other than `default`, which
/// (c) covers) reaches no own `TEST_FEATURES` member through other features.
fn r8(member: &Member, out: &mut Vec<Violation>) {
    let from = member.name.as_str();
    // (a) no [dependencies] or [build-dependencies] entry names a test feature
    for dep in member.deps.iter().filter(|d| d.kind != EdgeKind::Dev) {
        for feature in dep.features.iter().filter(|f| is_test_feature(f)) {
            out.push(edge_violation(
                "R8",
                from,
                dep,
                format!(
                    "{} dependency {} enables test feature `{feature}`; only dev edges and test features may",
                    dep.kind, dep.name
                ),
            ));
        }
    }
    // (b) a feature that enables dep/<test feature> is itself a test feature
    for (name, values) in &member.features {
        if is_test_feature(name) {
            continue;
        }
        for value in values {
            if let Some((dep, feature)) = dep_feature(value).filter(|(_, f)| is_test_feature(f)) {
                out.push(Violation::error(
                    "R8",
                    from,
                    format!(
                        "feature `{name}` enables `{dep}/{feature}` but is not itself in TEST_FEATURES ({value})"
                    ),
                ));
            }
        }
    }
    // (c) no default feature reaches a test feature
    if member.features.contains_key("default") {
        for reached in feature_closure(&member.features, "default") {
            if is_test_feature(reached) {
                out.push(Violation::error(
                    "R8",
                    from,
                    format!("the `default` feature reaches test feature `{reached}`"),
                ));
            }
            for value in member.features.get(reached).map_or(&[][..], Vec::as_slice) {
                if let Some((dep, feature)) = dep_feature(value).filter(|(_, f)| is_test_feature(f))
                {
                    out.push(Violation::error(
                        "R8",
                        from,
                        format!(
                            "the `default` feature reaches `{dep}/{feature}` (through `{reached}`)"
                        ),
                    ));
                }
            }
        }
    }
    // (e) a feature outside TEST_FEATURES never reaches an own test feature (`default` is (c)'s). With (a) and
    // (b) this means a member's test feature is enabled only by a dev edge or by another test feature, so a
    // normal edge or a `dep/<f>` value cannot reach it through a harmless-looking feature name.
    for name in member.features.keys() {
        if name == "default" || is_test_feature(name) {
            continue;
        }
        for reached in feature_closure(&member.features, name) {
            if is_test_feature(reached) {
                out.push(Violation::error(
                    "R8",
                    from,
                    format!(
                        "feature `{name}` is not in TEST_FEATURES but reaches test feature `{reached}`"
                    ),
                ));
            }
        }
    }
    // (d) restricted features, manifest part
    for (owner, feature, allowed) in RESTRICTED_FEATURES {
        if allowed.contains(&from) || from == *owner {
            continue;
        }
        for dep in member.deps.iter().filter(|d| d.name == *owner) {
            if dep.features.iter().any(|f| f == feature) {
                out.push(edge_violation(
                    "R8",
                    from,
                    dep,
                    format!(
                        "{from} enables restricted feature `{owner}/{feature}` on its {} edge; only {} may",
                        dep.kind,
                        allowed.join(", ")
                    ),
                ));
            }
        }
        let keys: BTreeSet<&str> = member
            .deps
            .iter()
            .filter(|d| d.name == *owner)
            .map(DeclaredDep::key)
            .collect();
        for (name, values) in &member.features {
            for value in values {
                if dep_feature(value).is_some_and(|(k, f)| keys.contains(k) && f == *feature) {
                    out.push(Violation::error(
                        "R8",
                        from,
                        format!(
                            "feature `{name}` enables restricted feature `{owner}/{feature}` ({value}); only {} may",
                            allowed.join(", ")
                        ),
                    ));
                }
            }
        }
    }
}

/// R12a, declared part: only `daromadar-runtime` and `daromadar-daemon` declare `daromadar-tools`.
fn r12a_declared(member: &Member, out: &mut Vec<Violation>) {
    let from = member.name.as_str();
    if TOOLS_DECLARERS.contains(&from) {
        return;
    }
    for dep in member.deps.iter().filter(|d| d.name == "daromadar-tools") {
        out.push(edge_violation(
            "R12",
            from,
            dep,
            format!(
                "{} declares daromadar-tools; only daromadar-runtime and daromadar-daemon may (tool handlers are \
                 reachable only through the dispatcher)",
                edge_text(from, dep)
            ),
        ));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn features(pairs: &[(&str, &[&str])]) -> BTreeMap<String, Vec<String>> {
        pairs
            .iter()
            .map(|(k, v)| ((*k).to_owned(), v.iter().map(|s| (*s).to_owned()).collect()))
            .collect()
    }

    #[test]
    fn gate_accepts_a_dep_enabled_only_by_its_gate() {
        let f = features(&[("test-util", &["dep:nuqta-embed", "nuqta-embed/testkit"])]);
        assert!(gate_problems(&f, "nuqta-embed", "test-util").is_empty());
    }

    #[test]
    fn gate_rejects_the_implicit_feature_and_other_enablers() {
        let implicit = features(&[("nuqta-embed", &["dep:nuqta-embed"])]);
        assert_eq!(
            gate_problems(&implicit, "nuqta-embed", "test-util").len(),
            1
        );
        let other = features(&[
            ("test-util", &["dep:nuqta-embed"]),
            ("search", &["nuqta-embed/candle"]),
        ]);
        assert_eq!(gate_problems(&other, "nuqta-embed", "test-util").len(), 1);
        let reach = features(&[
            ("test-util", &["dep:nuqta-embed"]),
            ("default", &["test-util"]),
        ]);
        assert_eq!(gate_problems(&reach, "nuqta-embed", "test-util").len(), 1);
    }

    #[test]
    fn weak_dependency_features_do_not_enable_the_dependency() {
        assert!(!enables_dep("nuqta-embed?/candle", "nuqta-embed"));
        assert!(enables_dep("nuqta-embed/candle", "nuqta-embed"));
        assert!(enables_dep("dep:nuqta-embed", "nuqta-embed"));
        assert_eq!(dep_feature("a?/b"), Some(("a", "b")));
        assert_eq!(dep_feature("plain"), None);
    }

    #[test]
    fn feature_closure_follows_own_feature_names_only() {
        let f = features(&[
            ("default", &["a", "dep:x", "x/y"]),
            ("a", &["b"]),
            ("b", &[]),
        ]);
        let reached: Vec<_> = feature_closure(&f, "default").into_iter().collect();
        assert_eq!(reached, ["a", "b", "default"]);
    }
}
