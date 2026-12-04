//! `cargo xtask invariants [--milestone <Mn>] [--listed]`: checks spec 14's `INV-NN` and `SEC-*` ids
//! against `xtask/redteam.toml`, spec 11 §10.2 and the red-team tests in the tree (spec 11 §10.3).
//!
//! It reads text only and builds nothing. Each of these fails the run:
//! 1. an `INV-NN` heading of spec 14 that no catalogue row cites in its Inv column (and a row citing an
//!    invariant spec 14 does not define);
//! 2. a SEC id of spec 14 without a `redteam.toml` row, a row whose id spec 14 does not define, a duplicate
//!    row, or a milestone that differs from spec 11 §10.2's placement;
//! 3. a required row without its test: a `#[test]` / `#[tokio::test]` function, or an item with a
//!    `compile_fail` doctest inside `#[cfg(doctest)] pub mod redteam` ([`scan::doctest_files`]), named
//!    after the lowercase id (`sec_apr_03` or `sec_apr_03_…`), in a file with a `redteam` path component,
//!    in each location its tiers need ([`check::Need`]);
//! 4. a function or doctest item named `sec_*` in a red-team file that matches no SEC id (an orphan).
//!
//! The required set is every row whose milestone `redteam.toml` lists as `closed`, plus the rows of
//! `--milestone <Mn>` (the milestone being closed); the L tier of a mixed row is required only at M8. Other
//! rows without their tests are printed as pending and do not fail. With `--milestone <Mn>` it also checks
//! the probe part of the close (spec 11 §7.3 item 5): it fails while `xtask/probes.toml` holds a probe that
//! keeps `<Mn>` from closing ([`check_probes`]). `--listed` (in `verify --full`) also asks cargo whether it
//! builds every found test ([`listed`]).

pub mod catalogue;
pub mod check;
pub mod listed;
pub mod scan;

use std::path::Path;

use anyhow::{Context as _, bail};
use clap::Args;

use crate::output;
use crate::probes::registry::{Registry, is_milestone};
use crate::probes::{REGISTRY_PATH, load_registry};
use crate::root::workspace_root;
use crate::verify::exec::SystemExec;

/// Arguments of `cargo xtask invariants`.
#[derive(Debug, Clone, Default, Args)]
pub struct InvariantsArgs {
    /// Also require the rows of this milestone (the one being closed), and fail while a probe keeps it
    /// from closing.
    #[arg(long, value_name = "MN")]
    pub milestone: Option<String>,
    /// Cross-check every found test against `cargo nextest list` and the doctest lists.
    #[arg(long)]
    pub listed: bool,
}

/// Reads spec 14, spec 11 §10.2, `xtask/redteam.toml` and the red-team files of the tree at `root`.
///
/// # Errors
///
/// When a file cannot be read, `redteam.toml` is not valid TOML of its shape, or the tree cannot be walked.
pub fn load(root: &Path) -> anyhow::Result<check::Inputs> {
    let read = |rel: &str| {
        std::fs::read_to_string(root.join(rel)).with_context(|| format!("reading {rel}"))
    };
    let (threat_model, mut parse_problems) =
        catalogue::parse_threat_model(&read(catalogue::SPEC14_PATH)?);
    let (placement, problems) = catalogue::parse_placement(&read(catalogue::SPEC11_PATH)?);
    parse_problems.extend(problems);
    let (redteam, problems) = catalogue::parse_redteam(&read(catalogue::REDTEAM_PATH)?)?;
    parse_problems.extend(problems);
    let found = scan::scan_tree(root)?;
    Ok(check::Inputs {
        threat_model,
        placement,
        redteam,
        found,
        parse_problems,
    })
}

/// Runs the invariant check on the workspace.
///
/// # Errors
///
/// When `--milestone` names no milestone, any of checks 1 to 4 fails, a probe keeps the milestone from
/// closing ([`check_probes`]), or `--listed` finds a test that cargo does not list.
pub fn run(args: InvariantsArgs) -> anyhow::Result<()> {
    let root = workspace_root();
    let milestone = args.milestone.as_deref();
    if let Some(m) = milestone
        && !is_milestone(m)
    {
        bail!("--milestone {m}: not a milestone (P, M0 … M8)");
    }
    let inputs = load(&root)?;
    let report = check::check(&inputs, milestone);
    for line in check::pending_lines(&report.pending) {
        output::notice(&format!("invariants: {line}"));
    }
    for error in &report.errors {
        output::notice(&format!("invariants: {error}"));
    }
    let mut failures = Vec::new();
    if !report.errors.is_empty() {
        failures.push(format!(
            "{} problem(s) in the red-team catalogue, placement or tests (spec 11 §10.3)",
            report.errors.len()
        ));
    }
    if let Some(m) = milestone {
        let registry = load_registry(&root.join(REGISTRY_PATH))?;
        if let Err(e) = check_probes(&registry, m) {
            failures.push(e.to_string());
        }
    }
    if args.listed && report.errors.is_empty() {
        let unlisted = listed::check_listed(&mut SystemExec::new(), &inputs.found)?;
        for line in &unlisted {
            output::notice(&format!("invariants: {line}"));
        }
        if !unlisted.is_empty() {
            failures.push(format!(
                "{} red-team test(s) not built by cargo",
                unlisted.len()
            ));
        }
    }
    if !failures.is_empty() {
        bail!("{}", failures.join("; "));
    }
    output::notice(&format!(
        "invariants: ok: {} invariants cited, {} SEC rows placed, {} required rows have their tests, {} pending",
        inputs.threat_model.invariants.len(),
        report.rows,
        report.required,
        report.pending.len()
    ));
    Ok(())
}

