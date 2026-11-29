//! `cargo xtask ci-images --check`: the service images CI tests against are the ones the compose
//! file ships (spec 11 §8, spec 10 §4).
//!
//! It reads every image reference from `.github/workflows/ci.yml` and `.github/workflows/nightly.yml`
//! (keys `image:` and `*_image:`, for example the PostgreSQL matrix's `pg_image:
//! "postgres:18.7-trixie"`) and from `deploy/compose.yaml` (`image:`). References that contain an
//! expression (`${{ … }}` in workflows, `${VAR}` in compose files) are not compared. The rules
//! (spec 11 §8):
//!
//! - Every repository of [`SHARED_REPOSITORIES`] appears in `ci.yml` and in `nightly.yml`, from M0
//!   on, and in the compose file once it exists; a service dropped from CI fails.
//! - `nightly.yml` repeats the integration job's services, so it references exactly the images
//!   `ci.yml` references.
//! - Every compose reference of a shared repository appears in CI with the same tag and the same
//!   digest: a digest on either side requires the same digest on the other. CI may test further tags
//!   of a repository, such as PostgreSQL 16 next to the compose file's 18.
//! - [`COMPOSE_ONLY_REPOSITORIES`] (the collector, which `it-setup` starts with `docker run`) are
//!   exempt, and must not appear in CI; any other compose repository fails until it is classified.
//!
//! The compose file arrives with `m7-ops`; until it exists the compose rules are skipped with a
//! notice.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use anyhow::{Context as _, bail};
use clap::Args;
use regex::Regex;

use crate::output;
use crate::verify::exec::workspace_root;

/// The CI workflow, relative to the workspace root.
pub const CI_WORKFLOW: &str = ".github/workflows/ci.yml";
/// The nightly workflow, relative to the workspace root; its services repeat `ci.yml`'s.
pub const NIGHTLY_WORKFLOW: &str = ".github/workflows/nightly.yml";
/// The compose file, relative to the workspace root.
pub const COMPOSE_FILE: &str = "deploy/compose.yaml";

/// The service repositories CI tests and the compose file ships (spec 11 §8).
pub const SHARED_REPOSITORIES: &[&str] = &[
    "postgres",
    "valkey/valkey",
    "qdrant/qdrant",
    "clickhouse/clickhouse-server",
];

/// Compose repositories CI never runs as a service (the collector is started by `it-setup`).
pub const COMPOSE_ONLY_REPOSITORIES: &[&str] = &["otel/opentelemetry-collector-contrib"];

/// Arguments of `cargo xtask ci-images`.
#[derive(Debug, Clone, Default, Args)]
pub struct CiImagesArgs {
    /// Compare the image pins (the only mode).
    #[arg(long)]
    pub check: bool,
}

/// A parsed image reference `[registry/]repository[:tag][@digest]`.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct ImageRef {
    /// Repository with Docker Hub's implicit `docker.io/` and `library/` removed.
    pub repository: String,
    /// Tag, if any.
    pub tag: Option<String>,
    /// Digest (`sha256:…`), if any.
    pub digest: Option<String>,
    /// The reference as written.
    pub raw: String,
}

impl ImageRef {
    /// Parses a reference; `None` for templated references.
    pub fn parse(raw: &str) -> Option<Self> {
        if raw.contains('$') || raw.is_empty() {
            return None;
        }
        let (name, digest) = match raw.split_once('@') {
            Some((name, digest)) => (name, Some(digest.to_owned())),
            None => (raw, None),
        };
        let last_slash = name.rfind('/').map_or(0, |i| i + 1);
        let (repository, tag) = match name[last_slash..].rfind(':') {
            Some(colon) => (
                &name[..last_slash + colon],
                Some(name[last_slash + colon + 1..].to_owned()),
            ),
            None => (name, None),
        };
        let repository = repository.strip_prefix("docker.io/").unwrap_or(repository);
        let repository = repository.strip_prefix("library/").unwrap_or(repository);
        Some(Self {
            repository: repository.to_owned(),
            tag,
            digest,
            raw: raw.to_owned(),
        })
    }

    /// True when `self` (from compose) is matched by `other` (from CI): same repository, tag and
    /// digest, so a digest on either side requires the same digest on the other.
    fn matched_by(&self, other: &Self) -> bool {
        self.repository == other.repository && self.tag == other.tag && self.digest == other.digest
    }
}

