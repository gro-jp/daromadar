//! Checks of the GitHub workflow files that unit tests run on every pull request (spec 11 §8.2).
//!
//! GitHub-hosted runs cannot be reproduced locally, so the properties the release flow relies on
//! are pinned here as text checks of `.github/workflows/release.yml`:
//!
//! - **Concurrency queue.** The top-level `concurrency` block is `group: release`,
//!   `cancel-in-progress: false` and `queue: max`. Without `queue: max` GitHub keeps one pending run
//!   per group and cancels an older pending run when a newer one arrives; a re-run reuses its
//!   original commit, so a cancelled or re-run release could skip the merges of the run it displaced.
//!   With `queue: max` every push gets its own run, in order.
//!
//! The parser is deliberately small (no YAML crate in the workspace): it reads the block of
//! `key: value` lines indented under a top-level key, ignoring comments and quotes.

use std::path::Path;

use anyhow::{Context as _, bail};

/// The release workflow, relative to the workspace root.
pub const RELEASE_WORKFLOW: &str = ".github/workflows/release.yml";

/// The `key: value` pairs directly under the top-level `key:` of a YAML text (block style only),
/// with comments and surrounding quotes removed. `None` when the key does not exist at top level.
pub fn top_level_block(yaml: &str, key: &str) -> Option<Vec<(String, String)>> {
    let header = format!("{key}:");
    let mut lines = yaml.lines();
    lines.find(|line| line.trim_end() == header || strip_comment(line).trim_end() == header)?;
    let mut pairs = Vec::new();
    for line in lines {
        let text = strip_comment(line);
        if text.trim().is_empty() {
            continue;
        }
        if !text.starts_with([' ', '\t']) {
            break; // the next top-level key
        }
        if let Some((k, v)) = text.trim().split_once(':') {
            let value = v.trim().trim_matches('"').trim_matches('\'').to_owned();
            pairs.push((k.trim().to_owned(), value));
        }
    }
    Some(pairs)
}

/// `line` without a trailing `# comment` (a `#` preceded by whitespace or at the start).
fn strip_comment(line: &str) -> &str {
    let bytes = line.as_bytes();
    for (i, b) in bytes.iter().enumerate() {
        if *b == b'#' && (i == 0 || bytes[i - 1].is_ascii_whitespace()) {
            return &line[..i];
        }
    }
    line
}

/// Checks the release workflow's top-level concurrency block (see the module documentation).
///
/// # Errors
///
/// Names every missing or wrong key.
pub fn check_release_concurrency(yaml: &str) -> anyhow::Result<()> {
    let Some(block) = top_level_block(yaml, "concurrency") else {
        bail!("{RELEASE_WORKFLOW} has no top-level `concurrency` block");
    };
    let get = |key: &str| {
        block
            .iter()
            .find(|(k, _)| k == key)
            .map(|(_, v)| v.as_str())
    };
    let mut problems = Vec::new();
    for (key, want) in [
        ("group", "release"),
        ("cancel-in-progress", "false"),
        ("queue", "max"),
    ] {
        match get(key) {
            Some(value) if value == want => {}
            Some(value) => problems.push(format!("`{key}: {value}` (expected `{want}`)")),
            None => problems.push(format!("no `{key}` (expected `{key}: {want}`)")),
        }
    }
    if problems.is_empty() {
        Ok(())
    } else {
        bail!(
            "{RELEASE_WORKFLOW} concurrency must queue every release run in order: {}",
            problems.join("; ")
        )
    }
}

/// Runs every workflow check against the files under `root`.
///
/// # Errors
///
/// When a file cannot be read or a check fails.
pub fn check(root: &Path) -> anyhow::Result<()> {
    let path = root.join(RELEASE_WORKFLOW);
    let text =
        std::fs::read_to_string(&path).with_context(|| format!("reading {}", path.display()))?;
    check_release_concurrency(&text)
}

#[cfg(test)]
mod tests {
    use super::*;

    const GOOD: &str = "name: release\n\non:\n  push:\n    branches: [main]\n\n\
        concurrency:\n  group: release   # one at a time\n  cancel-in-progress: false\n  queue: max\n\n\
        permissions:\n  contents: read\n";

    #[test]
    fn the_repository_release_workflow_queues_every_run() {
        check(&crate::verify::exec::workspace_root()).unwrap();
    }

    #[test]
    fn a_queued_concurrency_block_passes() {
        check_release_concurrency(GOOD).unwrap();
        let quoted = GOOD.replace("group: release", "group: \"release\"");
        check_release_concurrency(&quoted).unwrap();
    }

    #[test]
    fn a_missing_or_single_queue_is_rejected() {
        let absent = GOOD.replace("  queue: max\n", "");
        let err = check_release_concurrency(&absent).unwrap_err().to_string();
        assert!(err.contains("no `queue`"), "{err}");
        let single = GOOD.replace("queue: max", "queue: single");
        let err = check_release_concurrency(&single).unwrap_err().to_string();
        assert!(err.contains("`queue: single`"), "{err}");
        let cancelling = GOOD.replace("cancel-in-progress: false", "cancel-in-progress: true");
        assert!(check_release_concurrency(&cancelling).is_err());
        let other_group = GOOD.replace("group: release", "group: deploy");
        assert!(check_release_concurrency(&other_group).is_err());
        assert!(check_release_concurrency("name: x\n").is_err());
    }

    #[test]
    fn only_the_top_level_block_counts() {
        // A job-level `concurrency:` (indented) is not the workflow's.
        let nested = "jobs:\n  a:\n    concurrency:\n      group: release\n      queue: max\n";
        assert!(top_level_block(nested, "concurrency").is_none());
        let block = top_level_block(GOOD, "concurrency").unwrap();
        assert_eq!(block.len(), 3);
        assert_eq!(strip_comment("a: b # c"), "a: b ");
        assert_eq!(strip_comment("a: b#c"), "a: b#c");
    }
}
