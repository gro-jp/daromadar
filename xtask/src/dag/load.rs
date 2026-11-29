//! Loading the model from Cargo (spec 00 §3.2 steps 1–4): `cargo metadata` for the declared and the resolved
//! graphs, `cargo tree` for per-package feature resolution, and the manifest, source, `deny.toml` and
//! `clippy.toml` text.
//!
//! The parsing functions ([`declared`], [`graph`], [`parse_tree_packages`], [`parse_tree_parents`]) take
//! already-produced output, so unit tests run them on recorded fixtures (`xtask/testdata/dag/metadata/`).

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::ffi::OsString;
use std::io;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::str::FromStr;

use anyhow::{Context, bail};
use cargo_metadata::cargo_platform::Cfg;
use cargo_metadata::{CargoOpt, DependencyKind, Metadata, MetadataCommand};

use super::model::{
    DeclaredDep, Edge, EdgeKind, Graph, KindSet, Member, Package, SourceFile, TreeEdges,
    TreePackage, TreeSource, Workspace,
};
use super::rules::text::REGISTRY_CALL;

/// The repository root: the parent of the `xtask` crate directory.
///
/// # Errors
///
/// Fails if the compile-time manifest directory has no parent (never for this repository layout).
pub fn workspace_root() -> anyhow::Result<PathBuf> {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .map(Path::to_path_buf)
        .context("xtask's manifest directory has no parent")
}

/// The `cargo` to run: the one that started xtask (`$CARGO`), else `cargo` from `PATH`.
fn cargo() -> OsString {
    std::env::var_os("CARGO").unwrap_or_else(|| OsString::from("cargo"))
}

/// The hint added to every Cargo failure: the check never touches the network (spec 00 §3.2), so every
/// package of the lockfile must already be in Cargo's cache.
const OFFLINE_HINT: &str = "runs offline; prefetch the packages with `cargo fetch --locked`";

/// The options `cargo metadata` gets besides `--all-features` and `--manifest-path`: `--locked --offline`
/// (the committed lockfile, no network; spec 00 §3.2), plus `--filter-platform <target>` when given.
#[must_use]
pub fn metadata_options(target: Option<&str>) -> Vec<String> {
    let mut options = vec!["--locked".to_owned(), "--offline".to_owned()];
    if let Some(target) = target {
        options.push("--filter-platform".to_owned());
        options.push(target.to_owned());
    }
    options
}

/// Runs `cargo metadata --all-features --locked --offline` (with `--filter-platform <target>` when given) for
/// the workspace at `root`. Without `--no-deps`, so the full resolve is included (spec 00 §3.2 step 1).
///
/// # Errors
///
/// Fails when Cargo fails (for example a lockfile that `--locked` refuses to update, or a package that is
/// not in the local cache).
pub fn metadata(root: &Path, target: Option<&str>) -> anyhow::Result<Metadata> {
    MetadataCommand::new()
        .cargo_path(cargo())
        .manifest_path(root.join("Cargo.toml"))
        .features(CargoOpt::AllFeatures)
        .other_options(metadata_options(target))
        .exec()
        .with_context(|| match target {
            Some(t) => format!("cargo metadata --filter-platform {t} failed ({OFFLINE_HINT})"),
            None => format!("cargo metadata failed ({OFFLINE_HINT})"),
        })
}

/// What one `cargo tree` call lists.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TreeQuery<'a> {
    /// Every package of the crate's resolution along these edges, with features (`--format "{p}|{f}"`).
    Packages(TreeEdges),
    /// The inverted tree of one `name@version` along normal and build edges, with depths
    /// (`-i <spec> --prefix depth --format "{p}"`).
    Parents(&'a str),
}

