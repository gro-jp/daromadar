//! The workspace crate list (spec 11 §6.2): every crate of spec 00 §2 with its kind, coverage gate,
//! implementing milestone and `active` flag, plus the files exempt from the `Fast95` measurement.
//!
//! This is the one table the other subcommands read:
//! - `cargo xtask dag` fails when [`CRATES`] and the workspace members differ, or when a crate's
//!   [`Kind`] differs from its spec 00 §2 row (`dag::rules::ALLOWED_DEPS`, which also holds the
//!   allowed dependencies);
//! - `cargo xtask coverage` gates every crate by its [`Gate`]; only `active` crates can fail.
//!
//! The milestone close checklist (spec 11 §7.3 step 3) sets `active = true` for the crates the
//! closing milestone implemented. In M0 that is `daromadar-types` and `xtask`.

/// The crate kinds of spec 00 §2.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    /// Pure domain logic, no network/DB/process/filesystem I/O in the normal closure.
    Core,
    /// Same rule as [`Kind::Core`], larger compute dependencies.
    CoreIsh,
    /// A daromadar crate held to the core rule.
    Pure,
    /// A daromadar runtime library that may do I/O.
    Lib,
    /// Implements a core trait over one I/O crate.
    Adapter,
    /// Has `src/main.rs`.
    Binary,
    /// The composition root.
    Root,
}

/// A crate's line-coverage gate (spec 11 §6.1).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Gate {
    /// At least 95.0 % of lines from the fast tier alone, excluding `system` modules and the
    /// files of [`COVERAGE_EXEMPT_FILES`].
    Fast95,
    /// Merged fast + integration coverage, never below the crate's floor in
    /// `xtask/coverage-ratchet.toml` (first floor at least 80.0 %, written at milestone close).
    Ratchet,
    /// Not measured (xtask itself).
    None,
}

impl Gate {
    /// The gate's name as the spec writes it.
    pub const fn name(self) -> &'static str {
        match self {
            Self::Fast95 => "Fast95",
            Self::Ratchet => "Ratchet",
            Self::None => "None",
        }
    }
}

/// The milestones of spec 11 §2 that implement crates.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Milestone {
    /// Scaffold and gates.
    M0,
    /// zaamin-core, then zaamin-pg.
    M1,
    /// The end-to-end slice.
    M2,
    /// The engine cores (M3a) and their adapters (M3b).
    M3,
    /// Memory, full policy, audit export, OTel, ClickHouse, runtime completion.
    M4,
    /// Egress, sandbox, browser.
    M5,
    /// Codex and agy providers, routing, quotas, failover, tribunal, API providers.
    M6,
    /// Console and ops.
    M7,
    /// Qdrant, Valkey, quantization matrix, red-team suite, docs.
    M8,
}

/// One workspace crate.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CrateEntry {
    /// Package name, which is also its directory under `crates/` (or `xtask`).
    pub name: &'static str,
    /// The kind column of spec 00 §2.
    pub kind: Kind,
    /// The coverage gate of spec 11 §6.1.
    pub gate: Gate,
    /// The first milestone whose deliverables implement the crate (spec 11 §3).
    pub milestone: Milestone,
    /// False while the crate is a skeleton. The implementing milestone sets it true at its close
    /// (spec 11 §7.3 step 3); only active crates can fail a coverage gate, inactive ones are
    /// reported.
    pub active: bool,
}

const fn entry(
    name: &'static str,
    kind: Kind,
    gate: Gate,
    milestone: Milestone,
    active: bool,
) -> CrateEntry {
    CrateEntry {
        name,
        kind,
        gate,
        milestone,
        active,
    }
}

use Gate::{Fast95, Ratchet};
use Kind::{Adapter, Binary, Core, CoreIsh, Lib, Pure, Root};
use Milestone::{M0, M1, M2, M3, M4, M5, M8};