/// Extracts image references from YAML text: values of `image:` and `<name>_image:` keys, block or
/// flow style, quoted or not. Comment lines are ignored.
pub fn extract_images(yaml: &str) -> Vec<ImageRef> {
    let pattern = match Regex::new(r#"(?:^|[\s{,])(?:[A-Za-z0-9]+_)?image:\s*["']?([^"'\s,}#]+)"#) {
        Ok(pattern) => pattern,
        Err(_) => return Vec::new(),
    };
    let mut images = BTreeSet::new();
    for line in yaml.lines() {
        if line.trim_start().starts_with('#') {
            continue;
        }
        for capture in pattern.captures_iter(line) {
            if let Some(image) = capture.get(1).and_then(|m| ImageRef::parse(m.as_str())) {
                images.insert(image);
            }
        }
    }
    images.into_iter().collect()
}

/// Compares the compose images with CI's (see the module documentation); returns one problem per
/// compose image that CI does not test exactly, per compose repository that is not classified, and
/// per compose-only repository that CI uses.
pub fn compare(ci: &[ImageRef], compose: &[ImageRef]) -> Vec<String> {
    let mut by_repo: BTreeMap<&str, Vec<&ImageRef>> = BTreeMap::new();
    for image in ci {
        by_repo
            .entry(image.repository.as_str())
            .or_default()
            .push(image);
    }
    let mut problems = Vec::new();
    for image in compose {
        let repo = image.repository.as_str();
        if COMPOSE_ONLY_REPOSITORIES.contains(&repo) {
            continue;
        }
        if !SHARED_REPOSITORIES.contains(&repo) {
            problems.push(format!(
                "{COMPOSE_FILE} uses `{}`, whose repository {repo} is neither shared with CI nor \
                 compose-only; classify it in xtask/src/ci_images.rs (spec 11 §8)",
                image.raw
            ));
            continue;
        }
        match by_repo.get(repo) {
            None => problems.push(format!(
                "{COMPOSE_FILE} uses `{}`, but {CI_WORKFLOW} does not test {repo}",
                image.raw
            )),
            Some(candidates) if !candidates.iter().any(|c| image.matched_by(c)) => {
                let ci_refs: Vec<&str> = candidates.iter().map(|c| c.raw.as_str()).collect();
                problems.push(format!(
                    "{COMPOSE_FILE} uses `{}`, but {CI_WORKFLOW} tests {} (tag and digest must be equal)",
                    image.raw,
                    ci_refs.join(", ")
                ));
            }
            Some(_) => {}
        }
    }
    for repo in COMPOSE_ONLY_REPOSITORIES {
        if let Some(candidates) = by_repo.get(repo) {
            for image in candidates {
                problems.push(format!(
                    "{CI_WORKFLOW} uses `{}`, but {repo} is compose-only; remove it from the list or \
                     from CI",
                    image.raw
                ));
            }
        }
    }
    problems
}

/// Every shared repository `file`'s images lack: one problem each.
pub fn missing_shared(file: &str, images: &[ImageRef]) -> Vec<String> {
    SHARED_REPOSITORIES
        .iter()
        .filter(|repo| !images.iter().any(|i| i.repository == **repo))
        .map(|repo| format!("{file} no longer tests {repo} (a shared service repository)"))
        .collect()
}

/// Images one workflow references and the other does not: one problem per image, naming the file
/// that lacks it.
pub fn workflow_drift(ci: &[ImageRef], nightly: &[ImageRef]) -> Vec<String> {
    let missing = |from: &[ImageRef], to: &[ImageRef], file: &str, other: &str| {
        from.iter()
            .filter(|image| !to.contains(image))
            .map(|image| format!("{file} uses `{}`, but {other} does not", image.raw))
            .collect::<Vec<_>>()
    };
    let mut problems = missing(ci, nightly, CI_WORKFLOW, NIGHTLY_WORKFLOW);
    problems.extend(missing(nightly, ci, NIGHTLY_WORKFLOW, CI_WORKFLOW));
    problems
}

fn read(root: &Path, file: &str) -> anyhow::Result<String> {
    let path = root.join(file);
    std::fs::read_to_string(&path).with_context(|| format!("reading {}", path.display()))
}

