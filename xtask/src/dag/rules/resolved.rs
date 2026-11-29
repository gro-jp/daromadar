//! Rules over one resolved graph per target triple (spec 00 §3.2 steps 2 and 3): R2, R3, R7, R8(d) resolved
//! part, R9 and R12a closure part.
//!
//! The resolved graph comes from `cargo metadata --all-features --filter-platform <triple>`: Cargo unifies it
//! over every workspace member, so it over-approximates what any one crate builds. Each hit found there is
//! therefore confirmed with Cargo's per-package resolution ([`TreeSource`], `cargo tree -p <crate>`):
//!
//! - closure rules (R2, R7, R12a): an unconfirmed hit is reported as `warning (unified-only)` and does not fail
//!   the run;
//! - feature rules (R3, R8(d), R9): the unified feature set is only a filter that decides whether `cargo tree`
//!   needs to run at all (unified features are a superset of per-package ones). The per-package features are
//!   the verdict; an unconfirmed unified feature is expected (another member enabled it) and is not reported.

use std::collections::BTreeSet;

use super::{
    CORE_SET, IO_CRATES, NATIVE_ALLOW, NATIVE_BUILD_CRATES, R9_CRATES, RESTRICTED_FEATURES,
    TOKIO_IO_FEATURES, TOOLS_UNREACHABLE_FROM,
};
use crate::dag::model::{EdgeKind, Graph, Reach, TreeEdges, TreeSource, Workspace};
use crate::dag::report::Violation;

/// Runs every resolved-graph rule for `graph`'s target.
///
/// # Errors
///
/// Fails when a per-package resolution cannot be produced (Cargo failed, or a fixture lacks a recording).
pub fn check_resolved(
    ws: &Workspace,
    graph: &Graph,
    trees: &mut dyn TreeSource,
) -> anyhow::Result<Vec<Violation>> {
    let mut out = Vec::new();
    r2(graph, trees, &mut out)?;
    r3(graph, trees, &mut out)?;
    r7(ws, graph, trees, &mut out)?;
    r8d(ws, graph, trees, &mut out)?;
    r9(graph, trees, &mut out)?;
    r12a_closure(graph, trees, &mut out)?;
    Ok(out)
}

/// Whether the per-package resolution of `krate` along `edges` contains a package named `name`.
fn confirmed(
    trees: &mut dyn TreeSource,
    krate: &str,
    target: &str,
    edges: TreeEdges,
    name: &str,
) -> anyhow::Result<bool> {
    Ok(trees
        .packages(krate, target, edges)?
        .iter()
        .any(|p| p.name == name))
}

/// One closure hit: reports the shortest path from `reach`'s start to `node`.
struct Hit<'a> {
    rule: &'static str,
    krate: &'a str,
    kind: EdgeKind,
    node: usize,
    message: String,
}

fn push_hit(graph: &Graph, reach: &Reach, hit: Hit<'_>, confirmed: bool, out: &mut Vec<Violation>) {
    let path = graph.render_path(&reach.path_to(hit.node));
    let violation = Violation::error(
        hit.rule,
        hit.krate,
        format!("{} via {}", hit.message, path.join(" -> ")),
    )
    .on_target(&graph.target)
    .with_kind(hit.kind.as_str())
    .with_path(path);
    out.push(if confirmed {
        violation
    } else {
        violation.unified_only()
    });
}

/// R2: no I/O crate in the normal or dev closure of a core, core-ish or pure crate.
///
/// A name is reported at most once as an error and at most once as a warning per crate. Only a confirmed
/// error stops the later passes from looking at the name again: a hit that `--edges normal` does not
/// confirm (a warning) is still checked with `--edges normal,dev`, which may confirm it as a `dev` error.
fn r2(graph: &Graph, trees: &mut dyn TreeSource, out: &mut Vec<Violation>) -> anyhow::Result<()> {
    for krate in CORE_SET {
        let Some(start) = graph.member_index(krate) else {
            continue;
        };
        let normal = graph.normal_closure(start);
        let dev = graph.dev_closure(start);
        let mut errors = BTreeSet::new();
        let mut warned = BTreeSet::new();
        for (reach, kind, edges) in [
            (&normal, EdgeKind::Normal, TreeEdges::Normal),
            (&dev, EdgeKind::Dev, TreeEdges::NormalDev),
        ] {
            // Several versions of one crate are one hit per pass.
            let mut seen = BTreeSet::new();
            for node in reach.nodes() {
                let name = graph.packages[node].name.as_str();
                if !IO_CRATES.contains(&name) || errors.contains(name) || !seen.insert(name) {
                    continue;
                }
                let ok = confirmed(trees, krate, &graph.target, edges, name)?;
                if ok {
                    errors.insert(name);
                } else if !warned.insert(name) {
                    continue;
                }
                push_hit(
                    graph,
                    reach,
                    Hit {
                        rule: "R2",
                        krate,
                        kind,
                        node,
                        message: format!("forbidden crate `{name}`"),
                    },
                    ok,
                    out,
                );
            }
        }
    }
    Ok(())
}