/// Every crate of spec 00 §2, in row order (the order of spec 00 §4's `members`).
pub const CRATES: &[CrateEntry] = &[
    entry("zaamin-core", Core, Fast95, M1, true),
    entry("zaamin-pg", Adapter, Ratchet, M1, true),
    entry("zaamin-valkey", Adapter, Ratchet, M8, false),
    entry("nuqta-core", Core, Fast95, M3, true),
    entry("nuqta-hnsw", CoreIsh, Fast95, M3, true),
    entry("nuqta-embed", CoreIsh, Fast95, M3, true),
    entry("nuqta-pg", Adapter, Ratchet, M3, false),
    entry("nuqta-redb", Adapter, Fast95, M3, false),
    entry("nuqta-qdrant", Adapter, Ratchet, M8, false),
    entry("silsila-core", Core, Fast95, M3, false),
    entry("silsila-pg", Adapter, Ratchet, M3, false),
    entry("silsila-redb", Adapter, Fast95, M3, false),
    entry("tijori-core", Core, Fast95, M3, false),
    entry("tijori-pg", Adapter, Ratchet, M3, false),
    entry("tijori-redb", Adapter, Fast95, M3, false),
    entry("tijori-cli", Binary, Ratchet, M3, false),
    entry("daromadar-types", Pure, Fast95, M0, true),
    entry("daromadar-audit", Pure, Fast95, M2, false),
    entry("daromadar-otel", Lib, Fast95, M4, false),
    entry("daromadar-policy", Pure, Fast95, M2, false),
    entry("daromadar-memory", Pure, Fast95, M4, false),
    entry("daromadar-egress", Lib, Fast95, M5, false),
    entry("daromadar-sandbox", Lib, Fast95, M5, false),
    entry("daromadar-relay", Binary, Fast95, M5, false),
    entry("daromadar-tools", Lib, Fast95, M2, false),
    entry("daromadar-mcp", Lib, Fast95, M2, false),
    entry("daromadar-providers", Lib, Fast95, M2, false),
    entry("daromadar-runtime", Lib, Fast95, M2, false),
    entry("daromadar-store-pg", Adapter, Ratchet, M2, false),
    entry("daromadar-console", Lib, Fast95, M2, false),
    entry("daromadar-daemon", Root, Ratchet, M2, false),
    entry("daromadar-cli", Binary, Ratchet, M2, false),
    entry("xtask", Binary, Gate::None, M0, true),
];

/// Files excluded from the `Fast95` measurement, with the reason (spec 11 §6.1, spec 00 §9.2).
/// Exactly these two; adding another entry is a spec 00 change.
pub const COVERAGE_EXEMPT_FILES: &[(&str, &str)] = &[
    (
        "crates/nuqta-embed/src/candle_bert.rs",
        "feature-gated model runner (feature `candle`); checked against real model files in the \
         integration tier (spec 02 §20.4, spec 00 §9.2)",
    ),
    (
        "crates/nuqta-embed/src/static_embedder.rs",
        "feature-gated model runner (feature `model2vec`); checked against real model files in the \
         integration tier (spec 02 §20.4, spec 00 §9.2)",
    ),
];

