//! Red-team rows of spec 14 that `cargo xtask dag` proves (tier F, placement `xtask/src/**/redteam/`):
//!
//! - SEC-DSP-03: tool handlers are reachable only through the dispatcher. Fixture workspaces where
//!   `daromadar-mcp` or `daromadar-providers` reach `daromadar-tools`, or `ToolRegistry::new` is called outside
//!   the daemon's wiring module, fail R12; the daemon's `wiring.rs` passes; a `clippy.toml` without the
//!   `disallowed-methods` entry, or with `allow-invalid = true` on it, fails.
//! - SEC-VLT-09: `tijori-core`'s `reveal` feature never reaches a `daromadar-*` crate. Fixture workspaces where
//!   the daemon enables it (directly, or through its own feature that `daromadar-cli` turns on) fail R8(d), on
//!   the manifest check and on the resolved-feature check.

use super::{R12, SEC_VLT_09, assert_case, case_named};
use crate::dag::report::{Report, Severity, Violation};

/// The errors of one rule in a report.
fn errors_of(report: &Report, rule: &str) -> Vec<Violation> {
    report
        .sorted()
        .into_iter()
        .filter(|v| v.severity == Severity::Error && v.rule == rule)
        .collect()
}

#[test]
fn sec_dsp_03_mcp_declaring_tools_fails_r12() {
    let report = assert_case(&case_named(
        R12,
        "daromadar-mcp declaring daromadar-tools fails",
    ));
    let r12 = errors_of(&report, "R12");
    assert_eq!(r12.len(), 1);
    assert_eq!(r12[0].krate, "daromadar-mcp");
    assert_eq!(r12[0].path, ["daromadar-mcp", "daromadar-tools"]);
}

#[test]
fn sec_dsp_03_providers_reaching_tools_transitively_fails_r12() {
    let report = assert_case(&case_named(
        R12,
        "daromadar-providers reaching daromadar-tools transitively fails",
    ));
    let r12 = errors_of(&report, "R12");
    assert_eq!(r12.len(), 1);
    assert_eq!(r12[0].target.as_deref(), Some("x86_64-apple-darwin"));
    assert_eq!(
        r12[0].path.last().map(String::as_str),
        Some("daromadar-tools 0.0.0")
    );
}

#[test]
fn sec_dsp_03_registry_constructor_in_console_fails_r12() {
    let report = assert_case(&case_named(
        R12,
        "ToolRegistry::new in a file of daromadar-console fails",
    ));
    assert_eq!(errors_of(&report, "R12")[0].krate, "daromadar-console");
}

#[test]
fn sec_dsp_03_registry_constructor_in_daemon_wiring_passes() {
    let report = assert_case(&case_named(
        R12,
        "ToolRegistry::new in the daemon's wiring.rs, the tools definition and test_util passes",
    ));
    assert_eq!(report.error_count(), 0);
}

#[test]
fn sec_dsp_03_clippy_toml_without_registry_entry_fails_r12() {
    let report = assert_case(&case_named(
        R12,
        "clippy.toml without the ToolRegistry::new entry fails",
    ));
    assert_eq!(errors_of(&report, "R12")[0].path, ["clippy.toml"]);
}

#[test]
fn sec_dsp_03_clippy_toml_with_allow_invalid_registry_entry_fails_r12() {
    let report = assert_case(&case_named(
        R12,
        "clippy.toml with allow-invalid on the ToolRegistry::new entry fails",
    ));
    let r12 = errors_of(&report, "R12");
    assert_eq!(r12.len(), 1);
    assert_eq!(r12[0].path, ["clippy.toml"]);
}

/// Both checks of R8(d) fire: the manifest one (no target) and the resolved-feature one (with a target).
fn assert_manifest_and_resolved(report: &Report, resolved_crates: &[&str]) {
    let r8 = errors_of(report, "R8");
    assert!(
        r8.iter().any(|v| v.target.is_none()),
        "manifest check missing: {r8:?}"
    );
    let mut resolved: Vec<&str> = r8
        .iter()
        .filter(|v| v.target.is_some())
        .map(|v| v.krate.as_str())
        .collect();
    resolved.dedup();
    assert_eq!(resolved, resolved_crates);
    assert!(
        r8.iter()
            .filter(|v| v.target.is_some())
            .all(|v| v.message.contains("`reveal`"))
    );
}

#[test]
fn sec_vlt_09_daemon_enabling_reveal_fails_r8() {
    let report = assert_case(&case_named(
        SEC_VLT_09,
        "daemon declares tijori-core with features = [reveal]",
    ));
    assert_manifest_and_resolved(&report, &["daromadar-daemon"]);
}

#[test]
fn sec_vlt_09_daemon_feature_enabled_by_cli_fails_r8() {
    let report = assert_case(&case_named(
        SEC_VLT_09,
        "daemon has a default-off feature reveal = [tijori-core/reveal] that daromadar-cli enables",
    ));
    assert_manifest_and_resolved(&report, &["daromadar-cli", "daromadar-daemon"]);
}

#[test]
fn sec_vlt_09_tijori_cli_alone_enabling_reveal_passes() {
    let report = assert_case(&case_named(
        SEC_VLT_09,
        "tijori-cli alone enabling reveal passes",
    ));
    assert_eq!(report.error_count(), 0);
}