/// R12a, closure part: `daromadar-tools` is not in the normal closure of `daromadar-mcp` or
/// `daromadar-providers`.
fn r12a_closure(
    graph: &Graph,
    trees: &mut dyn TreeSource,
    out: &mut Vec<Violation>,
) -> anyhow::Result<()> {
    for krate in TOOLS_UNREACHABLE_FROM {
        let Some(start) = graph.member_index(krate) else {
            continue;
        };
        let normal = graph.normal_closure(start);
        for node in normal.nodes().filter(|&n| n != start) {
            let package = &graph.packages[node];
            if package.member && package.name == "daromadar-tools" {
                let ok = confirmed(
                    trees,
                    krate,
                    &graph.target,
                    TreeEdges::Normal,
                    "daromadar-tools",
                )?;
                push_hit(
                    graph,
                    &normal,
                    Hit {
                        rule: "R12",
                        krate,
                        kind: EdgeKind::Normal,
                        node,
                        message: "daromadar-tools reachable outside the dispatcher".to_owned(),
                    },
                    ok,
                    out,
                );
            }
        }
    }
    Ok(())
}

/// R7: a build edge to a native build helper (`cc`, `cmake`, `bindgen`, `pkg-config`, `vcpkg`) only from a
/// `NATIVE_ALLOW` package, for every member's normal closure. Packages compiled only for build scripts (the
/// build closure) are held to the same rule for any edge to such a helper.
fn r7(
    ws: &Workspace,
    graph: &Graph,
    trees: &mut dyn TreeSource,
    out: &mut Vec<Violation>,
) -> anyhow::Result<()> {
    for member in &ws.members {
        let krate = member.name.as_str();
        let Some(start) = graph.member_index(krate) else {
            continue;
        };
        let normal = graph.normal_closure(start);
        let build = graph.build_closure(&normal);
        let mut seen = BTreeSet::new();
        for (from_reach, build_time) in [(&normal, false), (&build, true)] {
            for parent in from_reach.nodes() {
                let parent_pkg = &graph.packages[parent];
                if NATIVE_ALLOW.contains(&parent_pkg.name.as_str()) {
                    continue;
                }
                for edge in graph.edges.get(parent).map_or(&[][..], Vec::as_slice) {
                    let helper = &graph.packages[edge.to];
                    let via_build = edge.kinds.contains(EdgeKind::Build)
                        || (build_time && edge.kinds.contains(EdgeKind::Normal));
                    if !via_build
                        || !NATIVE_BUILD_CRATES.contains(&helper.name.as_str())
                        || !seen.insert((parent, edge.to))
                    {
                        continue;
                    }
                    let parents =
                        trees.parents(krate, &graph.target, &helper.name, &helper.version)?;
                    let ok = parents.contains(&parent_pkg.name);
                    let mut path = graph.render_path(&from_reach.path_to(parent));
                    path.push(format!("{} {}", helper.name, helper.version));
                    let violation = Violation::error(
                        "R7",
                        krate,
                        format!(
                            "native build edge {} {} -> `{}` (only {} may build native code) via {}",
                            parent_pkg.name,
                            parent_pkg.version,
                            helper.name,
                            NATIVE_ALLOW.join(", "),
                            path.join(" -> ")
                        ),
                    )
                    .on_target(&graph.target)
                    .with_kind("build")
                    .with_path(path);
                    out.push(if ok {
                        violation
                    } else {
                        violation.unified_only()
                    });
                }
            }
        }
    }
    Ok(())
}

/// The packages named `name` in `reach` whose unified features contain any of `features`.
fn unified_feature_hits(graph: &Graph, reach: &Reach, name: &str, features: &[&str]) -> Vec<usize> {
    reach
        .nodes()
        .filter(|&n| {
            let p = &graph.packages[n];
            p.name == name && features.iter().any(|f| p.features.contains(*f))
        })
        .collect()
}

/// One feature rule applied to one crate.
struct FeatureCheck<'a> {
    rule: &'static str,
    krate: &'a str,
    /// The unified closure to search (normal or dev).
    reach: &'a Reach,
    /// The kind reported.
    kind: EdgeKind,
    /// The per-package resolution that decides.
    edges: TreeEdges,
    /// The package whose features are checked.
    name: &'a str,
    /// The forbidden features.
    features: &'a [&'a str],
}