/// The arguments of `cargo tree` (after `tree`) for `krate` on `target`: always `--all-features --locked
/// --offline` (spec 00 §3.2 step 3), so the answer is the committed lockfile's and needs no network.
#[must_use]
pub fn tree_args(krate: &str, target: &str, query: TreeQuery<'_>) -> Vec<String> {
    let edges = match query {
        TreeQuery::Packages(edges) => edges,
        TreeQuery::Parents(_) => TreeEdges::NormalBuild,
    };
    let mut args: Vec<String> = [
        "-p",
        krate,
        "--target",
        target,
        "--edges",
        edges.as_arg(),
        "--all-features",
        "--locked",
        "--offline",
    ]
    .iter()
    .map(|s| (*s).to_owned())
    .collect();
    match query {
        TreeQuery::Packages(_) => {
            args.extend(["--prefix", "none", "--format", "{p}|{f}"].map(str::to_owned));
        }
        TreeQuery::Parents(spec) => {
            args.extend(["--prefix", "depth", "--format", "{p}", "-i", spec].map(str::to_owned));
        }
    }
    args
}

/// Reads a file to a string (the production reader for [`declared`]).
///
/// # Errors
///
/// Fails like [`std::fs::read_to_string`].
pub fn read_file(path: &Path) -> io::Result<String> {
    std::fs::read_to_string(path)
}

fn edge_kind(kind: DependencyKind) -> Option<EdgeKind> {
    match kind {
        DependencyKind::Normal => Some(EdgeKind::Normal),
        DependencyKind::Development => Some(EdgeKind::Dev),
        DependencyKind::Build => Some(EdgeKind::Build),
        _ => None,
    }
}

/// `path` relative to `root`, with `/` separators; `path` itself when it is outside `root`.
fn relative(root: &Path, path: &Path) -> String {
    let Ok(rel) = path.strip_prefix(root) else {
        return path.to_string_lossy().into_owned();
    };
    rel.components()
        .map(|c| c.as_os_str().to_string_lossy())
        .collect::<Vec<_>>()
        .join("/")
}

/// Builds the declared view from `cargo metadata` output (step 1) and reads every member's manifest and crate
/// roots, `deny.toml` and `clippy.toml` through `read` (step 4). [`Workspace::registry_scan`] is left empty;
/// [`scan_registry_calls`] fills it.
///
/// # Errors
///
/// Fails when a member's manifest or crate root cannot be read, or a dependency kind is unknown.
pub fn declared(
    meta: &Metadata,
    read: &dyn Fn(&Path) -> io::Result<String>,
) -> anyhow::Result<Workspace> {
    let root = meta.workspace_root.as_std_path();
    let mut members = Vec::new();
    for package in meta.workspace_packages() {
        let mut deps = Vec::new();
        for dep in &package.dependencies {
            let Some(kind) = edge_kind(dep.kind) else {
                bail!(
                    "{}: dependency {} has an unknown kind",
                    package.name,
                    dep.name
                );
            };
            deps.push(DeclaredDep {
                name: dep.name.clone(),
                rename: dep.rename.clone(),
                kind,
                target: dep.target.as_ref().map(ToString::to_string),
                optional: dep.optional,
                uses_default_features: dep.uses_default_features,
                features: dep.features.clone(),
            });
        }
        let manifest = package.manifest_path.as_std_path();
        let manifest_text =
            read(manifest).with_context(|| format!("reading {}", manifest.display()))?;
        let mut roots = Vec::new();
        let mut seen = BTreeSet::new();
        for target in &package.targets {
            let shipped = target.is_lib()
                || target.is_bin()
                || target.is_proc_macro()
                || target.is_rlib()
                || target.is_dylib()
                || target.is_cdylib()
                || target.is_staticlib();
            if !shipped || !seen.insert(target.src_path.clone()) {
                continue;
            }
            let path = target.src_path.as_std_path();
            let text =
                read(path).with_context(|| format!("reading crate root {}", path.display()))?;
            roots.push(SourceFile {
                path: relative(root, path),
                text,
            });
        }
        members.push(Member {
            name: package.name.to_string(),
            license: package.license.clone(),
            publishable: package
                .publish
                .as_ref()
                .is_none_or(|registries| !registries.is_empty()),
            deps,
            features: package.features.clone(),
            manifest_path: relative(root, manifest),
            manifest_text,
            roots,
        });
    }
    Ok(Workspace {
        members,
        registry_scan: Vec::new(),
        deny_toml: read(&root.join("deny.toml")).ok(),
        clippy_toml: read(&root.join("clippy.toml")).ok(),
    })
}

