//! In-memory model of a workspace for the DAG check (spec 00 §3.2).
//!
//! Two views exist side by side:
//!
//! - the **declared** view ([`Workspace`], [`Member`], [`DeclaredDep`]): what every member's `Cargo.toml` says,
//!   all dependency kinds, all targets, optional dependencies included, plus the manifest and source text that
//!   the text rules read;
//! - the **resolved** view ([`Graph`]): the dependency graph Cargo resolved for one target triple, with the kinds
//!   (`normal`, `dev`, `build`) of every edge and each package's workspace-unified feature set.
//!
//! The rule functions in [`super::rules`] only read these types, so they run on synthetic fixtures in unit tests
//! without spawning Cargo.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::fmt;

use serde::Deserialize;

/// The kind of a dependency edge, as Cargo names it in `[dependencies]`, `[dev-dependencies]` and
/// `[build-dependencies]`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum EdgeKind {
    /// `[dependencies]`: compiled into the crate.
    Normal,
    /// `[dev-dependencies]`: compiled only for the crate's tests, examples and benches.
    Dev,
    /// `[build-dependencies]`: compiled for the crate's build script.
    Build,
}

impl EdgeKind {
    /// The lowercase name used in reports (`normal`, `dev`, `build`).
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Normal => "normal",
            Self::Dev => "dev",
            Self::Build => "build",
        }
    }

    const fn bit(self) -> u8 {
        match self {
            Self::Normal => 1,
            Self::Dev => 2,
            Self::Build => 4,
        }
    }
}

impl fmt::Display for EdgeKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// The set of kinds one resolved edge has. A package can depend on another one as a normal and as a build
/// dependency at the same time; Cargo reports one edge with several `dep_kinds`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub struct KindSet(u8);

impl KindSet {
    /// The empty set.
    pub const EMPTY: Self = Self(0);

    /// A set holding exactly `kind`.
    #[must_use]
    pub const fn of(kind: EdgeKind) -> Self {
        Self(kind.bit())
    }

    /// Adds `kind` to the set.
    pub fn insert(&mut self, kind: EdgeKind) {
        self.0 |= kind.bit();
    }

    /// Whether the set holds `kind`.
    #[must_use]
    pub const fn contains(self, kind: EdgeKind) -> bool {
        self.0 & kind.bit() != 0
    }
}

/// One source file (a crate root or a scanned `.rs` file), with its path relative to the workspace root.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct SourceFile {
    /// Path relative to the workspace root, with `/` separators (for example `crates/zaamin-core/src/lib.rs`).
    pub path: String,
    /// The file's full text.
    pub text: String,
}

/// One entry of a member's `[dependencies]`, `[dev-dependencies]` or `[build-dependencies]` tables (including
/// the target-specific `[target.'cfg(..)'.dependencies]` tables), as `cargo metadata` reports it with workspace
/// inheritance already applied.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct DeclaredDep {
    /// The dependency's package name (never the rename).
    pub name: String,
    /// The key the dependency is known by in this manifest when it differs from the package name.
    #[serde(default)]
    pub rename: Option<String>,
    /// The table the entry is in.
    #[serde(default = "default_kind")]
    pub kind: EdgeKind,
    /// The `cfg(..)` or triple of a target-specific table, if any.
    #[serde(default)]
    pub target: Option<String>,
    /// `optional = true`.
    #[serde(default)]
    pub optional: bool,
    /// `default-features` (true unless the entry, or the inherited workspace entry, turns it off).
    #[serde(default = "default_true")]
    pub uses_default_features: bool,
    /// The entry's `features` list.
    #[serde(default)]
    pub features: Vec<String>,
}

const fn default_kind() -> EdgeKind {
    EdgeKind::Normal
}

const fn default_true() -> bool {
    true
}

impl DeclaredDep {
    /// The name this dependency has inside the declaring manifest's `[features]` table: the rename if there is
    /// one, otherwise the package name.
    #[must_use]
    pub fn key(&self) -> &str {
        self.rename.as_deref().unwrap_or(&self.name)
    }
}

/// One workspace member, in the declared view.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Member {
    /// Package name.
    pub name: String,
    /// The `license` value after workspace inheritance (`None` if absent).
    pub license: Option<String>,
    /// Whether the package may be published (`false` when the manifest says `publish = false`).
    pub publishable: bool,
    /// Every declared dependency, all kinds and targets, optional ones included.
    pub deps: Vec<DeclaredDep>,
    /// The `[features]` table, including the implicit features Cargo creates for optional dependencies.
    pub features: BTreeMap<String, Vec<String>>,
    /// Path of the member's `Cargo.toml`, relative to the workspace root.
    pub manifest_path: String,
    /// The raw `Cargo.toml` text (R10 reads the workspace-inheritance keys and `[lints]` from it).
    pub manifest_text: String,
    /// The crate root files of the `lib` and `bin` targets (R10 `#![forbid(unsafe_code)]`).
    pub roots: Vec<SourceFile>,
}