/// The check against the files under `root`.
///
/// # Errors
///
/// When a file cannot be read or an image differs.
pub fn check(root: &Path) -> anyhow::Result<()> {
    let ci_images = extract_images(&read(root, CI_WORKFLOW)?);
    let nightly_images = extract_images(&read(root, NIGHTLY_WORKFLOW)?);
    let mut problems = missing_shared(CI_WORKFLOW, &ci_images);
    problems.extend(missing_shared(NIGHTLY_WORKFLOW, &nightly_images));
    problems.extend(workflow_drift(&ci_images, &nightly_images));
    let compose_path = root.join(COMPOSE_FILE);
    let compose_images = if compose_path.is_file() {
        let images = extract_images(&read(root, COMPOSE_FILE)?);
        problems.extend(missing_shared(COMPOSE_FILE, &images));
        problems.extend(compare(&ci_images, &images));
        Some(images)
    } else {
        None
    };
    if !problems.is_empty() {
        bail!(
            "ci-images: CI service images differ:\n  {}",
            problems.join("\n  ")
        );
    }
    match compose_images {
        Some(images) => output::notice(&format!(
            "ci-images: ok ({} workflow image(s) agree; {} compose image(s) checked)",
            ci_images.len(),
            images.len()
        )),
        None => output::notice(&format!(
            "ci-images: ok ({} workflow image(s) agree); {COMPOSE_FILE} does not exist yet \
             (m7-ops), so nothing to compare it with",
            ci_images.len()
        )),
    }
    Ok(())
}