/// Looks a crate up by name.
pub fn find(name: &str) -> Option<&'static CrateEntry> {
    CRATES.iter().find(|entry| entry.name == name)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn names_with(gate: Gate) -> Vec<&'static str> {
        CRATES
            .iter()
            .filter(|e| e.gate == gate)
            .map(|e| e.name)
            .collect()
    }

    #[test]
    fn fast95_set_is_exactly_spec_11_section_6_1() {
        assert_eq!(
            names_with(Fast95),
            [
                "zaamin-core",
                "nuqta-core",
                "nuqta-hnsw",
                "nuqta-embed",
                "nuqta-redb",
                "silsila-core",
                "silsila-redb",
                "tijori-core",
                "tijori-redb",
                "daromadar-types",
                "daromadar-audit",
                "daromadar-otel",
                "daromadar-policy",
                "daromadar-memory",
                "daromadar-egress",
                "daromadar-sandbox",
                "daromadar-relay",
                "daromadar-tools",
                "daromadar-mcp",
                "daromadar-providers",
                "daromadar-runtime",
                "daromadar-console",
            ]
        );
    }

    #[test]
    fn ratchet_set_is_exactly_spec_11_section_6_1() {
        let mut ratchet = names_with(Ratchet);
        ratchet.sort_unstable();
        assert_eq!(
            ratchet,
            [
                "daromadar-cli",
                "daromadar-daemon",
                "daromadar-store-pg",
                "nuqta-pg",
                "nuqta-qdrant",
                "silsila-pg",
                "tijori-cli",
                "tijori-pg",
                "zaamin-pg",
                "zaamin-valkey",
            ]
        );
        assert_eq!(names_with(Gate::None), ["xtask"]);
    }

    #[test]
    fn table_lists_the_workspace_members_in_order() {
        let manifest =
            std::fs::read_to_string(crate::verify::exec::workspace_root().join("Cargo.toml"))
                .unwrap();
        let doc: toml::Table = toml::from_str(&manifest).unwrap();
        let members: Vec<String> = doc["workspace"]["members"]
            .as_array()
            .unwrap()
            .iter()
            .map(|m| m.as_str().unwrap().rsplit('/').next().unwrap().to_owned())
            .collect();
        let names: Vec<String> = CRATES.iter().map(|e| e.name.to_owned()).collect();
        assert_eq!(
            names, members,
            "CRATES must list spec 00 §4's members in order"
        );
        assert_eq!(CRATES.len(), 33);
    }

    #[test]
    fn names_and_kinds_equal_the_spec_00_crate_map() {
        let rows: Vec<(&str, Kind)> = crate::dag::rules::ALLOWED_DEPS
            .iter()
            .map(|r| (r.name, r.kind))
            .collect();
        let entries: Vec<(&str, Kind)> = CRATES.iter().map(|e| (e.name, e.kind)).collect();
        assert_eq!(entries, rows);
    }

    /// The M3 crates whose worktree's exit rows passed: each M3a/M3b branch sets `active` for its
    /// crates (spec 11 §3.5 Exit, §6.2). One sorted line per crate.
    const ACTIVE_M3: &[&str] = &[
        "nuqta-core",  // m3-nuqta-core
        "nuqta-embed", // m3-nuqta-core
        "nuqta-hnsw",  // m3-nuqta-core
    ];

    #[test]
    fn active_crates_are_closed_milestones_and_finished_m3_crates() {
        for e in CRATES {
            let closed = matches!(e.milestone, Milestone::M0 | Milestone::M1);
            assert_eq!(
                e.active,
                closed || ACTIVE_M3.contains(&e.name),
                "{}",
                e.name
            );
        }
        assert!(ACTIVE_M3.windows(2).all(|w| w[0] < w[1]));
        assert!(
            ACTIVE_M3
                .iter()
                .all(|n| find(n).map(|e| e.milestone) == Some(M3))
        );
    }

    #[test]
    fn milestones_follow_spec_11_section_3() {
        let at = |name: &str| find(name).map(|e| e.milestone);
        assert_eq!(at("zaamin-core"), Some(M1));
        assert_eq!(at("zaamin-valkey"), Some(M8));
        assert_eq!(at("nuqta-qdrant"), Some(M8));
        assert_eq!(at("tijori-cli"), Some(M3));
        assert_eq!(at("daromadar-runtime"), Some(M2));
        assert_eq!(at("daromadar-memory"), Some(M4));
        assert_eq!(at("daromadar-relay"), Some(M5));
        assert!(M0 < M8);
    }

    #[test]
    fn lookup_and_gate_names() {
        assert_eq!(find("xtask").map(|e| e.gate), Some(Gate::None));
        assert_eq!(find("nope"), None);
        assert_eq!(Fast95.name(), "Fast95");
        assert_eq!(Ratchet.name(), "Ratchet");
        assert_eq!(Gate::None.name(), "None");
    }

    #[test]
    fn exempt_files_are_exactly_the_two_nuqta_embed_runners() {
        let files: Vec<&str> = COVERAGE_EXEMPT_FILES.iter().map(|(f, _)| *f).collect();
        assert_eq!(
            files,
            [
                "crates/nuqta-embed/src/candle_bert.rs",
                "crates/nuqta-embed/src/static_embedder.rs",
            ]
        );
        assert!(COVERAGE_EXEMPT_FILES.iter().all(|(_, why)| !why.is_empty()));
    }
}
