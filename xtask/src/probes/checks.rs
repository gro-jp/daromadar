//! Automatic checks of probe runs: one evaluator per group C and M registry id (spec 11 §3.2
//! "evaluates the automatic checks").
//!
//! An evaluator reads a [`ProbeRun`] (its own captures) and, through [`CheckInputs`], the captures
//! of the probes it depends on ([`plan::ProbePlan::depends_on`]), and returns a [`Verdict`]:
//!
//! - [`Status::Pass`]: the evidence answers the question unambiguously and matches what the spec
//!   currently assumes (the evaluator's doc names that assumption). The owner sets the registry
//!   status to `confirmed`.
//! - [`Status::Fail`]: the evidence answers the question unambiguously and contradicts the
//!   assumption. The owner sets `refuted` or `changed` and updates the owning spec first (spec 11
//!   §3.2).
//! - [`Status::NeedsHuman`]: the evidence is incomplete, ambiguous, or the question asks for a
//!   recording or a judgement (a wire shape, a baseline). The verdict lists what was observed.
//!
//! No evaluator edits `xtask/probes.toml`; the owner writes `status` and the one-line `result`
//! from the verdict ([`Verdict::summary`] is written to fit that line).
//!
//! Evidence is short and scrub-safe: field names, counts, status strings, version strings, exit
//! codes, header names and protocol versions. It never contains a token, an `Authorization`
//! value, an e-mail address, an account or organisation id, or a path under the home directory
//! (the raw capture keeps those, and only `fixtures scrub` output is committed). [`evidence`]
//! enforces that: every label and observed text is scrubbed and clipped.
//!
//! Modules: [`claude`] (group C evaluators), [`mcp`] (group M evaluators and server-log helpers),
//! [`stream`] (the lenient stream-json reader), [`records`] (the record lines of the turn-less
//! methods, in the runner's shapes), [`evidence`] (scrubbing and the verdict builder), [`plan`]
//! (how each probe runs). Unit tests run over the synthetic artifacts of
//! `xtask/testdata/probes-checks/` (none of them is real vendor output).

pub mod claude;
pub mod evidence;
pub mod mcp;
#[cfg(test)]
mod outside_tests;
pub mod plan;
pub mod records;
pub mod stream;
#[cfg(test)]
pub(crate) mod testkit;

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use super::run::capture::ProbeRun;

/// Every probe prompt is shorter than this (spec 11 §3.2: "each prompt under 200 characters").
pub const MAX_PROMPT_CHARS: usize = 200;

/// The certified Claude version the probes confirm facts against (spec 05 §5, spec 11 §3.2).
pub const CERTIFIED_CLAUDE_VERSION: &str = "2.1.332";

/// The outcome class of a check.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Status {
    /// Answered, matches the spec's assumption.
    Pass,
    /// Answered, contradicts the spec's assumption.
    Fail,
    /// Not answerable automatically; see the evidence.
    NeedsHuman,
}

/// One observed fact.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Evidence {
    /// What was looked at (`init.tools`, `exit code`, `initialize.protocolVersion`).
    pub label: String,
    /// What was seen (short, scrub-safe).
    pub observed: String,
    /// Where: `<variant>/<file>[:<line>]` relative to the run's raw directory.
    pub source: String,
}

/// The result of one evaluator.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Verdict {
    /// Registry id.
    pub probe: String,
    /// Outcome class.
    pub status: Status,
    /// One line for the registry `result` field.
    pub summary: String,
    /// What was observed.
    pub evidence: Vec<Evidence>,
}

impl Verdict {
    /// A `NeedsHuman` verdict with a summary and no evidence yet.
    pub fn needs_human(probe: &str, summary: impl Into<String>) -> Self {
        Self {
            probe: probe.to_owned(),
            status: Status::NeedsHuman,
            summary: summary.into(),
            evidence: Vec::new(),
        }
    }
}