/// Reads every `crates/*/src/**/*.rs` file under `root` and keeps those containing `ToolRegistry::new`
/// (R12b, spec 00 §3.2 step 4).
///
/// # Errors
///
/// Fails when the directory walk or a read fails.
pub fn scan_registry_calls(root: &Path) -> anyhow::Result<Vec<SourceFile>> {
    let crates = root.join("crates");
    let mut found = Vec::new();
    if !crates.is_dir() {
        return Ok(found);
    }
    let mut crate_dirs: Vec<PathBuf> = std::fs::read_dir(&crates)
        .with_context(|| format!("listing {}", crates.display()))?
        .filter_map(Result::ok)
        .map(|e| e.path().join("src"))
        .filter(|p| p.is_dir())
        .collect();
    crate_dirs.sort();
    for src in crate_dirs {
        for entry in walkdir::WalkDir::new(&src).sort_by_file_name() {
            let entry = entry.with_context(|| format!("walking {}", src.display()))?;
            let path = entry.path();
            if !entry.file_type().is_file() || path.extension().is_none_or(|e| e != "rs") {
                continue;
            }
            let text = std::fs::read_to_string(path)
                .with_context(|| format!("reading {}", path.display()))?;
            if text.contains(REGISTRY_CALL) {
                found.push(SourceFile {
                    path: relative(root, path),
                    text,
                });
            }
        }
    }
    Ok(found)
}

