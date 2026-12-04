//! `cargo xtask invariants [--milestone <Mn>] [--listed]`: checks spec 14's `INV-NN` and `SEC-*` ids
//! against `xtask/redteam.toml` and the red-team tests in the tree (spec 11 §10.3). Milestone M2;
//! until then that part is a stub.
//!
//! With `--milestone <Mn>` (the milestone being closed) it already checks the probe part of the close
//! (spec 11 §7.3 item 5): it fails while `xtask/probes.toml` holds a probe that keeps `<Mn>` from
//! closing ([`check_probes`]).

use anyhow::bail;
use clap::Args;

use crate::output;
use crate::probes::registry::{Registry, is_milestone};
use crate::probes::{REGISTRY_PATH, load_registry};
use crate::root::workspace_root;
use crate::stub;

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

/// Runs the invariant check.
///
/// # Errors
///
/// Fails when `--milestone` names no milestone or a probe keeps it from closing ([`check_probes`]);
/// once implemented, also when a required row has no test, an id is unknown or a test is orphaned.
pub fn run(args: InvariantsArgs) -> anyhow::Result<()> {
    if let Some(milestone) = args.milestone.as_deref() {
        let registry = load_registry(&workspace_root().join(REGISTRY_PATH))?;
        check_probes(&registry, milestone)?;
    }
    stub::not_yet_implemented("invariants", "M2")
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

    #[test]
    fn stub_succeeds() {
        assert!(run(InvariantsArgs::default()).is_ok());
        let listed = InvariantsArgs {
            listed: true,
            ..InvariantsArgs::default()
        };
        assert!(run(listed).is_ok());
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

    /// On the repository, `--milestone` fails exactly while the registry has a probe that blocks
    /// that close; M1 has closed, so nothing blocks it.
    #[test]
    fn the_close_check_runs_on_the_repository() {
        let registry = load_registry(&workspace_root().join(REGISTRY_PATH)).unwrap();
        for milestone in ["M1", "M2"] {
            let args = InvariantsArgs {
                milestone: Some(milestone.to_owned()),
                listed: false,
            };
            assert_eq!(
                run(args).is_err(),
                !registry.close_blockers(milestone).is_empty(),
                "{milestone}"
            );
        }
        assert!(registry.close_blockers("M1").is_empty());
    }
}
