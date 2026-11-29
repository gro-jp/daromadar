//! `cargo xtask dag [--target <triple>]... [--json]`: checks the crate dependency rules R1–R12 of spec 00 §3.1
//! over the full workspace graph, as spec 00 §3.2 describes. Milestone M0; run by every `cargo xtask verify`
//! (spec 11 §6.4, §7.1).
//!
//! What one run does:
//!
//! 1. **Declared graph** — `cargo metadata --all-features --locked --offline`: every member's dependency entries (all
//!    kinds, all `[target.*]` tables, optional ones included) and `[features]` tables → R1, R4, R5, R6, R8,
//!    R12a. The member list is also compared with spec 00 §2's crate map and with `crate::crates::CRATES`
//!    (names and kinds; `MAP`, spec 11 §6.2).
//! 2. **Resolved graph per target** — `cargo metadata --filter-platform <triple>` for every triple of
//!    [`GRAPH_TARGETS`] (or each `--target`): normal, dev and build closures → R2, R7, R12a (closure).
//! 3. **Per-package resolution** — `cargo tree -p <crate> --target <triple> …`, run only to confirm a hit of
//!    step 2 or to read the real feature set of a crate → R2 confirmation, R3, R8(d), R9. A step-2 hit that
//!    step 3 does not confirm is printed as `warning (unified-only)` and does not fail the run.
//! 4. **Manifest and source text** — member manifests, crate roots, `crates/*/src/**/*.rs`, `deny.toml`,
//!    `clippy.toml` → R10, R11, R12b, R12c.
//!
//! It exits 0 when no rule is violated and 1 otherwise. Violations go to standard output, one line each (or
//! one JSON array with `--json`); the summary line goes to standard error.
//!
//! Code layout (spec 00 §3.2): [`model`] (the in-memory graph types), [`load`] (Cargo and file input),
//! [`rules`] (the constant tables and one function per rule group), [`report`] (output).

pub mod load;
pub mod model;
pub mod report;
pub mod rules;

use clap::Args;

use crate::output;
use model::{Graph, TreeSource, Workspace};
use report::Report;

/// The target triples checked when no `--target` is given (spec 00 §3.2; the same list as `deny.toml`
/// `[graph] targets`).
pub const GRAPH_TARGETS: &[&str] = &[
    "x86_64-apple-darwin",
    "aarch64-apple-darwin",
    "x86_64-unknown-linux-gnu",
    "aarch64-unknown-linux-gnu",
];

/// Arguments of `cargo xtask dag`.
#[derive(Debug, Clone, Default, Args)]
pub struct DagArgs {
    /// Check only this target triple (repeatable). Default: every triple of spec 00's
    /// `GRAPH_TARGETS`.
    #[arg(long = "target", value_name = "TRIPLE")]
    pub targets: Vec<String>,
    /// Print violations as JSON instead of one line each.
    #[arg(long)]
    pub json: bool,
}

/// Runs every rule on an already-loaded workspace: the declared and text rules once, the resolved rules once
/// per graph. Unit tests call this with fixtures; [`run`] with what Cargo printed.
///
/// # Errors
///
/// Fails when a per-package resolution cannot be produced.
pub fn check(
    ws: &Workspace,
    graphs: &[Graph],
    trees: &mut dyn TreeSource,
    crate_map: bool,
) -> anyhow::Result<Report> {
    let mut report = Report::default();
    if crate_map {
        report.extend(rules::check_crate_map(ws));
    }
    report.extend(rules::check_declared(ws));
    for graph in graphs {
        report.extend(rules::check_resolved(ws, graph, trees)?);
    }
    Ok(report)
}

/// The triples to check: the `--target` values, or [`GRAPH_TARGETS`].
fn targets(args: &DagArgs) -> Vec<String> {
    if args.targets.is_empty() {
        GRAPH_TARGETS.iter().map(|t| (*t).to_owned()).collect()
    } else {
        args.targets.clone()
    }
}

/// Runs the DAG check on the workspace this xtask was built from.
///
/// # Errors
///
/// Fails when Cargo or rustc fails, or when any rule is violated (exit status 1).
pub fn run(args: DagArgs) -> anyhow::Result<()> {
    let root = load::workspace_root()?;
    let meta = load::metadata(&root, None)?;
    let mut ws = load::declared(&meta, &load::read_file)?;
    let workspace_root = meta.workspace_root.clone().into_std_path_buf();
    ws.registry_scan = load::scan_registry_calls(&workspace_root)?;
    let targets = targets(&args);
    let mut graphs = Vec::with_capacity(targets.len());
    for target in &targets {
        let cfg = load::target_cfg(&workspace_root, target)?;
        let resolved = load::metadata(&workspace_root, Some(target))?;
        graphs.push(load::graph(&resolved, target, &cfg)?);
    }
    let mut trees = load::CargoTree::new(&workspace_root);
    let report = check(&ws, &graphs, &mut trees, true)?;
    if args.json {
        output::line(&report.json()?);
    } else {
        for line in report.lines() {
            output::line(&line);
        }
    }
    let errors = report.error_count();
    let summary = format!(
        "xtask dag: {} members, {} target(s) [{}], {} cargo tree run(s): {} violation(s), {} unified-only warning(s)",
        ws.members.len(),
        targets.len(),
        targets.join(", "),
        trees.runs,
        errors,
        report.warning_count()
    );
    output::notice(&summary);
    if errors > 0 {
        anyhow::bail!("{errors} crate-graph rule violation(s) (spec 00 §3.1)");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_targets_are_the_graph_targets() {
        assert_eq!(targets(&DagArgs::default()), GRAPH_TARGETS);
        let one = DagArgs {
            targets: vec!["aarch64-apple-darwin".to_owned()],
            json: false,
        };
        assert_eq!(targets(&one), ["aarch64-apple-darwin"]);
    }

    #[test]
    fn graph_targets_match_deny_toml() {
        let deny: toml::Table = toml::from_str(include_str!("../../../deny.toml")).unwrap();
        let listed: Vec<&str> = deny["graph"]["targets"]
            .as_array()
            .unwrap()
            .iter()
            .map(|v| v.as_str().unwrap())
            .collect();
        assert_eq!(listed, GRAPH_TARGETS);
    }
}
