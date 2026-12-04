//! `cargo xtask probes {list [--check] | server [--log <file>] | run [<group>] [--only <id>]
//! [--milestone <id>] [--max-turns <n>]}`: the live-probe registry `xtask/probes.toml` and the step P
//! tooling (spec 11 §3.2).
//!
//! `probes list` prints every registry entry (id, group, status, turns, consumers, aliases) and the
//! milestones that pending probes still block: a consumer `M2` keeps M2 from starting, a consumer
//! `M2:close` only from closing ([`registry::parse_consumer`]), also while its probe is `not-run`.
//! `cargo xtask invariants --milestone <Mn>` fails on the same blocks ([`registry::Registry::close_blockers`],
//! spec 11 §7.3 item 5). `probes list --check` also reads
//! `specs/*.md` and fails (exit 1) when
//! - a `**Probe:**` marker has no `[[marker]]` mapping, or two mappings send it to different entries;
//! - a mapping matches no marker any more, or names a probe that is neither an entry nor an alias;
//! - a probe id used anywhere in a spec (`PC-1`, `P-CL-05`, `PR-16-06b`, `T-1`, …) is neither an entry
//!   nor an alias (a letter-suffixed sub-item id resolves to its base entry unless it has its own);
//! - an alias is claimed by two entries, an id is duplicated or malformed, a group is unknown, a
//!   consumer is not a milestone label, or a `pending` entry has no consumer at all (it would block no
//!   milestone, so nothing would make anyone settle it);
//! - a root `[workspace.dependencies]` entry has no spec 00 §12 row, a member uses a crate whose §12
//!   line is still `**Probe**`, or the workspace lists a crate §12 says is not used ([`deps`]).
//!
//! `list` is milestone M0. `server` ([`server`]) and `run` ([`run`]) are step P's tooling (spec 11
//! §3.2): the probe MCP server, and the runner that drives a vendor CLI under its spec 05 recipe
//! ([`recipes`]) with canaries ([`canary`]), the turn ledger ([`quota`]) and the automatic checks
//! ([`checks`]).

pub mod canary;
pub mod checks;
pub mod deps;
pub mod guard;
pub mod markers;
pub mod quota;
pub mod recipes;
pub mod registry;
pub mod run;
pub mod server;

use crate::root::workspace_root;
use std::fs;
use std::path::Path;

use anyhow::{Context, bail};
use clap::{Args, Subcommand};

use crate::output;

use self::markers::{load_specs, scan};
use self::registry::{Blocks, CLOSE_SUFFIX, Problem, Registry, Status, parse_consumer};

/// Default cap on model turns per milestone label for `probes run` (spec 11 decision 24).
pub const DEFAULT_MAX_TURNS: u32 = 40;

/// The registry file, relative to the repository root.
pub const REGISTRY_PATH: &str = "xtask/probes.toml";

/// The spec directory, relative to the repository root.
pub const SPECS_DIR: &str = "specs";

/// Arguments of `cargo xtask probes`.
#[derive(Debug, Clone, Args)]
pub struct ProbesArgs {
    /// What to do with the probe registry.
    #[command(subcommand)]
    pub action: ProbesAction,
}

/// The probe actions of spec 11 §3.1.
#[derive(Debug, Clone, Subcommand)]
pub enum ProbesAction {
    /// List the registered probes; `--check` fails when a `**Probe:**` marker in `specs/` is unmapped.
    List {
        /// Check the registry against every marker and probe id in `specs/*.md`.
        #[arg(long)]
        check: bool,
    },
    /// Start the probe MCP server used by the vendor-CLI probes (foreground, until Ctrl-C).
    Server(server::ServerArgs),
    /// Run live probes (uses the owner's subscription quota; ask first, spec 11 G4).
    Run(run::RunArgs),
}

/// The outcome of checking a registry against the specs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CheckReport {
    /// Markers found in the specs.
    pub markers: usize,
    /// Probe-id uses found in the specs.
    pub id_uses: usize,
    /// Every problem, sorted.
    pub problems: Vec<Problem>,
}

/// Checks `registry` on its own and against the spec files in `specs_dir`.
///
/// # Errors
///
/// Fails only when the spec directory cannot be read; registry problems are in the report.
pub fn check(registry: &Registry, specs_dir: &Path) -> anyhow::Result<CheckReport> {
    let specs = load_specs(specs_dir)?;
    let mut all_markers = Vec::new();
    let mut all_ids = Vec::new();
    for spec in &specs {
        let (found_markers, found_ids) = scan(spec);
        all_markers.extend(found_markers);
        all_ids.extend(found_ids);
    }
    let mut problems = registry.validate();
    problems.extend(registry.check_specs(&all_markers, &all_ids));
    problems.sort();
    problems.dedup();
    Ok(CheckReport {
        markers: all_markers.len(),
        id_uses: all_ids.len(),
        problems,
    })
}