/// Checks a feature rule: if the unified graph has `name` with one of `features` in `reach`, run the
/// per-package resolution and report each package `name` whose resolved features contain one of them.
fn feature_rule(
    check: &FeatureCheck<'_>,
    graph: &Graph,
    trees: &mut dyn TreeSource,
    out: &mut Vec<Violation>,
) -> anyhow::Result<()> {
    let FeatureCheck {
        rule,
        krate,
        reach,
        kind,
        edges,
        name,
        features,
    } = *check;
    let hits = unified_feature_hits(graph, reach, name, features);
    let Some(&first) = hits.first() else {
        return Ok(());
    };
    for package in trees.packages(krate, &graph.target, edges)? {
        if package.name != name {
            continue;
        }
        let bad: Vec<&str> = features
            .iter()
            .copied()
            .filter(|f| package.features.contains(*f))
            .collect();
        if bad.is_empty() {
            continue;
        }
        let node = hits
            .iter()
            .copied()
            .find(|&n| graph.packages[n].version == package.version)
            .unwrap_or(first);
        let path = graph.render_path(&reach.path_to(node));
        out.push(
            Violation::error(
                rule,
                krate,
                format!(
                    "`{name} {}` resolved with feature(s) {} via {}",
                    package.version,
                    bad.iter()
                        .map(|f| format!("`{f}`"))
                        .collect::<Vec<_>>()
                        .join(", "),
                    path.join(" -> ")
                ),
            )
            .on_target(&graph.target)
            .with_kind(kind.as_str())
            .with_path(path),
        );
    }
    Ok(())
}

/// R3: in a core, core-ish or pure crate's normal closure, `tokio` resolves without `net`, `process`, `fs`
/// and `full`.
fn r3(graph: &Graph, trees: &mut dyn TreeSource, out: &mut Vec<Violation>) -> anyhow::Result<()> {
    for krate in CORE_SET {
        let Some(start) = graph.member_index(krate) else {
            continue;
        };
        let normal = graph.normal_closure(start);
        let check = FeatureCheck {
            rule: "R3",
            krate,
            reach: &normal,
            kind: EdgeKind::Normal,
            edges: TreeEdges::Normal,
            name: "tokio",
            features: TOKIO_IO_FEATURES,
        };
        feature_rule(&check, graph, trees, out)?;
    }
    Ok(())
}

/// R8(d), resolved part: a restricted feature (`tijori-core/reveal`) is absent from the normal and dev
/// closure of every `daromadar-*` crate.
fn r8d(
    ws: &Workspace,
    graph: &Graph,
    trees: &mut dyn TreeSource,
    out: &mut Vec<Violation>,
) -> anyhow::Result<()> {
    for member in ws
        .members
        .iter()
        .filter(|m| m.name.starts_with("daromadar-"))
    {
        let krate = member.name.as_str();
        let Some(start) = graph.member_index(krate) else {
            continue;
        };
        let normal = graph.normal_closure(start);
        let dev = graph.dev_closure(start);
        for (owner, feature, _) in RESTRICTED_FEATURES {
            // The normal closure decides the reported kind; `--edges normal,dev` covers both in one call.
            let features = [*feature];
            let (reach, kind) = if unified_feature_hits(graph, &normal, owner, &features).is_empty()
            {
                (&dev, EdgeKind::Dev)
            } else {
                (&normal, EdgeKind::Normal)
            };
            let check = FeatureCheck {
                rule: "R8",
                krate,
                reach,
                kind,
                edges: TreeEdges::NormalDev,
                name: owner,
                features: &features,
            };
            feature_rule(&check, graph, trees, out)?;
        }
    }
    Ok(())
}

/// R9: `serde_json` never has `arbitrary_precision` in the closure of `daromadar-cli` and `daromadar-daemon`.
fn r9(graph: &Graph, trees: &mut dyn TreeSource, out: &mut Vec<Violation>) -> anyhow::Result<()> {
    for krate in R9_CRATES {
        let Some(start) = graph.member_index(krate) else {
            continue;
        };
        let normal = graph.normal_closure(start);
        let check = FeatureCheck {
            rule: "R9",
            krate,
            reach: &normal,
            kind: EdgeKind::Normal,
            edges: TreeEdges::Normal,
            name: "serde_json",
            features: &["arbitrary_precision"],
        };
        feature_rule(&check, graph, trees, out)?;
    }
    Ok(())
}