/// What an evaluator may read besides its own run.
#[derive(Debug, Clone, Copy)]
pub struct CheckInputs<'a> {
    /// Runs of other probes by id: those of this invocation, else the newest usable run on disk of each
    /// id in the plan's `depends_on`. A run that was cut short, or that was made with another CLI binary or data
    /// directory, is not among them, but for a session that was resumed because there was no better one.
    pub runs: &'a BTreeMap<String, ProbeRun>,
    /// The probe tool names (`server::tools::expected_tools`), as `expected_tools` of the init gate.
    pub expected_tools: &'a [String],
    /// The certified CLI version the init gate compares against.
    pub certified_version: &'a str,
}

/// An evaluator.
pub type Evaluator = fn(&ProbeRun, &CheckInputs<'_>) -> Verdict;

/// The evaluator of every group C and M id.
pub const EVALUATORS: &[(&str, Evaluator)] = &[
    ("PC-1", claude::pc_1),
    ("PC-2", claude::pc_2),
    ("PC-3", claude::pc_3),
    ("PC-4", claude::pc_4),
    ("PC-5", claude::pc_5),
    ("PC-6", claude::pc_6),
    ("PC-7", claude::pc_7),
    ("PC-8", claude::pc_8),
    ("PC-9", claude::pc_9),
    ("PC-10", claude::pc_10),
    ("PC-11", claude::pc_11),
    ("PC-12", claude::pc_12),
    ("PC-13", claude::pc_13),
    ("PC-14", claude::pc_14),
    ("P-CL-07", claude::p_cl_07),
    ("P-CL-10", claude::p_cl_10),
    ("P-CL-12", claude::p_cl_12),
    ("P-CL-13", claude::p_cl_13),
    ("P-CL-19", claude::p_cl_19),
    ("P-CL-20", claude::p_cl_20),
    ("P-SYS-01", claude::p_sys_01),
    ("PM-1", mcp::pm_1),
    ("PM-2", mcp::pm_2),
    ("PR-16-01", mcp::pr_16_01),
    ("PR-16-01b", mcp::pr_16_01b),
    ("PR-16-02", mcp::pr_16_02),
    ("PR-16-03", mcp::pr_16_03),
    ("PR-16-04", mcp::pr_16_04),
    ("PR-16-06", mcp::pr_16_06),
    ("PR-16-07", mcp::pr_16_07),
    ("PR-16-08", mcp::pr_16_08),
    ("PR-16-09", mcp::pr_16_09),
    ("PR-16-11", mcp::pr_16_11),
    ("PR-16-12", mcp::pr_16_12),
];

/// The evaluator of a registry id.
pub fn evaluator(id: &str) -> Option<Evaluator> {
    EVALUATORS.iter().find(|(i, _)| *i == id).map(|(_, f)| *f)
}

/// Runs the evaluator of `run.probe`; an id without one gets a `NeedsHuman` verdict.
pub fn evaluate(run: &ProbeRun, inputs: &CheckInputs<'_>) -> Verdict {
    match evaluator(&run.probe) {
        Some(check) => check(run, inputs),
        None => Verdict::needs_human(&run.probe, "no automatic check for this probe"),
    }
}

/// Combines per-part statuses: Fail if any part fails, Pass if there is at least one part and all
/// pass, NeedsHuman otherwise.
pub fn combine(statuses: impl IntoIterator<Item = Status>) -> Status {
    let mut any = false;
    let mut all_pass = true;
    for status in statuses {
        any = true;
        match status {
            Status::Fail => return Status::Fail,
            Status::NeedsHuman => all_pass = false,
            Status::Pass => {}
        }
    }
    if any && all_pass {
        Status::Pass
    } else {
        Status::NeedsHuman
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use super::*;
    use crate::probes::{REGISTRY_PATH, load_registry};

    fn cm_ids() -> BTreeSet<String> {
        let root = crate::verify::exec::workspace_root();
        let registry = load_registry(&root.join(REGISTRY_PATH)).unwrap();
        registry
            .probes
            .iter()
            .filter(|p| p.group == "C" || p.group == "M")
            .map(|p| p.id.clone())
            .collect()
    }

    #[test]
    fn every_group_c_and_m_entry_has_one_evaluator_and_one_plan() {
        let ids = cm_ids();
        let evaluators: BTreeSet<String> =
            EVALUATORS.iter().map(|(i, _)| (*i).to_owned()).collect();
        let plans: BTreeSet<String> = plan::PLANS.iter().map(|p| p.id.to_owned()).collect();
        assert_eq!(evaluators.len(), EVALUATORS.len(), "duplicate evaluator id");
        assert_eq!(plans.len(), plan::PLANS.len(), "duplicate plan id");
        assert_eq!(evaluators, ids);
        assert_eq!(plans, ids);
    }

    #[test]
    fn every_prompt_is_under_200_characters() {
        for probe in plan::PLANS {
            for variant in probe.variants {
                if let Some(prompt) = plan::prompt_of(variant) {
                    assert!(
                        prompt.chars().count() < MAX_PROMPT_CHARS,
                        "{} {}: {} chars",
                        probe.id,
                        variant.name,
                        prompt.chars().count()
                    );
                }
            }
        }
    }

    #[test]
    fn no_plan_starts_more_turns_than_its_registry_entry_reserves() {
        let root = crate::verify::exec::workspace_root();
        let registry = load_registry(&root.join(REGISTRY_PATH)).unwrap();
        for probe in plan::PLANS {
            let entry = registry.probes.iter().find(|p| p.id == probe.id).unwrap();
            assert!(
                plan::max_model_turns(probe) <= entry.turns,
                "{}: plan starts {} turn(s), registry reserves {}",
                probe.id,
                plan::max_model_turns(probe),
                entry.turns
            );
        }
    }

    #[test]
    fn the_registry_names_the_recipe_of_every_probe_that_drives_the_cli() {
        use crate::probes::recipes::CLAUDE_FULL_LOCKDOWN;
        use plan::Method;
        let root = crate::verify::exec::workspace_root();
        let registry = load_registry(&root.join(REGISTRY_PATH)).unwrap();
        for probe in plan::PLANS {
            let entry = registry.probes.iter().find(|p| p.id == probe.id).unwrap();
            let drives = probe.variants.iter().any(|v| {
                matches!(
                    v.method,
                    Method::Turn { .. }
                        | Method::InitOnly
                        | Method::SignalDuringTool { .. }
                        | Method::Resume { .. }
                )
            });
            let expected = if drives { CLAUDE_FULL_LOCKDOWN } else { "" };
            assert_eq!(entry.recipe, expected, "{}", probe.id);
        }
    }

    #[test]
    fn only_pr_16_08_offers_the_schema_tools_and_only_with_its_prompt() {
        for probe in plan::PLANS {
            for variant in probe.variants {
                assert_eq!(
                    variant.schema_tools,
                    probe.id == "PR-16-08",
                    "{} {}",
                    probe.id,
                    variant.name
                );
            }
        }
        let pr_16_08 = plan::plan("PR-16-08").unwrap();
        let prompt = plan::prompt_of(&pr_16_08.variants[0]).unwrap();
        for (tool, argument, _) in plan::PR_16_08_CALLS {
            assert!(
                prompt.contains(&format!("probe_schema_{tool}")) && prompt.contains(argument),
                "{prompt}"
            );
        }
    }

    #[test]
    fn every_dependency_is_a_registry_id() {
        let root = crate::verify::exec::workspace_root();
        let registry = load_registry(&root.join(REGISTRY_PATH)).unwrap();
        for probe in plan::PLANS {
            for dep in probe.depends_on {
                assert!(
                    registry.resolve(dep).is_some(),
                    "{} depends on unknown {dep}",
                    probe.id
                );
            }
        }
    }
}