/// Runs the image-pin comparison on the repository.
///
/// # Errors
///
/// When the pins differ.
pub fn run(args: CiImagesArgs) -> anyhow::Result<()> {
    let CiImagesArgs { check: _ } = args;
    check(&workspace_root())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::verify::exec::scratch_dir;

    const CI: &str = r#"
    strategy:
      matrix:
        include:
          - pg: "16"
            pg_image: "postgres:16.16-trixie"
          - pg: "18"
            pg_image: "postgres:18.7-trixie"
    services:
      postgres:
        image: ${{ matrix.pg_image }}
      valkey:
        image: "valkey/valkey:9.2.1-alpine"
      qdrant: { image: 'qdrant/qdrant:v1.20.2', ports: ["6334:6334"] }
      clickhouse:
        image: "clickhouse/clickhouse-server:26.8.50.9"
      # image: "commented/out:1"
"#;

    /// Spec 10's compose services, with digests on the shared ones.
    const COMPOSE_PINNED: &str = "services:\n\
        \x20 postgres:\n    image: postgres:18.7-trixie@sha256:aaa\n\
        \x20 clickhouse:\n    image: clickhouse/clickhouse-server:26.8.50.9@sha256:bbb\n\
        \x20 collector:\n    image: otel/opentelemetry-collector-contrib:0.165.0\n\
        \x20 qdrant:\n    image: qdrant/qdrant:v1.20.2@sha256:ccc\n\
        \x20 valkey:\n    image: valkey/valkey:9.2.1-alpine@sha256:ddd\n";

    #[test]
    fn references_are_parsed() {
        let r = ImageRef::parse("docker.io/library/postgres:18.7-trixie@sha256:abc").unwrap();
        assert_eq!(r.repository, "postgres");
        assert_eq!(r.tag.as_deref(), Some("18.7-trixie"));
        assert_eq!(r.digest.as_deref(), Some("sha256:abc"));
        let r = ImageRef::parse("localhost:5000/team/app").unwrap();
        assert_eq!(r.repository, "localhost:5000/team/app");
        assert_eq!(r.tag, None);
        assert!(ImageRef::parse("${PG_IMAGE:-postgres:18}").is_none());
        assert!(ImageRef::parse("").is_none());
    }

    #[test]
    fn images_are_extracted_from_both_styles() {
        let repos: Vec<String> = extract_images(CI).into_iter().map(|i| i.raw).collect();
        assert_eq!(
            repos,
            [
                "clickhouse/clickhouse-server:26.8.50.9",
                "postgres:16.16-trixie",
                "postgres:18.7-trixie",
                "qdrant/qdrant:v1.20.2",
                "valkey/valkey:9.2.1-alpine",
            ]
        );
    }

    #[test]
    fn matching_compose_passes_and_a_differing_tag_is_detected() {
        let ci = extract_images(CI);
        let compose = extract_images(
            "services:\n  postgres:\n    image: postgres:18.7-trixie\n  valkey:\n    image: valkey/valkey:9.2.1-alpine\n  clickhouse:\n    image: clickhouse/clickhouse-server:26.8.50.9\n",
        );
        assert!(
            compare(&ci, &compose).is_empty(),
            "{:?}",
            compare(&ci, &compose)
        );
        // A compose digest that CI does not carry fails; the same digest in CI passes.
        let pinned = extract_images("image: postgres:18.7-trixie@sha256:abc\n");
        assert_eq!(compare(&ci, &pinned).len(), 1);
        let ci_pinned = extract_images(&CI.replace(
            "\"postgres:18.7-trixie\"",
            "\"postgres:18.7-trixie@sha256:abc\"",
        ));
        assert!(compare(&ci_pinned, &pinned).is_empty());
        let drifted =
            extract_images("services:\n  valkey:\n    image: \"valkey/valkey:9.2.2-alpine\"\n");
        let problems = compare(&ci, &drifted);
        assert_eq!(problems.len(), 1);
        assert!(problems[0].contains("valkey/valkey:9.2.2-alpine"));
        assert!(problems[0].contains("valkey/valkey:9.2.1-alpine"));
    }

    fn refs(raw: &[&str]) -> Vec<ImageRef> {
        raw.iter().map(|r| ImageRef::parse(r).unwrap()).collect()
    }

    #[test]
    fn digests_must_agree_when_both_pin_one() {
        let ci = refs(&["qdrant/qdrant:v1.20.2@sha256:aaa"]);
        assert!(compare(&ci, &refs(&["qdrant/qdrant:v1.20.2@sha256:aaa"])).is_empty());
        assert_eq!(
            compare(&ci, &refs(&["qdrant/qdrant:v1.20.2@sha256:bbb"])).len(),
            1
        );
    }

    #[test]
    fn compose_digest_requires_the_same_digest_in_ci() {
        let ci = refs(&["postgres:18.7-trixie"]);
        assert_eq!(
            compare(&ci, &refs(&["postgres:18.7-trixie@sha256:aaa"])).len(),
            1
        );
    }

    #[test]
    fn ci_digest_requires_the_same_digest_in_compose() {
        let ci = refs(&["qdrant/qdrant:v1.20.2@sha256:aaa"]);
        assert_eq!(compare(&ci, &refs(&["qdrant/qdrant:v1.20.2"])).len(), 1);
    }

    #[test]
    fn both_unpinned_or_both_same_digest_pass() {
        assert!(compare(&refs(&["valkey/valkey:9"]), &refs(&["valkey/valkey:9"])).is_empty());
        assert!(
            compare(
                &refs(&["valkey/valkey:9@sha256:x"]),
                &refs(&["valkey/valkey:9@sha256:x"])
            )
            .is_empty()
        );
    }

    #[test]
    fn compose_repository_missing_from_ci_is_reported() {
        let problems = compare(
            &refs(&["valkey/valkey:9.2.1-alpine"]),
            &refs(&["qdrant/qdrant:v1.20.2"]),
        );
        assert_eq!(problems.len(), 1);
        assert!(problems[0].contains("qdrant/qdrant"), "{}", problems[0]);
    }

    #[test]
    fn compose_only_collector_is_exempt_and_unclassified_service_fails() {
        let collector = refs(&["otel/opentelemetry-collector-contrib:0.165.0"]);
        assert!(compare(&extract_images(CI), &collector).is_empty());
        let problems = compare(&extract_images(CI), &refs(&["foo/bar:1"]));
        assert_eq!(problems.len(), 1);
        assert!(problems[0].contains("neither shared"), "{}", problems[0]);
        // The compose-only list cannot go stale: CI running the collector is reported.
        let mut ci = extract_images(CI);
        ci.extend(collector.clone());
        assert_eq!(compare(&ci, &collector).len(), 1);
    }

    #[test]
    fn shared_service_removed_from_both_workflows_fails() {
        let root = scratch_dir("ci-images-shared");
        std::fs::create_dir_all(root.join(".github/workflows")).unwrap();
        let without = CI.replace(
            "qdrant: { image: 'qdrant/qdrant:v1.20.2', ports: [\"6334:6334\"] }\n",
            "",
        );
        assert!(!without.contains("qdrant"));
        std::fs::write(root.join(CI_WORKFLOW), &without).unwrap();
        std::fs::write(root.join(NIGHTLY_WORKFLOW), &without).unwrap();
        let err = check(&root).unwrap_err().to_string();
        assert!(err.contains("no longer tests qdrant/qdrant"), "{err}");
        std::fs::create_dir_all(root.join("deploy")).unwrap();
        std::fs::write(root.join(COMPOSE_FILE), "image: qdrant/qdrant:v1.20.2\n").unwrap();
        let err = check(&root).unwrap_err().to_string();
        assert!(err.contains("qdrant/qdrant"), "{err}");
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn empty_workflows_fail() {
        let root = scratch_dir("ci-images-empty");
        std::fs::create_dir_all(root.join(".github/workflows")).unwrap();
        std::fs::write(root.join(CI_WORKFLOW), "jobs: {}\n").unwrap();
        std::fs::write(root.join(NIGHTLY_WORKFLOW), "jobs: {}\n").unwrap();
        assert!(check(&root).is_err());
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_pinned_compose_file_needs_the_same_digests_in_ci() {
        let root = scratch_dir("ci-images-pinned");
        std::fs::create_dir_all(root.join(".github/workflows")).unwrap();
        std::fs::create_dir_all(root.join("deploy")).unwrap();
        std::fs::write(root.join(CI_WORKFLOW), CI).unwrap();
        std::fs::write(root.join(NIGHTLY_WORKFLOW), CI).unwrap();
        std::fs::write(root.join(COMPOSE_FILE), COMPOSE_PINNED).unwrap();
        let err = check(&root).unwrap_err().to_string();
        assert_eq!(
            err.matches("tag and digest must be equal").count(),
            4,
            "{err}"
        );
        let pinned_ci = CI
            .replace(
                "\"postgres:18.7-trixie\"",
                "\"postgres:18.7-trixie@sha256:aaa\"",
            )
            .replace(
                "clickhouse-server:26.8.50.9\"",
                "clickhouse-server:26.8.50.9@sha256:bbb\"",
            )
            .replace(
                "qdrant/qdrant:v1.20.2'",
                "qdrant/qdrant:v1.20.2@sha256:ccc'",
            )
            .replace("valkey:9.2.1-alpine\"", "valkey:9.2.1-alpine@sha256:ddd\"");
        std::fs::write(root.join(CI_WORKFLOW), &pinned_ci).unwrap();
        std::fs::write(root.join(NIGHTLY_WORKFLOW), &pinned_ci).unwrap();
        assert!(check(&root).is_ok(), "{:?}", check(&root));
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn absent_compose_file_passes_and_present_files_are_compared() {
        let root = scratch_dir("ci-images");
        assert!(check(&root).is_err(), "the workflows are required");
        std::fs::create_dir_all(root.join("deploy")).unwrap();
        std::fs::create_dir_all(root.join(".github/workflows")).unwrap();
        std::fs::write(root.join(CI_WORKFLOW), CI).unwrap();
        std::fs::write(root.join(NIGHTLY_WORKFLOW), CI).unwrap();
        assert!(check(&root).is_ok(), "no compose file yet");
        std::fs::write(root.join(NIGHTLY_WORKFLOW), CI.replace("9.2.1", "9.2.0")).unwrap();
        assert!(check(&root).is_err(), "nightly drifted from ci");
        std::fs::write(root.join(NIGHTLY_WORKFLOW), CI).unwrap();
        std::fs::write(
            root.join(COMPOSE_FILE),
            "services:\n  v:\n    image: valkey/valkey:9.2.1-alpine\n",
        )
        .unwrap();
        // The compose file must hold every shared service as well.
        assert!(check(&root).is_err());
        std::fs::write(
            root.join(COMPOSE_FILE),
            "services:\n  v:\n    image: valkey/valkey:9.2.1-alpine\n  p:\n    image: postgres:18.7-trixie\n\
             \x20 q:\n    image: qdrant/qdrant:v1.20.2\n  c:\n    image: clickhouse/clickhouse-server:26.8.50.9\n",
        )
        .unwrap();
        assert!(check(&root).is_ok(), "{:?}", check(&root));
        std::fs::write(
            root.join(COMPOSE_FILE),
            "services:\n  v:\n    image: valkey/valkey:8\n  p:\n    image: postgres:18.7-trixie\n\
             \x20 q:\n    image: qdrant/qdrant:v1.20.2\n  c:\n    image: clickhouse/clickhouse-server:26.8.50.9\n",
        )
        .unwrap();
        assert!(check(&root).is_err());
        std::fs::remove_file(root.join(CI_WORKFLOW)).unwrap();
        assert!(check(&root).is_err());
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn workflow_drift_names_the_file_that_lacks_an_image() {
        let a =
            extract_images("image: valkey/valkey:9.2.1-alpine\npg_image: postgres:18.7-trixie\n");
        let b = extract_images("image: valkey/valkey:9.2.1-alpine\n");
        assert!(workflow_drift(&a, &a).is_empty());
        let problems = workflow_drift(&a, &b);
        assert_eq!(problems.len(), 1);
        assert!(problems[0].starts_with(CI_WORKFLOW), "{}", problems[0]);
        let problems = workflow_drift(&b, &a);
        assert!(problems[0].starts_with(NIGHTLY_WORKFLOW), "{}", problems[0]);
    }

    #[test]
    fn the_repository_passes_today() {
        assert!(run(CiImagesArgs { check: true }).is_ok());
    }
}
