//! `cargo xtask lint-deploy [--release]`: spec 10 §4's text rules over `deploy/compose.yaml` and its
//! templates; a no-op while the file does not exist. Milestone M7 (`m7-ops`); until then a stub.

use clap::Args;

use crate::stub;

/// Arguments of `cargo xtask lint-deploy`.
#[derive(Debug, Clone, Default, Args)]
pub struct LintDeployArgs {
    /// Apply the stricter release rules of spec 10 §4.
    #[arg(long)]
    pub release: bool,
}

/// Runs the deploy-file checks.
///
/// # Errors
///
/// Fails when a rule is broken (once implemented).
pub fn run(args: LintDeployArgs) -> anyhow::Result<()> {
    let _ = args;
    stub::not_yet_implemented("lint-deploy", "M7")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stub_succeeds() {
        assert!(run(LintDeployArgs::default()).is_ok());
    }
}
