//! Placeholder behaviour for subcommands whose milestone has not implemented them yet (spec 11 §3.1).

use crate::output;

/// The notice a stub prints: `xtask <subcommand>: not yet implemented (milestone <Mn>)`.
pub(crate) fn message(subcommand: &str, milestone: &str) -> String {
    format!("xtask {subcommand}: not yet implemented (milestone {milestone})")
}

/// Prints the stub notice to standard error and succeeds, so `verify` and the CI workflows keep
/// running until the subcommand's milestone replaces the stub (spec 11 §3.1: "exit 0").
pub(crate) fn not_yet_implemented(subcommand: &str, milestone: &str) -> anyhow::Result<()> {
    output::notice(&message(subcommand, milestone));
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn message_names_the_subcommand_and_milestone() {
        assert_eq!(
            message("dag", "M0"),
            "xtask dag: not yet implemented (milestone M0)"
        );
    }

    #[test]
    fn stub_succeeds() {
        assert!(not_yet_implemented("dag", "M0").is_ok());
    }
}
