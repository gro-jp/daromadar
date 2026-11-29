//! `cargo xtask schema-snapshot [--check]`: regenerates
//! `crates/daromadar-store-pg/testdata/schema.snapshot` from a freshly migrated test database, or with
//! `--check` compares against it (spec 13 Tests, spec 11 §3.1). Milestone M2; until then a stub.

use clap::Args;

use crate::stub;

/// Arguments of `cargo xtask schema-snapshot`.
#[derive(Debug, Clone, Default, Args)]
pub struct SchemaSnapshotArgs {
    /// Compare with the committed snapshot instead of rewriting it.
    #[arg(long)]
    pub check: bool,
}

/// Regenerates or checks the schema snapshot.
///
/// # Errors
///
/// Fails when the snapshot differs under `--check` (once implemented).
pub fn run(args: SchemaSnapshotArgs) -> anyhow::Result<()> {
    let _ = args;
    stub::not_yet_implemented("schema-snapshot", "M2")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stub_succeeds() {
        assert!(run(SchemaSnapshotArgs::default()).is_ok());
    }
}