/// The declared view of the whole workspace plus the text inputs of R10–R12.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Workspace {
    /// Every member, in `cargo metadata` order.
    pub members: Vec<Member>,
    /// `.rs` files under `crates/*/src/` that contain the text `ToolRegistry::new` (R12b). Files without the
    /// text are not kept: they cannot violate the rule.
    pub registry_scan: Vec<SourceFile>,
    /// Text of the root `deny.toml`, if the file exists.
    pub deny_toml: Option<String>,
    /// Text of the root `clippy.toml`, if the file exists.
    pub clippy_toml: Option<String>,
}

impl Workspace {
    /// The member named `name`.
    #[must_use]
    pub fn member(&self, name: &str) -> Option<&Member> {
        self.members.iter().find(|m| m.name == name)
    }

    /// Whether `name` is a workspace member.
    #[must_use]
    pub fn is_member(&self, name: &str) -> bool {
        self.member(name).is_some()
    }
}

/// One package of a resolved graph.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Package {
    /// Package name.
    pub name: String,
    /// Version as Cargo prints it (`1.2.0`).
    pub version: String,
    /// Features Cargo resolved for the package, unified over the whole workspace with `--all-features`.
    pub features: BTreeSet<String>,
    /// Whether the package is a workspace member.
    pub member: bool,
}

/// One resolved edge from a package to one of its dependencies.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Edge {
    /// Index of the dependency in [`Graph::packages`].
    pub to: usize,
    /// The kinds the edge has on this target.
    pub kinds: KindSet,
}

/// The dependency graph Cargo resolved for one target triple (`cargo metadata --filter-platform <triple>`).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Graph {
    /// The target triple.
    pub target: String,
    /// Every package in the resolve.
    pub packages: Vec<Package>,
    /// `edges[i]` are the outgoing edges of `packages[i]`.
    pub edges: Vec<Vec<Edge>>,
}

/// A breadth-first search result: which nodes were reached and through which parent, so the shortest path
/// back to the start can be printed.
#[derive(Debug, Clone)]
pub struct Reach {
    parent: Vec<Option<usize>>,
    reached: Vec<bool>,
}

impl Reach {
    /// Whether `node` was reached.
    #[must_use]
    pub fn contains(&self, node: usize) -> bool {
        self.reached.get(node).copied().unwrap_or(false)
    }

    /// Every reached node, in index order.
    pub fn nodes(&self) -> impl Iterator<Item = usize> + '_ {
        self.reached
            .iter()
            .enumerate()
            .filter_map(|(i, r)| r.then_some(i))
    }

    /// The path from the search's start to `node` (both included), following the BFS parent links.
    #[must_use]
    pub fn path_to(&self, node: usize) -> Vec<usize> {
        let mut path = vec![node];
        let mut current = node;
        while let Some(Some(parent)) = self.parent.get(current) {
            path.push(*parent);
            current = *parent;
            if path.len() > self.parent.len() {
                break; // defensive: parent links never form a cycle, but never loop forever
            }
        }
        path.reverse();
        path
    }
}

impl Graph {
    /// Index of the workspace member named `name`.
    #[must_use]
    pub fn member_index(&self, name: &str) -> Option<usize> {
        self.packages
            .iter()
            .position(|p| p.member && p.name == name)
    }

    /// Indices of every package named `name` (several versions may be present).
    #[must_use]
    pub fn indices_named(&self, name: &str) -> Vec<usize> {
        self.packages
            .iter()
            .enumerate()
            .filter_map(|(i, p)| (p.name == name).then_some(i))
            .collect()
    }

    /// Breadth-first search from `seeds` (each with the parent to record for it, so paths can start at a
    /// node that is not itself part of the reached set), following only edges that have `follow`.
    fn bfs(&self, seeds: &[(usize, Option<usize>)], follow: EdgeKind) -> Reach {
        let n = self.packages.len();
        let mut parent = vec![None; n];
        let mut reached = vec![false; n];
        let mut queue = VecDeque::new();
        for &(seed, seed_parent) in seeds {
            if seed < n && !reached[seed] {
                reached[seed] = true;
                parent[seed] = seed_parent;
                queue.push_back(seed);
            }
        }
        while let Some(node) = queue.pop_front() {
            for edge in self.edges.get(node).map_or(&[][..], Vec::as_slice) {
                if edge.kinds.contains(follow) && edge.to < n && !reached[edge.to] {
                    reached[edge.to] = true;
                    parent[edge.to] = Some(node);
                    queue.push_back(edge.to);
                }
            }
        }
        Reach { parent, reached }
    }

