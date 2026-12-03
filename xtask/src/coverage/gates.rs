//! Which coverage gate applies to which crate (spec 11 §6.1, spec 00 §9.2): the coverage view of
//! the crate table in [`crate::crates`], plus the thresholds and the file filters.

pub use crate::crates::{COVERAGE_EXEMPT_FILES, CRATES, CrateEntry, Gate};

/// The `Fast95` threshold in tenths of a percent (95.0 %).
pub const FAST95_TENTHS: u64 = 950;

/// The lowest first floor a `Ratchet` entry may get, in tenths of a percent (80.0 %).
pub const FIRST_FLOOR_MIN_TENTHS: u64 = 800;

/// Looks a crate up by name.
pub fn find(name: &str) -> Option<&'static CrateEntry> {
    crate::crates::find(name)
}

/// True when `path` (workspace-relative, `/`-separated) is one of [`COVERAGE_EXEMPT_FILES`].
pub fn is_exempt(path: &str) -> bool {
    COVERAGE_EXEMPT_FILES.iter().any(|(file, _)| *file == path)
}

/// True when `path_in_crate` (relative to the crate directory, `/`-separated) is a `system` module
/// file: `src/system.rs` or anything under `src/system/` (spec 11 §6.1).
pub fn is_system(path_in_crate: &str) -> bool {
    path_in_crate == "src/system.rs" || path_in_crate.starts_with("src/system/")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::crates::Milestone;

    #[test]
    fn the_gated_active_crates_are_those_of_closed_milestones_and_finished_worktrees() {
        let active: Vec<&str> = CRATES
            .iter()
            .filter(|e| e.active && e.gate != Gate::None)
            .map(|e| e.name)
            .collect();
        let expected: Vec<&str> = CRATES
            .iter()
            .filter(|e| {
                e.gate != Gate::None
                    && (matches!(e.milestone, Milestone::M0 | Milestone::M1)
                        || crate::crates::ACTIVATED_BEFORE_CLOSE.contains(&e.name))
            })
            .map(|e| e.name)
            .collect();
        assert_eq!(active, expected);
        assert!(active.starts_with(&["zaamin-core", "zaamin-pg"]));
        assert!(active.contains(&"daromadar-types"));
        assert_eq!(find("xtask").map(|e| e.gate), Some(Gate::None));
        assert_eq!(find("nope"), None);
    }

    #[test]
    fn exempt_file_lookup() {
        assert!(is_exempt("crates/nuqta-embed/src/candle_bert.rs"));
        assert!(is_exempt("crates/nuqta-embed/src/static_embedder.rs"));
        assert!(!is_exempt("crates/nuqta-embed/src/lib.rs"));
    }

    #[test]
    fn system_module_paths() {
        assert!(is_system("src/system.rs"));
        assert!(is_system("src/system/tls.rs"));
        assert!(!is_system("src/systematic.rs"));
        assert!(!is_system("src/net/system.rs"));
        assert!(!is_system("tests/support/system.rs"));
    }
}