/// The `cfg` values of a target triple, from `rustc --print cfg --target <triple>` (needs no standard library
/// for the target). [`graph`] evaluates `[target.'cfg(..)'.dependencies]` edges with them.
///
/// # Errors
///
/// Fails when rustc fails or prints a line that is not a `cfg`.
pub fn target_cfg(root: &Path, target: &str) -> anyhow::Result<Vec<Cfg>> {
    let rustc = std::env::var_os("RUSTC").unwrap_or_else(|| OsString::from("rustc"));
    let output = Command::new(rustc)
        .args(["--print", "cfg", "--target", target])
        .current_dir(root)
        .output()
        .context("spawning rustc --print cfg")?;
    if !output.status.success() {
        bail!(
            "rustc --print cfg --target {target} failed: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }
    parse_cfg(&String::from_utf8_lossy(&output.stdout))
}

/// Parses `rustc --print cfg` output, one `name` or `name="value"` per line.
///
/// # Errors
///
/// Fails on a line that is not a `cfg`.
pub fn parse_cfg(text: &str) -> anyhow::Result<Vec<Cfg>> {
    text.lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .map(|l| Cfg::from_str(l).with_context(|| format!("unexpected rustc cfg line: {l}")))
        .collect()
}

/// Builds the resolved graph of one target from `cargo metadata --filter-platform <target>` output (step 2).
/// `--filter-platform` drops packages only another platform needs, but an edge that is active on this
/// target for one kind (say `dev`) keeps its other kinds' `cfg(..)` entries, so every kind's `target` is
/// evaluated against `cfg` here and kinds of other platforms are dropped.
///
/// # Errors
///
/// Fails when the metadata has no resolve or refers to a package it does not list.
pub fn graph(meta: &Metadata, target: &str, cfg: &[Cfg]) -> anyhow::Result<Graph> {
    let resolve = meta
        .resolve
        .as_ref()
        .context("cargo metadata output has no resolve (was --no-deps passed?)")?;
    let members: BTreeSet<&cargo_metadata::PackageId> = meta.workspace_members.iter().collect();
    let by_id: HashMap<&cargo_metadata::PackageId, &cargo_metadata::Package> =
        meta.packages.iter().map(|p| (&p.id, p)).collect();
    let index: HashMap<&cargo_metadata::PackageId, usize> = resolve
        .nodes
        .iter()
        .enumerate()
        .map(|(i, n)| (&n.id, i))
        .collect();
    let mut packages = Vec::with_capacity(resolve.nodes.len());
    let mut edges = Vec::with_capacity(resolve.nodes.len());
    for node in &resolve.nodes {
        let package = by_id
            .get(&node.id)
            .with_context(|| format!("resolve node {} is not in packages", node.id))?;
        packages.push(Package {
            name: package.name.to_string(),
            version: package.version.to_string(),
            features: node.features.iter().map(ToString::to_string).collect(),
            member: members.contains(&node.id),
        });
        let mut out = Vec::new();
        for dep in &node.deps {
            let to = *index
                .get(&dep.pkg)
                .with_context(|| format!("resolve edge to unknown package {}", dep.pkg))?;
            let mut kinds = KindSet::EMPTY;
            for info in &dep.dep_kinds {
                let active = info
                    .target
                    .as_ref()
                    .is_none_or(|platform| platform.matches(target, cfg));
                if let Some(kind) = edge_kind(info.kind).filter(|_| active) {
                    kinds.insert(kind);
                }
            }
            if kinds != KindSet::EMPTY {
                out.push(Edge { to, kinds });
            }
        }
        edges.push(out);
    }
    Ok(Graph {
        target: target.to_owned(),
        packages,
        edges,
    })
}

/// Parses `cargo tree --prefix none --format "{p}|{f}"` output: one `name vX.Y.Z[ (…)]|feat,feat[ (*)]` line
/// per package occurrence. Repeated packages (marked `(*)`) are returned once per line, which is harmless for
/// the set lookups the rules do.
///
/// # Errors
///
/// Fails on a line that does not have the `{p}|{f}` shape.
pub fn parse_tree_packages(text: &str) -> anyhow::Result<Vec<TreePackage>> {
    let mut packages = Vec::new();
    for line in text.lines().map(str::trim).filter(|l| !l.is_empty()) {
        let (spec, features) = line
            .rsplit_once('|')
            .with_context(|| format!("unexpected cargo tree line (no `|`): {line}"))?;
        let features = features.trim().trim_end_matches("(*)").trim();
        let mut words = spec.split_whitespace();
        let (Some(name), Some(version)) = (words.next(), words.next()) else {
            bail!("unexpected cargo tree line (no name and version): {line}");
        };
        let Some(version) = version.strip_prefix('v') else {
            bail!("unexpected cargo tree version `{version}` in: {line}");
        };
        packages.push(TreePackage {
            name: name.to_owned(),
            version: version.to_owned(),
            features: features
                .split(',')
                .map(str::trim)
                .filter(|f| !f.is_empty())
                .map(str::to_owned)
                .collect(),
        });
    }
    Ok(packages)
}

/// Parses `cargo tree -i <pkg> --prefix depth --format "{p}"` output and returns the names at depth 1: the
/// direct parents of the inverted package.
#[must_use]
pub fn parse_tree_parents(text: &str) -> Vec<String> {
    text.lines()
        .filter_map(|line| {
            let digits = line.chars().take_while(char::is_ascii_digit).count();
            let (depth, rest) = line.split_at(digits);
            (depth == "1").then(|| rest.split_whitespace().next().map(str::to_owned))?
        })
        .collect()
}

/// The real [`TreeSource`]: runs `cargo tree` in the workspace and caches each answer.
#[derive(Debug)]
pub struct CargoTree {
    root: PathBuf,
    packages: BTreeMap<(String, String, TreeEdges), Vec<TreePackage>>,
    parents: BTreeMap<(String, String, String, String), Vec<String>>,
    /// Number of `cargo tree` invocations so far (reported in the summary line).
    pub runs: usize,
}

impl CargoTree {
    /// A runner for the workspace at `root`.
    #[must_use]
    pub fn new(root: &Path) -> Self {
        Self {
            root: root.to_path_buf(),
            packages: BTreeMap::new(),
            parents: BTreeMap::new(),
            runs: 0,
        }
    }

    fn run(&mut self, args: &[String]) -> anyhow::Result<(bool, String, String)> {
        self.runs += 1;
        let output = Command::new(cargo())
            .arg("tree")
            .args(args)
            .current_dir(&self.root)
            .output()
            .with_context(|| format!("spawning cargo tree {}", args.join(" ")))?;
        Ok((
            output.status.success(),
            String::from_utf8_lossy(&output.stdout).into_owned(),
            String::from_utf8_lossy(&output.stderr).into_owned(),
        ))
    }
}

impl TreeSource for CargoTree {
    fn packages(
        &mut self,
        krate: &str,
        target: &str,
        edges: TreeEdges,
    ) -> anyhow::Result<Vec<TreePackage>> {
        let key = (krate.to_owned(), target.to_owned(), edges);
        if let Some(cached) = self.packages.get(&key) {
            return Ok(cached.clone());
        }
        let args = tree_args(krate, target, TreeQuery::Packages(edges));
        let (ok, stdout, stderr) = self.run(&args)?;
        if !ok {
            bail!(
                "cargo tree {} failed ({OFFLINE_HINT}): {}",
                args.join(" "),
                stderr.trim()
            );
        }
        let parsed = parse_tree_packages(&stdout)?;
        self.packages.insert(key, parsed.clone());
        Ok(parsed)
    }

    fn parents(
        &mut self,
        krate: &str,
        target: &str,
        name: &str,
        version: &str,
    ) -> anyhow::Result<Vec<String>> {
        let key = (
            krate.to_owned(),
            target.to_owned(),
            name.to_owned(),
            version.to_owned(),
        );
        if let Some(cached) = self.parents.get(&key) {
            return Ok(cached.clone());
        }
        let spec = format!("{name}@{version}");
        let args = tree_args(krate, target, TreeQuery::Parents(&spec));
        let (ok, stdout, stderr) = self.run(&args)?;
        let parsed = if ok {
            parse_tree_parents(&stdout)
        } else if stderr.contains("did not match any packages") {
            Vec::new() // not in this crate's own closure
        } else {
            bail!(
                "cargo tree {} failed ({OFFLINE_HINT}): {}",
                args.join(" "),
                stderr.trim()
            );
        };
        self.parents.insert(key, parsed.clone());
        Ok(parsed)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const METADATA: &str = include_str!("../../testdata/dag/metadata/probe-all.json");
    const TREE: &str = include_str!("../../testdata/dag/metadata/tree-alpha-normal-dev.txt");
    const PARENTS: &str = include_str!("../../testdata/dag/metadata/tree-alpha-inverse-cfg-if.txt");
    const LINUX_CFG: &str =
        include_str!("../../testdata/dag/metadata/cfg-x86_64-unknown-linux-gnu.txt");

    fn fake_read(path: &Path) -> io::Result<String> {
        let text = path.to_string_lossy();
        if text.ends_with("Cargo.toml") {
            Ok("[package]\nname = \"x\"\n".to_owned())
        } else if text.ends_with(".rs") {
            Ok(format!("//! {text}\n#![forbid(unsafe_code)]\n"))
        } else {
            Err(io::Error::new(io::ErrorKind::NotFound, "absent"))
        }
    }

    #[test]
    fn declared_view_from_recorded_metadata() {
        let meta = MetadataCommand::parse(METADATA).unwrap();
        let ws = declared(&meta, &fake_read).unwrap();
        let names: Vec<_> = ws.members.iter().map(|m| m.name.as_str()).collect();
        assert_eq!(names, ["alpha", "beta", "delta", "gamma"]);
        let alpha = ws.member("alpha").unwrap();
        assert_eq!(alpha.manifest_path, "alpha/Cargo.toml");
        assert_eq!(alpha.license.as_deref(), Some("MIT OR Apache-2.0"));
        assert!(!alpha.publishable);
        assert!(ws.member("beta").unwrap().publishable);
        let roots: Vec<_> = alpha.roots.iter().map(|r| r.path.as_str()).collect();
        assert_eq!(roots, ["alpha/src/lib.rs", "alpha/src/main.rs"]);
        let dep = |name: &str, kind: EdgeKind| {
            alpha
                .deps
                .iter()
                .find(|d| d.name == name && d.kind == kind)
                .unwrap()
        };
        assert_eq!(dep("beta", EdgeKind::Normal).rename, None);
        assert!(
            dep("gamma", EdgeKind::Dev)
                .features
                .contains(&"extra".to_owned())
        );
        let delta = dep("delta", EdgeKind::Normal);
        assert!(delta.optional && !delta.uses_default_features);
        assert_eq!(dep("cfg-if", EdgeKind::Build).kind, EdgeKind::Build);
        // target-specific edges are part of the declared graph
        assert_eq!(
            dep("gamma", EdgeKind::Normal).target.as_deref(),
            Some("cfg(windows)")
        );
        // implicit feature of the optional dependency
        assert_eq!(alpha.features["delta"], ["dep:delta"]);
        assert!(ws.deny_toml.is_none() && ws.clippy_toml.is_none());
    }

    #[test]
    fn resolved_graph_from_recorded_metadata() {
        // `--filter-platform x86_64-unknown-linux-gnu` prints exactly this for the probe workspace: the
        // alpha -> gamma edge stays for its dev kind and keeps its cfg(windows) normal kind, which graph() drops
        let meta = MetadataCommand::parse(METADATA).unwrap();
        let cfg = parse_cfg(LINUX_CFG).unwrap();
        let g = graph(&meta, "x86_64-unknown-linux-gnu", &cfg).unwrap();
        let alpha = g.member_index("alpha").unwrap();
        let normal: Vec<_> = g
            .normal_closure(alpha)
            .nodes()
            .map(|i| g.packages[i].name.clone())
            .collect();
        assert!(normal.contains(&"beta".to_owned()) && normal.contains(&"delta".to_owned()));
        // the cfg(windows) edge is filtered out on Linux, the dev edge is not normal
        assert!(!normal.contains(&"gamma".to_owned()));
        let dev: Vec<_> = g
            .dev_closure(alpha)
            .nodes()
            .map(|i| g.packages[i].name.clone())
            .collect();
        assert_eq!(dev, ["gamma"]);
        let build = g.build_closure(&g.normal_closure(alpha));
        let cfg_if = build
            .nodes()
            .map(|i| &g.packages[i])
            .find(|p| p.name == "cfg-if")
            .unwrap();
        assert!(!cfg_if.member);
        assert!(
            g.packages[g.member_index("gamma").unwrap()]
                .features
                .contains("extra")
        );
        assert!(MetadataCommand::parse("{}").is_err());
        // the same metadata evaluated for Windows keeps the cfg(windows) normal edge
        let windows =
            parse_cfg("target_os=\"windows\"\nwindows\ntarget_family=\"windows\"").unwrap();
        let gw = graph(&meta, "x86_64-pc-windows-msvc", &windows).unwrap();
        let alpha = gw.member_index("alpha").unwrap();
        let gamma = gw.member_index("gamma").unwrap();
        assert!(gw.normal_closure(alpha).contains(gamma));
        assert!(parse_cfg("not a cfg ===").is_err());
    }

    #[test]
    fn tree_lines_parse_to_packages_and_features() {
        let packages = parse_tree_packages(TREE).unwrap();
        let alpha = &packages[0];
        assert_eq!(
            (alpha.name.as_str(), alpha.version.as_str()),
            ("alpha", "0.1.0")
        );
        let gamma = packages.iter().find(|p| p.name == "gamma").unwrap();
        assert!(gamma.features.contains("extra"));
        let deduped = parse_tree_packages(
            "proc-macro2 v1.0.107|default,proc-macro (*)\nunicode-ident v1.0.27|\n",
        )
        .unwrap();
        assert_eq!(deduped[0].features.len(), 2);
        assert!(deduped[1].features.is_empty());
        assert!(parse_tree_packages("garbage").is_err());
        assert!(parse_tree_packages("name|f").is_err());
        assert!(parse_tree_packages("name 1.0|f").is_err());
    }

    #[test]
    fn inverse_tree_yields_direct_parents() {
        assert_eq!(parse_tree_parents(PARENTS), ["alpha"]);
        assert_eq!(
            parse_tree_parents("0cc v1.0.0\n1ring v0.17.14\n2b v0.1.0\n1esaxx-rs v0.1.10\n"),
            ["ring", "esaxx-rs"]
        );
        assert!(parse_tree_parents("").is_empty());
    }

    #[test]
    fn metadata_runs_locked_and_offline() {
        let host = metadata_options(None);
        assert_eq!(host, ["--locked", "--offline"]);
        let filtered = metadata_options(Some("aarch64-unknown-linux-gnu"));
        assert_eq!(
            filtered,
            [
                "--locked",
                "--offline",
                "--filter-platform",
                "aarch64-unknown-linux-gnu"
            ]
        );
    }

    #[test]
    fn cargo_tree_runs_locked_and_offline() {
        let packages = tree_args(
            "zaamin-core",
            "x86_64-apple-darwin",
            TreeQuery::Packages(TreeEdges::NormalDev),
        );
        let parents = tree_args(
            "nuqta-embed",
            "x86_64-unknown-linux-gnu",
            TreeQuery::Parents("cc@1.2.0"),
        );
        for args in [&packages, &parents] {
            for flag in ["--locked", "--offline", "--all-features"] {
                assert!(args.iter().any(|a| a == flag), "{flag} missing: {args:?}");
            }
        }
        assert_eq!(
            packages.join(" "),
            "-p zaamin-core --target x86_64-apple-darwin --edges normal,dev --all-features --locked --offline \
             --prefix none --format {p}|{f}"
        );
        assert_eq!(
            parents.join(" "),
            format!(
                "-p nuqta-embed --target x86_64-unknown-linux-gnu --edges {} --all-features --locked --offline \
                 --prefix depth --format {{p}} -i cc@1.2.0",
                TreeEdges::NormalBuild.as_arg()
            )
        );
    }

    #[test]
    fn relative_paths_use_forward_slashes() {
        assert_eq!(
            relative(Path::new("/ws"), Path::new("/ws/crates/a/src/lib.rs")),
            "crates/a/src/lib.rs"
        );
        assert_eq!(
            relative(Path::new("/ws"), Path::new("/elsewhere/x")),
            "/elsewhere/x"
        );
    }

    /// Slow tier (`--profile slow`): these run the real `cargo tree` on the real workspace, the path
    /// `cargo xtask dag` takes only when the unified graph has a hit (none at M0).
    mod slow {
        use super::super::{CargoTree, workspace_root};
        use crate::dag::GRAPH_TARGETS;
        use crate::dag::model::{TreeEdges, TreePackage, TreeSource};

        fn features_of<'a>(packages: &'a [TreePackage], name: &str) -> Vec<&'a str> {
            let package = packages
                .iter()
                .find(|p| p.name == name)
                .unwrap_or_else(|| panic!("{name} missing from the tree"));
            package.features.iter().map(String::as_str).collect()
        }

        /// Probe PZ-00-1 (spec 00 §3.2 step 3), kept as a regression test: `cargo tree -p` works
        /// for every graph target although only the host's standard library is installed, and it
        /// reports the selected package's own features. `xtask` enables serde_json's
        /// `unbounded_depth` (through cargo_metadata); a workspace-unified answer would show it under
        /// `daromadar-types` too.
        #[test]
        fn cargo_tree_is_per_package_on_every_graph_target() {
            let mut trees = CargoTree::new(&workspace_root().unwrap());
            for target in GRAPH_TARGETS {
                let types = trees
                    .packages("daromadar-types", target, TreeEdges::Normal)
                    .unwrap();
                assert!(
                    types.iter().any(|p| p.name == "daromadar-types"),
                    "{target}"
                );
                assert!(
                    !features_of(&types, "serde_json").contains(&"unbounded_depth"),
                    "{target}: daromadar-types got a workspace-unified feature set"
                );
                let xtask = trees.packages("xtask", target, TreeEdges::Normal).unwrap();
                assert!(
                    features_of(&xtask, "serde_json").contains(&"unbounded_depth"),
                    "{target}: xtask should enable serde_json/unbounded_depth"
                );
            }
            assert_eq!(trees.runs, 2 * GRAPH_TARGETS.len());
            // Answers are cached: asking again runs nothing.
            trees
                .packages("daromadar-types", GRAPH_TARGETS[0], TreeEdges::Normal)
                .unwrap();
            assert_eq!(trees.runs, 2 * GRAPH_TARGETS.len());
        }
    }
}