    /// *normal closure(X)*: every package reachable from `start` through `normal` edges, `start` included
    /// (spec 00 §3.2 step 2).
    #[must_use]
    pub fn normal_closure(&self, start: usize) -> Reach {
        self.bfs(&[(start, None)], EdgeKind::Normal)
    }

    /// *dev closure(X)*: `start`'s own `dev` edges, then the normal closure of each (dev dependencies of
    /// dependencies are never built). `start` itself is not in the set, but paths begin at it.
    #[must_use]
    pub fn dev_closure(&self, start: usize) -> Reach {
        let seeds: Vec<(usize, Option<usize>)> = self
            .edges
            .get(start)
            .map_or(&[][..], Vec::as_slice)
            .iter()
            .filter(|e| e.kinds.contains(EdgeKind::Dev))
            .map(|e| (e.to, Some(start)))
            .collect();
        self.bfs(&seeds, EdgeKind::Normal)
    }

    /// *build closure(X)*: for every package `P` in `normal`, `P`'s `build` edges, then the normal closure of
    /// each build dependency; repeated for the build dependencies of those packages, because their build
    /// scripts are compiled too. Paths run from the start of `normal` through the build edge.
    #[must_use]
    pub fn build_closure(&self, normal: &Reach) -> Reach {
        let n = self.packages.len();
        let mut parent = vec![None; n];
        let mut reached = vec![false; n];
        // Parents for nodes of `normal` come from `normal`, so `path_to` can walk all the way back.
        let mut queue: VecDeque<usize> = VecDeque::new();
        let expand_builds =
            |node: usize, parent: &mut Vec<Option<usize>>, reached: &mut Vec<bool>| {
                let mut found = Vec::new();
                for edge in self.edges.get(node).map_or(&[][..], Vec::as_slice) {
                    if edge.kinds.contains(EdgeKind::Build)
                        && edge.to < n
                        && !reached[edge.to]
                        && !normal.contains(edge.to)
                    {
                        reached[edge.to] = true;
                        parent[edge.to] = Some(node);
                        found.push(edge.to);
                    }
                }
                found
            };
        for node in normal.nodes() {
            parent[node] = normal.parent.get(node).copied().flatten();
        }
        for node in normal.nodes().collect::<Vec<_>>() {
            queue.extend(expand_builds(node, &mut parent, &mut reached));
        }
        while let Some(node) = queue.pop_front() {
            for edge in self.edges.get(node).map_or(&[][..], Vec::as_slice) {
                if edge.kinds.contains(EdgeKind::Normal)
                    && edge.to < n
                    && !reached[edge.to]
                    && !normal.contains(edge.to)
                {
                    reached[edge.to] = true;
                    parent[edge.to] = Some(node);
                    queue.push_back(edge.to);
                }
            }
            queue.extend(expand_builds(node, &mut parent, &mut reached));
        }
        Reach { parent, reached }
    }

    /// Renders a path of package indices as `root -> name version -> name version`: the first element (the
    /// checked crate) without its version, the rest with it, as spec 00 §3.2's output example shows.
    #[must_use]
    pub fn render_path(&self, path: &[usize]) -> Vec<String> {
        path.iter()
            .enumerate()
            .filter_map(|(i, &node)| {
                let p = self.packages.get(node)?;
                Some(if i == 0 {
                    p.name.clone()
                } else {
                    format!("{} {}", p.name, p.version)
                })
            })
            .collect()
    }
}

/// One line of `cargo tree --prefix none --format "{p}|{f}"`: a package and the features Cargo resolved for it
/// when building only the selected package (spec 00 §3.2 step 3).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TreePackage {
    /// Package name.
    pub name: String,
    /// Version without the leading `v`.
    pub version: String,
    /// Resolved features of this package in the selected crate's build.
    pub features: BTreeSet<String>,
}

/// The edge kinds a per-package `cargo tree` call follows.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum TreeEdges {
    /// `--edges normal`: what `cargo build -p C` compiles into the crate.
    Normal,
    /// `--edges normal,dev`: what `cargo test -p C` compiles (the crate's own dev dependencies included).
    NormalDev,
    /// `--edges normal,build`: what `cargo build -p C` compiles, build scripts' dependencies included.
    NormalBuild,
}