/// Reads and parses the registry file.
///
/// # Errors
///
/// Fails when the file cannot be read or is not a valid registry.
pub fn load_registry(path: &Path) -> anyhow::Result<Registry> {
    let text = fs::read_to_string(path).with_context(|| format!("reading {}", path.display()))?;
    Registry::parse(&text).with_context(|| format!("parsing {}", path.display()))
}

/// The lines `probes list` prints: one per entry, then the blocked milestones.
pub fn list_lines(registry: &Registry) -> Vec<String> {
    let mut lines = Vec::with_capacity(registry.probes.len() + 8);
    lines.push(format!(
        "{:<17} {:<4} {:<10} {:>5}  {:<26} aliases",
        "id", "grp", "status", "turns", "consumers"
    ));
    for probe in &registry.probes {
        lines.push(
            format!(
                "{:<17} {:<4} {:<10} {:>5}  {:<26} {}",
                probe.id,
                probe.group,
                probe.status.as_str(),
                probe.turns,
                probe.consumers.join(","),
                probe.aliases.join(",")
            )
            .trim_end()
            .to_string(),
        );
    }
    let pending = registry
        .probes
        .iter()
        .filter(|p| p.status == Status::Pending)
        .count();
    lines.push(format!(
        "{} probes ({} pending), {} marker mappings",
        registry.probes.len(),
        pending,
        registry.markers.len()
    ));
    for (consumer, blockers) in registry.blocked_milestones() {
        let (milestone, what) = match parse_consumer(consumer) {
            Some((label, Blocks::Close)) => (label, "close"),
            _ => (consumer, "start"),
        };
        lines.push(format!(
            "blocked: {milestone} cannot {what} while pending: {}",
            blockers.join(", ")
        ));
    }
    for (consumer, unrun) in registry.unrun_close_probes() {
        let milestone = consumer.strip_suffix(CLOSE_SUFFIX).unwrap_or(consumer);
        lines.push(format!(
            "blocked: {milestone} cannot close while not run: {}",
            unrun.join(", ")
        ));
    }
    lines
}

