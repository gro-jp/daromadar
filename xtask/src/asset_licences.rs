//! `cargo xtask asset-licences`: checks every entry of
//! `crates/daromadar-console/assets/VENDORED.toml` against owner decision D9 (0BSD or a licence of
//! the `deny.toml` allowlist) and the root `THIRD-PARTY` notice (spec 09 §4.4, spec 00 §9.1); a no-op
//! while `VENDORED.toml` does not exist. Milestone M7 (`m7-console`); until then a stub.

use clap::Args;

use crate::stub;

/// Arguments of `cargo xtask asset-licences` (none).
#[derive(Debug, Clone, Default, Args)]
pub struct AssetLicencesArgs {}

/// Runs the vendored-asset licence check.
///
/// # Errors
///
/// Fails when an asset has a disallowed licence or no `THIRD-PARTY` entry (once implemented).
pub fn run(args: AssetLicencesArgs) -> anyhow::Result<()> {
    let _ = args;
    stub::not_yet_implemented("asset-licences", "M7")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stub_succeeds() {
        assert!(run(AssetLicencesArgs::default()).is_ok());
    }
}