impl TreeEdges {
    /// The value passed to `cargo tree --edges`.
    #[must_use]
    pub fn as_arg(self) -> &'static str {
        match self {
            Self::Normal => "normal",
            Self::NormalDev => "normal,dev",
            Self::NormalBuild => "normal,build",
        }
    }
}

/// Per-package resolution (spec 00 §3.2 step 3). The real implementation runs `cargo tree`; unit tests replay
/// recorded output.
pub trait TreeSource {
    /// The packages, with resolved features, in the closure of member `krate` on `target` along `edges`.
    ///
    /// # Errors
    ///
    /// Fails when the tree cannot be produced (Cargo failed, or a test fixture lacks the recording).
    fn packages(
        &mut self,
        krate: &str,
        target: &str,
        edges: TreeEdges,
    ) -> anyhow::Result<Vec<TreePackage>>;

    /// The direct parents of package `name@version` in member `krate`'s `--edges normal,build` closure on
    /// `target` (`cargo tree -i`). Empty when the package is not in that closure.
    ///
    /// # Errors
    ///
    /// Fails when the tree cannot be produced.
    fn parents(
        &mut self,
        krate: &str,
        target: &str,
        name: &str,
        version: &str,
    ) -> anyhow::Result<Vec<String>>;
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pkg(name: &str) -> Package {
        Package {
            name: name.to_owned(),
            version: "1.0.0".to_owned(),
            features: BTreeSet::new(),
            member: false,
        }
    }

    /// a -normal-> b -normal-> c ; a -dev-> d -normal-> e ; b -build-> f -normal-> g ; g -build-> h
    fn graph() -> Graph {
        let names = ["a", "b", "c", "d", "e", "f", "g", "h"];
        let mut edges = vec![Vec::new(); names.len()];
        let mut add = |from: usize, to: usize, kind: EdgeKind| {
            edges[from].push(Edge {
                to,
                kinds: KindSet::of(kind),
            });
        };
        add(0, 1, EdgeKind::Normal);
        add(1, 2, EdgeKind::Normal);
        add(0, 3, EdgeKind::Dev);
        add(3, 4, EdgeKind::Normal);
        add(1, 5, EdgeKind::Build);
        add(5, 6, EdgeKind::Normal);
        add(6, 7, EdgeKind::Build);
        Graph {
            target: "t".to_owned(),
            packages: names.iter().map(|n| pkg(n)).collect(),
            edges,
        }
    }

    fn names(g: &Graph, r: &Reach) -> Vec<String> {
        r.nodes().map(|i| g.packages[i].name.clone()).collect()
    }

    #[test]
    fn normal_closure_follows_only_normal_edges() {
        let g = graph();
        assert_eq!(names(&g, &g.normal_closure(0)), ["a", "b", "c"]);
    }

    #[test]
    fn dev_closure_starts_at_own_dev_edges() {
        let g = graph();
        let dev = g.dev_closure(0);
        assert_eq!(names(&g, &dev), ["d", "e"]);
        assert_eq!(g.render_path(&dev.path_to(4)), ["a", "d 1.0.0", "e 1.0.0"]);
        // dev edges of dependencies are never followed
        assert!(g.dev_closure(1).nodes().next().is_none());
    }

    #[test]
    fn build_closure_follows_build_edges_of_the_normal_closure_recursively() {
        let g = graph();
        let normal = g.normal_closure(0);
        let build = g.build_closure(&normal);
        assert_eq!(names(&g, &build), ["f", "g", "h"]);
        assert_eq!(
            g.render_path(&build.path_to(7)),
            ["a", "b 1.0.0", "f 1.0.0", "g 1.0.0", "h 1.0.0"]
        );
    }

    #[test]
    fn kind_set_and_names() {
        let mut k = KindSet::EMPTY;
        assert!(!k.contains(EdgeKind::Normal));
        k.insert(EdgeKind::Build);
        assert!(k.contains(EdgeKind::Build) && !k.contains(EdgeKind::Dev));
        assert_eq!(EdgeKind::Dev.to_string(), "dev");
        assert_eq!(TreeEdges::NormalDev.as_arg(), "normal,dev");
    }

    #[test]
    fn dep_key_prefers_rename() {
        let dep = DeclaredDep {
            name: "tijori-core".to_owned(),
            rename: Some("vault".to_owned()),
            kind: EdgeKind::Normal,
            target: None,
            optional: false,
            uses_default_features: true,
            features: Vec::new(),
        };
        assert_eq!(dep.key(), "vault");
    }
}