/// The probe part of a milestone close (spec 11 §7.3 item 5, decision 62): fails while a probe that
/// names `milestone` or one of its branches is `pending`, or one named by a `:close` consumer is
/// `not-run` ([`Registry::close_blockers`]); each such probe is printed first.
///
/// # Errors
///
/// Fails when `milestone` is not `P` or `M0` … `M8`, or when any probe blocks its close.
pub fn check_probes(registry: &Registry, milestone: &str) -> anyhow::Result<()> {
    if !is_milestone(milestone) {
        bail!("--milestone {milestone}: not a milestone (P, M0 … M8)");
    }
    let blockers = registry.close_blockers(milestone);
    for blocker in &blockers {
        output::notice(&format!("invariants: {blocker}"));
    }
    if !blockers.is_empty() {
        bail!(
            "{milestone} cannot close: {} probe(s) in {REGISTRY_PATH} are not settled (spec 11 §7.3 item 5)",
            blockers.len()
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The repository passes the plain check: catalogue, registry, placement and tests agree, and only
    /// rows of open milestones lack tests.
    #[test]
    fn the_repository_passes_the_plain_check() {
        let inputs = load(&workspace_root()).unwrap();
        let report = check::check(&inputs, None);
        assert!(report.errors.is_empty(), "{:#?}", report.errors);
        assert_eq!(report.rows, inputs.redteam.row.len());
        assert!(run(InvariantsArgs::default()).is_ok());
        // M2's 50 rows are placed and the existing SEC-DSP-03 tests are found.
        let m2 = inputs
            .redteam
            .row
            .iter()
            .filter(|r| r.milestone == "M2")
            .count();
        assert_eq!(m2, 50);
        assert!(
            inputs
                .found
                .iter()
                .any(|f| f.name.starts_with("sec_dsp_03_") && f.package == "xtask")
        );
    }

    #[test]
    fn a_bad_milestone_is_refused() {
        let args = InvariantsArgs {
            milestone: Some("m2-slice".to_owned()),
            listed: false,
        };
        let err = run(args).unwrap_err().to_string();
        assert!(err.contains("not a milestone"), "{err}");
    }

    fn registry(status: &str, consumer: &str) -> Registry {
        Registry::parse(&format!(
            "[groups]\nC = \"c\"\n[[probe]]\nid = \"PC-4\"\ngroup = \"C\"\nstatus = \"{status}\"\n\
             consumers = [\"{consumer}\"]\n[[probe]]\nid = \"PC-7\"\ngroup = \"C\"\nstatus = \"confirmed\"\n\
             consumers = [\"M2:close\"]\n"
        ))
        .unwrap()
    }

    #[test]
    fn a_pending_or_unrun_close_probe_fails_the_close() {
        for (status, consumer) in [
            ("pending", "M2:close"),
            ("not-run", "M2:close"),
            ("pending", "M2"),
            ("pending", "m2-slice:close"),
            ("not-run", "m2-slice:close"),
        ] {
            let err = check_probes(&registry(status, consumer), "M2").unwrap_err();
            assert!(
                err.to_string().starts_with("M2 cannot close: 1 probe(s)"),
                "{status} {consumer}: {err}"
            );
        }
    }

    #[test]
    fn settled_probes_and_other_milestones_let_the_close_pass() {
        for (status, consumer) in [
            ("confirmed", "M2:close"),
            ("refuted", "M2:close"),
            ("changed", "M2:close"),
            ("not-run", "M2"),
            ("pending", "M3:close"),
            ("pending", "m3-nuqta-core:close"),
            ("pending", "M6"),
        ] {
            assert!(
                check_probes(&registry(status, consumer), "M2").is_ok(),
                "{status} {consumer}"
            );
        }
    }

    #[test]
    fn the_milestone_must_be_one_that_closes() {
        let r = registry("confirmed", "M2:close");
        for bad in ["m2-slice", "M2:close", "M9", ""] {
            let err = check_probes(&r, bad).unwrap_err().to_string();
            assert!(err.contains("not a milestone"), "{bad}: {err}");
        }
        assert!(check_probes(&r, "P").is_ok());
    }

    /// On the repository, `--milestone` fails exactly while a row of that milestone lacks its test or the
    /// registry has a probe that blocks that close; M1 has closed, so nothing blocks it.
    #[test]
    fn the_close_check_runs_on_the_repository() {
        let root = workspace_root();
        let registry = load_registry(&root.join(REGISTRY_PATH)).unwrap();
        let inputs = load(&root).unwrap();
        let args = InvariantsArgs {
            milestone: Some("M2".to_owned()),
            listed: false,
        };
        let rows_missing = !check::check(&inputs, Some("M2")).errors.is_empty();
        assert_eq!(
            run(args).is_err(),
            rows_missing || !registry.close_blockers("M2").is_empty()
        );
        assert!(registry.close_blockers("M1").is_empty());
        assert!(check::check(&inputs, Some("M1")).errors.is_empty());
    }
}
