//! `cargo xtask images {build|pin}`. `build` builds the workspace, browser, relay and fixture-site
//! images (spec 06 §13) and prints the `[sandbox.images]` lines for the owner to copy into
//! `daromadar.toml` (milestone M5). `pin` resolves and rewrites the image digests in
//! `deploy/compose.yaml` (spec 10 §4; milestone M7, `m7-ops`). Until then stubs.

use clap::{Args, Subcommand};

use crate::stub;

/// Arguments of `cargo xtask images`.
#[derive(Debug, Clone, Args)]
pub struct ImagesArgs {
    /// What to do with the images.
    #[command(subcommand)]
    pub action: ImagesAction,
}

/// The two image actions.
#[derive(Debug, Clone, Copy, Subcommand)]
pub enum ImagesAction {
    /// Build the container images and print their `[sandbox.images]` lines; never edits config.
    Build,
    /// Resolve and write image digests into `deploy/compose.yaml`.
    Pin,
}

/// Runs an image action.
///
/// # Errors
///
/// Fails when a build or a digest lookup fails (once implemented).
pub fn run(args: ImagesArgs) -> anyhow::Result<()> {
    match args.action {
        ImagesAction::Build => stub::not_yet_implemented("images build", "M5"),
        ImagesAction::Pin => stub::not_yet_implemented("images pin", "M7"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stubs_succeed() {
        assert!(
            run(ImagesArgs {
                action: ImagesAction::Build
            })
            .is_ok()
        );
        assert!(
            run(ImagesArgs {
                action: ImagesAction::Pin
            })
            .is_ok()
        );
    }
}
