//! `cargo xtask invariants [--milestone <Mn>] [--listed]`: checks spec 14's `INV-NN` and `SEC-*` ids
//! against `xtask/redteam.toml` and the red-team tests in the tree (spec 11 §10.3). Milestone M2;
//! until then a stub.

use clap::Args;

use crate::stub;

/// Arguments of `cargo xtask invariants`.
#[derive(Debug, Clone, Default, Args)]
pub struct InvariantsArgs {
    /// Also require the rows of this milestone (the one being closed).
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
/// Fails when a required row has no test, an id is unknown or a test is orphaned (once implemented).
pub fn run(args: InvariantsArgs) -> anyhow::Result<()> {
    let _ = args;
    stub::not_yet_implemented("invariants", "M2")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stub_succeeds() {
        assert!(run(InvariantsArgs::default()).is_ok());
    }
}