/// Runs a probe action.
///
/// # Errors
///
/// Fails when the registry cannot be read or parsed, or (with `--check`) when any problem is found.
pub fn run(args: ProbesArgs) -> anyhow::Result<()> {
    match args.action {
        ProbesAction::List { check: with_check } => {
            let root = workspace_root();
            let registry = load_registry(&root.join(REGISTRY_PATH))?;
            for line in list_lines(&registry) {
                output::line(&line);
            }
            if !with_check {
                return Ok(());
            }
            let report = check(&registry, &root.join(SPECS_DIR))?;
            for problem in &report.problems {
                output::notice(&format!("probes: {problem}"));
            }
            let dependency_problems = deps::check(&root)?;
            for problem in &dependency_problems {
                output::notice(&format!("probes: {problem}"));
            }
            if !report.problems.is_empty() {
                bail!(
                    "{} problem(s) in {REGISTRY_PATH} (checked {} markers and {} probe-id uses in {SPECS_DIR}/)",
                    report.problems.len(),
                    report.markers,
                    report.id_uses
                );
            }
            if !dependency_problems.is_empty() {
                bail!(
                    "{} dependency problem(s) against spec 00 §12",
                    dependency_problems.len()
                );
            }
            output::notice(&format!(
                "probes: {REGISTRY_PATH} ok: {} markers mapped, {} probe-id uses resolved",
                report.markers, report.id_uses
            ));
            Ok(())
        }
        ProbesAction::Server(args) => server::run_cli(args),
        ProbesAction::Run(args) => run::run_cli(args),
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use super::*;

    fn real_registry() -> Registry {
        load_registry(&workspace_root().join(REGISTRY_PATH)).unwrap()
    }

    #[test]
    fn the_committed_registry_maps_every_marker_and_id_in_the_specs() {
        let root = workspace_root();
        let report = check(&real_registry(), &root.join(SPECS_DIR)).unwrap();
        let listing: Vec<String> = report.problems.iter().map(ToString::to_string).collect();
        assert!(listing.is_empty(), "{}", listing.join("\n"));
        assert!(report.markers > 200, "{} markers", report.markers);
    }

    #[test]
    fn the_committed_registry_carries_the_spec_11_entries_and_aliases() {
        let r = real_registry();
        for (alias, entry) in [
            ("P-CL-01", "PC-1"),
            ("P-CL-03", "PC-1"),
            ("P-CL-05", "PC-7"),
            ("P-CL-11", "PC-14"),
            ("P-CX-14", "PX-9"),
            ("P-AG-09", "PA-1"),
            ("P-SBX-02", "PS-9"),
            ("PR-16-05", "PM-2"),
            ("PR-16-06b", "PR-16-06"),
            ("T-1", "T-1"),
            ("CI-3", "CI-3"),
            ("P-CX-13", "P-CX-13"),
        ] {
            assert_eq!(
                r.resolve(alias).map(|p| p.id.as_str()),
                Some(entry),
                "{alias}"
            );
        }
        let px9 = r.resolve("PX-9").unwrap();
        assert_eq!(px9.consumers, ["m6-codex"]);
        let cx13 = r.resolve("P-CX-13").unwrap();
        assert_eq!((cx13.group.as_str(), cx13.turns), ("X", 0));
        assert_eq!(r.resolve("PR-16-10").unwrap().group, "S");
        assert_eq!(
            r.resolve("PE-1").unwrap().consumers,
            ["m3-nuqta-core:close"]
        );
    }

    /// The milestone labels a marker text names (`M0` … `M8`, `mN-<branch>`); the bare `P` is
    /// skipped, because it is also an ordinary word.
    fn named_milestones(text: &str) -> BTreeSet<&str> {
        text.split(|c: char| !(c.is_ascii_alphanumeric() || c == '-'))
            .map(|word| word.trim_end_matches('-'))
            .filter(|word| *word != "P" && registry::is_milestone_label(word))
            .collect()
    }

    /// A pending `Z` entry blocks only the milestones in its `consumers`, so a marker that says
    /// which milestone settles it ("when `m3-nuqta-core` closes, …") must name one of them: a
    /// consumer that drifted from its marker would let that milestone start with the probe open.
    /// Markers also mention milestones in passing ("the M0 skeletons"), so one named label among
    /// the consumers is enough.
    #[test]
    fn pending_z_entries_are_consumed_by_the_milestone_their_marker_names() {
        let root = workspace_root();
        let registry = real_registry();
        let resolver = registry.resolver();
        let mut checked = 0;
        let mut problems = Vec::new();
        for spec in load_specs(&root.join(SPECS_DIR)).unwrap() {
            for marker in scan(&spec).0 {
                let answering: BTreeSet<&str> = registry
                    .markers
                    .iter()
                    .filter(|m| m.spec == marker.spec && marker.text.contains(&m.contains))
                    .filter_map(|m| resolver.get(&m.probe))
                    .filter(|p| p.group == "Z" && p.status == Status::Pending)
                    .map(|p| p.id.as_str())
                    .collect();
                let named = named_milestones(&marker.text);
                if named.is_empty() {
                    continue;
                }
                for id in answering {
                    let probe = resolver.get(id).unwrap();
                    checked += 1;
                    let mut labels = probe
                        .consumers
                        .iter()
                        .filter_map(|c| parse_consumer(c).map(|(label, _)| label));
                    if !labels.any(|label| named.contains(label)) {
                        problems.push(format!(
                            "{id}: spec {} line {} names {named:?}, but consumers are {:?}",
                            marker.spec, marker.line, probe.consumers
                        ));
                    }
                }
            }
        }
        assert!(problems.is_empty(), "{}", problems.join("\n"));
        // PZ-00-2's marker names `m3-nuqta-core`, so the check has at least that case to compare.
        assert!(checked >= 1, "no pending Z marker names a milestone");
    }

    #[test]
    fn named_milestones_finds_branch_and_milestone_labels_only() {
        let text =
            "when `m3-nuqta-core` closes (M0 skeletons; P is a word; M9, m-x and Mx are not)";
        assert_eq!(
            named_milestones(text).into_iter().collect::<Vec<_>>(),
            ["M0", "m3-nuqta-core"]
        );
    }

    #[test]
    fn check_reports_a_marker_added_without_a_mapping() {
        let dir = std::env::temp_dir().join(format!("xtask-probes-check-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        fs::write(
            dir.join("05-TEST.md"),
            "x **Probe:** P-CL-05 again\ny **Probe:** brand new question\n",
        )
        .unwrap();
        fs::write(dir.join("notes.txt"), "**Probe:** ignored, not a spec\n").unwrap();
        let registry = Registry::parse(
            "[groups]\nC = \"c\"\n[[probe]]\nid = \"PC-7\"\naliases = [\"P-CL-05\"]\ngroup = \"C\"\n\
             status = \"pending\"\nconsumers = [\"M2\"]\n[[marker]]\nspec = \"05\"\ncontains = \"P-CL-05\"\n\
             probe = \"PC-7\"\n",
        )
        .unwrap();
        let report = check(&registry, &dir).unwrap();
        assert_eq!(report.markers, 2);
        assert_eq!(report.id_uses, 1);
        assert_eq!(
            report.problems,
            [Problem::UnmappedMarker {
                spec: "05".to_string(),
                line: 2,
                text: "brand new question".to_string()
            }]
        );
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn list_shows_entries_and_blocked_milestones() {
        let registry = Registry::parse(
            "[groups]\nC = \"c\"\n[[probe]]\nid = \"PC-7\"\naliases = [\"P-CL-05\"]\ngroup = \"C\"\n\
             turns = 1\nstatus = \"pending\"\nconsumers = [\"M2\"]\n",
        )
        .unwrap();
        let lines = list_lines(&registry);
        assert!(lines[0].starts_with("id"));
        assert!(lines[1].starts_with("PC-7"));
        assert!(lines[1].contains("pending"));
        assert!(lines[1].ends_with("P-CL-05"));
        assert_eq!(lines[2], "1 probes (1 pending), 0 marker mappings");
        assert_eq!(lines[3], "blocked: M2 cannot start while pending: PC-7");
    }

    #[test]
    fn list_says_which_milestones_may_start_but_not_close() {
        let registry = Registry::parse(
            "[groups]\nC = \"c\"\n[[probe]]\nid = \"PC-7\"\ngroup = \"C\"\nstatus = \"pending\"\n\
             consumers = [\"M2\"]\n[[probe]]\nid = \"PC-8\"\ngroup = \"C\"\nstatus = \"pending\"\n\
             consumers = [\"M2:close\", \"m6-codex:close\"]\n",
        )
        .unwrap();
        assert!(registry.validate().is_empty(), "{:?}", registry.validate());
        let lines = list_lines(&registry);
        assert!(lines[2].contains("M2:close,m6-codex:close"), "{}", lines[2]);
        assert_eq!(
            &lines[4..],
            [
                "blocked: M2 cannot start while pending: PC-7",
                "blocked: M2 cannot close while pending: PC-8",
                "blocked: m6-codex cannot close while pending: PC-8",
            ]
        );
    }

    #[test]
    fn list_says_that_an_unrun_close_probe_still_blocks_the_close() {
        let registry = Registry::parse(
            "[groups]\nC = \"c\"\n[[probe]]\nid = \"PC-8\"\ngroup = \"C\"\nstatus = \"not-run\"\n\
             consumers = [\"M2:close\"]\n[[probe]]\nid = \"PC-9\"\ngroup = \"C\"\nstatus = \"not-run\"\n\
             consumers = [\"M2\"]\n",
        )
        .unwrap();
        let lines = list_lines(&registry);
        assert_eq!(lines[3], "2 probes (0 pending), 0 marker mappings");
        assert_eq!(
            &lines[4..],
            ["blocked: M2 cannot close while not run: PC-8"]
        );
    }

    #[test]
    fn list_check_runs_on_the_repository() {
        // `--check` prints the listing too, so this covers both forms of `probes list`.
        let action = ProbesAction::List { check: true };
        assert!(run(ProbesArgs { action }).is_ok());
    }

    #[test]
    fn run_without_a_group_or_id_is_refused_before_anything_starts() {
        let action = ProbesAction::Run(run::RunArgs {
            group: None,
            only: Vec::new(),
            milestone: run::DEFAULT_MILESTONE.to_owned(),
            max_turns: DEFAULT_MAX_TURNS,
            data_dir: None,
            cli_bin: None,
            model: None,
            dry_run: true,
        });
        let err = run(ProbesArgs { action }).unwrap_err();
        assert!(err.to_string().contains("name a group"), "{err}");
    }

    #[test]
    fn default_turn_cap_is_40() {
        assert_eq!(DEFAULT_MAX_TURNS, 40);
    }
}
