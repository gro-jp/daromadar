//! `cargo xtask fixtures {scrub [<raw-dir> --out <fixture-dir>] | check}`: deterministic scrubbing of
//! captured fixtures and the check for leaked personal data or tokens (spec 11 §9).
//!
//! Fixtures live under `crates/<crate>/testdata/probes/` (live-probe captures, `<cli>/<probe-id>/`, and
//! MCP request sequences `<client>-<version>/`) and `crates/<crate>/testdata/golden/` (golden wire
//! transcripts, `<cli>/<name>/`). Every directory below those two roots that directly holds a file is
//! a *fixture directory* and needs a `meta.toml` (spec 11 §9 keys). Files directly in a root (for
//! example a probe note such as `testdata/probes/durability.md`) are checked for leaks but need no
//! `meta.toml`. Snapshot-test files (`src/**/snapshots/`) are written by the tests themselves and are
//! not fixtures in this sense.
//!
//! Hidden files (a path component starting with `.`) get special care, because vendor CLI profile
//! captures are exactly such files (`.claude.json`, `.codex/auth.json`, `.config/…`) and hold OAuth
//! tokens: `fixtures scrub` never copies them out of a raw capture, and `fixtures check` reports every
//! one it finds under the fixture roots. The only exceptions are [`ALLOWED_HIDDEN`] names (`.gitkeep`,
//! and macOS's git-ignored `.DS_Store`) outside hidden directories.
//!
//! Files that are not UTF-8 are allowed only when they are PNG or JPEG images (screenshots). Any other
//! non-UTF-8 file, for example a JSONL capture cut in the middle of a multi-byte character, cannot be
//! scrubbed: `fixtures scrub` fails on it and `fixtures check` reports it.
//!
//! - `fixtures scrub <raw-dir> --out <fixture-dir>` scrubs a raw capture (for example
//!   `target/probes/raw/PC-1/<timestamp>/`) into a new fixture directory. All files are scrubbed
//!   together, so ids map consistently across them. `meta.toml` is copied unscrubbed with
//!   `scrub_version` set to the current rule version; PNG and JPEG images are copied as they are.
//!   The output directory must not exist yet or be empty: a fixture is replaced whole, never patched.
//! - `fixtures scrub` without arguments re-scrubs every committed fixture in place (after a rule
//!   change), each as one whole with its subdirectories, as `--out` wrote it ([`fixture_units`]).
//!   Scrubbing is idempotent, so an already clean fixture is left byte for byte unchanged.
//! - `fixtures check` (run by `cargo xtask verify --full`) fails when any fixture file contains a
//!   forbidden pattern (module [`check`]) or a fixture's `meta.toml` misses a key. It prints file, line
//!   and rule, never the matched text.

pub mod check;
pub mod scrub;

use crate::root::workspace_root;
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Component, Path, PathBuf};
use std::process::{Command, Stdio};

use anyhow::{Context, bail};
use clap::{Args, Subcommand};
use toml_edit::DocumentMut;
use walkdir::WalkDir;

use crate::output;
use crate::verify::exec::EnvView;

use self::check::{Finding, check_meta, check_text};
use self::scrub::{HostMatcher, SCRUB_VERSION, ScrubContext, scrub_fixture_with};

/// The fixture roots inside each crate directory (spec 11 §9).
pub const FIXTURE_ROOTS: &[&str] = &["testdata/probes", "testdata/golden"];

/// The metadata file every fixture directory holds.
pub const META_FILE: &str = "meta.toml";

/// Hidden file names that may sit in a fixture tree (outside hidden directories): an empty-directory
/// marker and macOS Finder metadata (git-ignored). Neither holds captured content.
pub const ALLOWED_HIDDEN: &[&str] = &[".gitkeep", ".DS_Store"];

/// Whether `bytes` start with a PNG or JPEG signature: the only non-UTF-8 files a fixture may hold.
fn is_image(bytes: &[u8]) -> bool {
    bytes.starts_with(b"\x89PNG") || bytes.starts_with(&[0xFF, 0xD8, 0xFF])
}

/// How a file under a fixture root is treated by [`discover`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Visibility {
    /// No path component starts with a dot: checked as a fixture file.
    Visible,
    /// An [`ALLOWED_HIDDEN`] name outside hidden directories: skipped.
    Allowed,
    /// Any other hidden file, or a file inside a hidden directory: reported by `fixtures check`.
    Hidden,
}

fn visibility(path: &Path, base: &Path) -> Visibility {
    let Ok(rel) = path.strip_prefix(base) else {
        return Visibility::Visible;
    };
    let names: Vec<String> = rel
        .components()
        .map(|c| c.as_os_str().to_string_lossy().into_owned())
        .collect();
    let Some((file, dirs)) = names.split_last() else {
        return Visibility::Visible;
    };
    let hidden_dir = dirs.iter().any(|d| d.starts_with('.'));
    if !hidden_dir && ALLOWED_HIDDEN.contains(&file.as_str()) {
        Visibility::Allowed
    } else if hidden_dir || file.starts_with('.') {
        Visibility::Hidden
    } else {
        Visibility::Visible
    }
}

/// Arguments of `cargo xtask fixtures`.
#[derive(Debug, Clone, Args)]
pub struct FixturesArgs {
    /// What to do with the fixtures.
    #[command(subcommand)]
    pub action: FixturesAction,
}

/// The two fixture actions of spec 11 §9.
#[derive(Debug, Clone, Subcommand)]
pub enum FixturesAction {
    /// Apply the scrub rules (ids, tokens, paths, e-mail addresses, timestamps); idempotent. With
    /// `<RAW_DIR> --out <FIXTURE_DIR>` scrub a raw capture into a new fixture directory; without
    /// arguments re-scrub every committed fixture in place.
    Scrub {
        /// The raw capture directory (for example `target/probes/raw/PC-1/<timestamp>`).
        #[arg(value_name = "RAW_DIR", requires = "out")]
        raw_dir: Option<PathBuf>,
        /// The fixture directory to create (for example
        /// `crates/daromadar-providers/testdata/probes/claude/PC-1`).
        #[arg(long, value_name = "FIXTURE_DIR", requires = "raw_dir")]
        out: Option<PathBuf>,
    },
    /// Fail when a fixture contains a forbidden pattern or its `meta.toml` misses a key.
    Check,
}

/// One file of a fixture: its path relative to the fixture directory and its bytes.
#[derive(Debug, Clone, PartialEq, Eq)]
struct FixtureFile {
    /// The key for sorting and scrubbing: the components joined with `/`.
    rel: String,
    /// The path relative to the fixture directory, as found on disk; every read and write uses it.
    rel_path: PathBuf,
    bytes: Vec<u8>,
}

/// The `/`-joined key of a relative path, or why the path cannot be a fixture file name: only
/// normal components, each valid UTF-8 and without `\` (on POSIX a backslash is an ordinary name
/// byte, so `a\..\..\x` would turn into `a/../../x` once joined with `/`).
fn rel_key(rel: &Path) -> anyhow::Result<String> {
    let mut parts = Vec::new();
    for component in rel.components() {
        let Component::Normal(name) = component else {
            bail!("`{}` is not a plain relative path", rel.display());
        };
        let Some(name) = name.to_str() else {
            bail!(
                "`{}` has a name that is not UTF-8; rename it before scrubbing",
                rel.display()
            );
        };
        if name.contains('\\') {
            bail!(
                "`{}` has a backslash in a file name; rename it before scrubbing",
                rel.display()
            );
        }
        parts.push(name);
    }
    Ok(parts.join("/"))
}

/// Reads every non-hidden regular file below `dir` (recursively), sorted by relative path string.
///
/// # Errors
///
/// Fails when a file cannot be read, a name is not UTF-8 or holds a backslash ([`rel_key`]), or two
/// files map to the same key.
fn read_tree(dir: &Path) -> anyhow::Result<Vec<FixtureFile>> {
    let mut files = Vec::new();
    for entry in WalkDir::new(dir).sort_by_file_name() {
        let entry = entry.with_context(|| format!("walking {}", dir.display()))?;
        if !entry.file_type().is_file() || is_hidden(entry.path(), dir) {
            continue;
        }
        let rel_path = entry
            .path()
            .strip_prefix(dir)
            .context("walked outside the directory")?
            .to_path_buf();
        let rel = rel_key(&rel_path).with_context(|| format!("in {}", dir.display()))?;
        let bytes = fs::read(entry.path())
            .with_context(|| format!("reading {}", entry.path().display()))?;
        files.push(FixtureFile {
            rel,
            rel_path,
            bytes,
        });
    }
    // Plain string order (walkdir's per-directory order differs for names like `a-b/` vs `a/`).
    files.sort_by(|a, b| a.rel.cmp(&b.rel));
    if let Some(pair) = files.windows(2).find(|pair| pair[0].rel == pair[1].rel) {
        bail!(
            "two files in {} map to the same fixture path `{}`",
            dir.display(),
            pair[0].rel
        );
    }
    Ok(files)
}

/// Whether any component of `path` below `base` starts with a dot.
fn is_hidden(path: &Path, base: &Path) -> bool {
    path.strip_prefix(base).is_ok_and(|rel| {
        rel.components()
            .any(|c| c.as_os_str().to_string_lossy().starts_with('.'))
    })
}

/// Scrubs one fixture's files: UTF-8 files (except `meta.toml`) go through the scrubber together;
/// `meta.toml` gets the current `scrub_version`; PNG and JPEG images are returned unchanged.
///
/// # Errors
///
/// Fails when `meta.toml` is not valid UTF-8 TOML, or a file is neither UTF-8 nor an image (such a
/// file cannot be scrubbed, and copying it would copy every secret in it). The callers build rule 9's
/// matcher first ([`HostMatcher::new`]), so a matcher that cannot be built scrubs nothing.
fn scrub_files(files: &[FixtureFile], hosts: &HostMatcher) -> anyhow::Result<Vec<FixtureFile>> {
    let paths: BTreeMap<&str, &Path> = files
        .iter()
        .map(|f| (f.rel.as_str(), f.rel_path.as_path()))
        .collect();
    let mut texts = Vec::new();
    let mut out = Vec::new();
    for file in files {
        // A capture may hold one per directory (`main/meta.toml`): every fixture directory needs one.
        if file.rel_path.file_name().is_some_and(|n| n == META_FILE) {
            let text = std::str::from_utf8(&file.bytes).context("meta.toml is not UTF-8")?;
            out.push(FixtureFile {
                rel: file.rel.clone(),
                rel_path: file.rel_path.clone(),
                bytes: stamp_scrub_version(text)?.into_bytes(),
            });
        } else {
            match std::str::from_utf8(&file.bytes) {
                Ok(text) => texts.push((file.rel.clone(), text.to_string())),
                Err(_) if is_image(&file.bytes) => out.push(file.clone()),
                Err(err) => bail!(
                    "{} is not UTF-8 ({err}) and not a PNG or JPEG image, so it cannot be scrubbed; \
                     re-capture it whole or leave it out of the fixture",
                    file.rel
                ),
            }
        }
    }
    for (rel, text) in scrub_fixture_with(&texts, hosts) {
        let rel_path = paths
            .get(rel.as_str())
            .map(|p| p.to_path_buf())
            .context("the scrubber returned a path it was not given")?;
        out.push(FixtureFile {
            rel,
            rel_path,
            bytes: text.into_bytes(),
        });
    }
    out.sort_by(|a, b| a.rel.cmp(&b.rel));
    Ok(out)
}

/// Every destination of `files` under `out`, checked before anything is written: each path stays
/// under `out` (normal components only) and no two files share one.
fn destinations(out: &Path, files: &[FixtureFile]) -> anyhow::Result<Vec<PathBuf>> {
    let mut seen = BTreeSet::new();
    let mut dests = Vec::with_capacity(files.len());
    for file in files {
        if !file
            .rel_path
            .components()
            .all(|c| matches!(c, Component::Normal(_)))
        {
            bail!("`{}` would leave {}", file.rel, out.display());
        }
        let dest = out.join(&file.rel_path);
        if !seen.insert(dest.clone()) {
            bail!("two files would be written to {}", dest.display());
        }
        dests.push(dest);
    }
    Ok(dests)
}

/// Sets `scrub_version` in a `meta.toml` text, keeping its formatting.
fn stamp_scrub_version(meta: &str) -> anyhow::Result<String> {
    let mut doc: DocumentMut = meta.parse().context("meta.toml is not valid TOML")?;
    let current = doc
        .get("scrub_version")
        .and_then(toml_edit::Item::as_integer);
    if current != Some(SCRUB_VERSION) {
        doc["scrub_version"] = toml_edit::value(SCRUB_VERSION);
    }
    Ok(doc.to_string())
}

/// Scrubs the raw capture `raw` into the new fixture directory `out`. Returns the number of files
/// written.
///
/// # Errors
///
/// Fails when `out` exists and is not empty, equals `raw`, a file cannot be read, scrubbed (see
/// [`scrub_files`]) or written. Every file is scrubbed before the first one is written.
pub fn scrub_into(raw: &Path, out: &Path, ctx: &ScrubContext) -> anyhow::Result<usize> {
    if raw == out {
        bail!(
            "RAW_DIR and --out are the same directory; run `cargo xtask fixtures scrub` without arguments to re-scrub in place"
        );
    }
    if out.exists() && fs::read_dir(out)?.next().is_some() {
        bail!(
            "{} exists and is not empty; a fixture is replaced whole: remove it first",
            out.display()
        );
    }
    let files = read_tree(raw)?;
    if files.is_empty() {
        bail!("{} holds no files to scrub", raw.display());
    }
    let scrubbed = scrub_files(&files, &HostMatcher::new(ctx)?)?;
    let dests = destinations(out, &scrubbed)?;
    for (file, dest) in scrubbed.iter().zip(&dests) {
        if let Some(parent) = dest.parent() {
            fs::create_dir_all(parent).with_context(|| format!("creating {}", parent.display()))?;
        }
        fs::write(dest, &file.bytes).with_context(|| format!("writing {}", dest.display()))?;
    }
    Ok(scrubbed.len())
}

/// Re-scrubs one fixture directory in place, writing only files whose content changes. Returns the
/// number of files rewritten.
///
/// # Errors
///
/// Fails when a file cannot be read, scrubbed (see [`scrub_files`]) or written. Every file is
/// scrubbed before the first one is rewritten.
pub fn scrub_in_place(dir: &Path, ctx: &ScrubContext) -> anyhow::Result<usize> {
    scrub_in_place_with(dir, &HostMatcher::new(ctx)?)
}

/// [`scrub_in_place`] with rule 9's matcher built once by the caller.
fn scrub_in_place_with(dir: &Path, hosts: &HostMatcher) -> anyhow::Result<usize> {
    let files = read_tree(dir)?;
    let scrubbed = scrub_files(&files, hosts)?;
    if files.len() != scrubbed.len()
        || files
            .iter()
            .zip(&scrubbed)
            .any(|(before, after)| before.rel_path != after.rel_path)
    {
        bail!("scrubbing {} changed its file list", dir.display());
    }
    let mut rewritten = 0;
    for (before, after) in files.iter().zip(&scrubbed) {
        if before.bytes != after.bytes {
            let path = dir.join(&before.rel_path);
            fs::write(&path, &after.bytes)
                .with_context(|| format!("writing {}", path.display()))?;
            rewritten += 1;
        }
    }
    Ok(rewritten)
}

/// The fixtures of `tree`: each fixture directory that is not below another one. `fixtures scrub --out` scrubs a raw
/// capture as one whole, its subdirectories included (`main/`, `turn-files/`, the variants of a probe), so one state
/// numbers its ids and one offset rebases its times. A subdirectory scrubbed again on its own would move its earliest
/// time to the rebase epoch and break the deltas to its siblings.
pub fn fixture_units(tree: &FixtureTree) -> Vec<&Path> {
    let mut units: Vec<&Path> = Vec::new();
    // `fixture_dirs` is sorted by component, so a directory comes before everything below it.
    for dir in &tree.fixture_dirs {
        if !units.iter().any(|unit| dir.starts_with(unit)) {
            units.push(dir);
        }
    }
    units
}

/// `fixtures scrub` without arguments: re-scrubs every fixture of the workspace at `root` in place, each as one whole
/// ([`fixture_units`]). Returns the number of fixtures and of files rewritten.
///
/// # Errors
///
/// Fails when the tree cannot be read or a fixture cannot be scrubbed ([`scrub_in_place`]).
pub fn rescrub_all(root: &Path, ctx: &ScrubContext) -> anyhow::Result<(usize, usize)> {
    let hosts = HostMatcher::new(ctx)?;
    let tree = discover(root)?;
    let units = fixture_units(&tree);
    let mut rewritten = 0;
    for unit in &units {
        rewritten += scrub_in_place_with(unit, &hosts)?;
    }
    Ok((units.len(), rewritten))
}

/// Every fixture directory and every loose root file under `crates/*/testdata/{probes,golden}/`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct FixtureTree {
    /// Directories that directly hold a file (each needs a `meta.toml`), sorted.
    pub fixture_dirs: Vec<PathBuf>,
    /// Every non-hidden file under the roots (loose root files included), sorted.
    pub files: Vec<PathBuf>,
    /// Hidden files under the roots (see [`ALLOWED_HIDDEN`] for the skipped exceptions), sorted.
    pub hidden: Vec<PathBuf>,
}

/// Finds the fixtures of the workspace at `root`.
///
/// # Errors
///
/// Fails when a directory cannot be read.
pub fn discover(root: &Path) -> anyhow::Result<FixtureTree> {
    let mut tree = FixtureTree::default();
    let crates = root.join("crates");
    if !crates.is_dir() {
        return Ok(tree);
    }
    let mut crate_dirs: Vec<PathBuf> = fs::read_dir(&crates)?
        .filter_map(Result::ok)
        .map(|e| e.path())
        .filter(|p| p.is_dir())
        .collect();
    crate_dirs.sort();
    for crate_dir in crate_dirs {
        for fixture_root in FIXTURE_ROOTS {
            let base = crate_dir.join(fixture_root);
            if !base.is_dir() {
                continue;
            }
            for entry in WalkDir::new(&base).sort_by_file_name() {
                let entry = entry.with_context(|| format!("walking {}", base.display()))?;
                if !entry.file_type().is_file() {
                    continue;
                }
                match visibility(entry.path(), &base) {
                    Visibility::Visible => {}
                    Visibility::Allowed => continue,
                    Visibility::Hidden => {
                        tree.hidden.push(entry.path().to_path_buf());
                        continue;
                    }
                }
                tree.files.push(entry.path().to_path_buf());
                if let Some(parent) = entry.path().parent()
                    && parent != base
                    && tree.fixture_dirs.last().map(PathBuf::as_path) != Some(parent)
                {
                    tree.fixture_dirs.push(parent.to_path_buf());
                }
            }
        }
    }
    tree.fixture_dirs.sort();
    tree.fixture_dirs.dedup();
    tree.hidden.sort();
    Ok(tree)
}

/// Checks every fixture of the workspace at `root`. `local_user` is the `$USER` value on local
/// runs (`None` in CI).
///
/// # Errors
///
/// Fails when a directory or file cannot be read; rule violations are returned as findings.
pub fn check_tree(
    root: &Path,
    local_user: Option<&str>,
) -> anyhow::Result<(FixtureTree, Vec<Finding>)> {
    let tree = discover(root)?;
    let rel = |p: &Path| {
        p.strip_prefix(root)
            .unwrap_or(p)
            .to_string_lossy()
            .replace('\\', "/")
    };
    let mut findings = Vec::new();
    for dir in &tree.fixture_dirs {
        let meta = dir.join(META_FILE);
        if meta.is_file() {
            let text =
                fs::read_to_string(&meta).with_context(|| format!("reading {}", meta.display()))?;
            findings.extend(check_meta(&rel(&meta), &text));
        } else {
            findings.push(Finding {
                file: rel(dir),
                line: 0,
                column: 0,
                rule: format!("fixture directory has no {META_FILE}"),
            });
        }
    }
    for file in &tree.hidden {
        findings.push(Finding {
            file: rel(file),
            line: 0,
            column: 0,
            rule: "hidden file in a fixture tree (vendor profile files hold tokens; remove it)"
                .to_string(),
        });
    }
    for file in &tree.files {
        let bytes = fs::read(file).with_context(|| format!("reading {}", file.display()))?;
        if std::str::from_utf8(&bytes).is_err() && !is_image(&bytes) {
            findings.push(Finding {
                file: rel(file),
                line: 0,
                column: 0,
                rule: "neither UTF-8 nor a PNG/JPEG image, so it cannot be scrubbed".to_string(),
            });
        }
        let text = String::from_utf8_lossy(&bytes);
        findings.extend(check_text(&rel(file), &text, local_user));
    }
    Ok((tree, findings))
}

/// The dev machine's host names (`hostname` and its first label), for the host-name scrub rule.
fn local_host_names() -> Vec<String> {
    let Ok(out) = Command::new("hostname").stderr(Stdio::null()).output() else {
        return Vec::new();
    };
    let full = String::from_utf8_lossy(&out.stdout).trim().to_string();
    let mut names = Vec::new();
    if let Some(short) = full.split('.').next()
        && !short.is_empty()
        && short != full
    {
        names.push(short.to_string());
    }
    if !full.is_empty() {
        names.insert(0, full);
    }
    names
}

/// `$USER` on local runs; `None` when `CI` is set (spec 11 §9: "local runs only").
fn local_user() -> Option<String> {
    if std::env::var_os("CI").is_some() {
        return None;
    }
    std::env::var("USER").ok().filter(|u| !u.is_empty())
}

/// What identifies this machine.
fn local_context() -> ScrubContext {
    let home = EnvView::process().get("HOME");
    let resolved = home.as_ref().and_then(|h| fs::canonicalize(h).ok());
    let resolved = resolved.map(|h| h.to_string_lossy().into_owned());
    ScrubContext {
        host_names: local_host_names(),
        homes: home.into_iter().chain(resolved).collect(),
    }
}

/// Runs a fixture action.
///
/// # Errors
///
/// Fails when a fixture is not clean, or a scrub cannot read or write its files.
pub fn run(args: FixturesArgs) -> anyhow::Result<()> {
    let root = workspace_root();
    match args.action {
        FixturesAction::Scrub {
            raw_dir: Some(raw),
            out: Some(out),
        } => {
            let ctx = local_context();
            let written = scrub_into(&raw, &out, &ctx)?;
            output::notice(&format!(
                "fixtures scrub: wrote {written} file(s) to {} (scrub_version {SCRUB_VERSION}); \
                 run `cargo xtask fixtures check` next",
                out.display()
            ));
            Ok(())
        }
        FixturesAction::Scrub { .. } => {
            let (fixtures, rewritten) = rescrub_all(&root, &local_context())?;
            output::notice(&format!(
                "fixtures scrub: {fixtures} fixture(s), {rewritten} file(s) rewritten"
            ));
            Ok(())
        }
        FixturesAction::Check => {
            let user = local_user();
            let (tree, findings) = check_tree(&root, user.as_deref())?;
            for finding in &findings {
                output::notice(&format!("fixtures check: {finding}"));
            }
            if !findings.is_empty() {
                bail!(
                    "{} problem(s) in {} fixture file(s); scrub the raw capture again (hand edits to \
                     captured files are not allowed, spec 11 §9)",
                    findings.len(),
                    tree.files.len()
                );
            }
            output::notice(&format!(
                "fixtures check: {} fixture director(y/ies), {} file(s) clean",
                tree.fixture_dirs.len(),
                tree.files.len()
            ));
            Ok(())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    use super::scrub::MCP_PLACEHOLDER;

    /// A fresh temporary directory for one test.
    fn temp(name: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("xtask-fixtures-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    const META: &str = "probe = \"PC-1\"\ncli = \"claude\"\ncli_version = \"2.1.332\"\n\
        captured_on = \"2026-12-01\"\nrecipe_sha256 = \"00\"\nsynthetic = false\nsource = \"\"\n\
        scrub_version = 0\n";

    fn raw_capture(dir: &Path) {
        fs::write(dir.join(META_FILE), META).unwrap();
        fs::write(
            dir.join("stdout.jsonl"),
            "{\"session_id\":\"0190c3a1-2b3c-7d4e-8f50-123456789abc\",\"cwd\":\"/Users/someone/t\"}\n",
        )
        .unwrap();
        fs::create_dir_all(dir.join("server")).unwrap();
        fs::write(
            dir.join("server/log.jsonl"),
            "{\"Authorization\":\"Bearer dmcp_c2VjcmV0c2VjcmV0c2VjcmV0c2VjcmV0c2VjcmV0c2Vj\",\
             \"note\":\"0190c3a1-2b3c-7d4e-8f50-123456789abc\"}\n",
        )
        .unwrap();
        fs::write(dir.join("shot.png"), [0x89, b'P', b'N', b'G', 0xff, 0xfe]).unwrap();
        fs::write(dir.join(".DS_Store"), "ignored").unwrap();
    }

    #[test]
    fn scrub_into_writes_a_clean_fixture_with_consistent_ids() {
        let base = temp("into");
        let (raw, out) = (base.join("raw"), base.join("out"));
        fs::create_dir_all(&raw).unwrap();
        raw_capture(&raw);
        let written = scrub_into(&raw, &out, &ScrubContext::default()).unwrap();
        assert_eq!(written, 4);
        let stdout = fs::read_to_string(out.join("stdout.jsonl")).unwrap();
        let log = fs::read_to_string(out.join("server/log.jsonl")).unwrap();
        assert!(stdout.contains("00000000-0000-7000-8000-000000000001"));
        assert!(stdout.contains("/HOME/t"));
        assert!(log.contains("\"note\":\"00000000-0000-7000-8000-000000000001\""));
        assert!(log.contains(MCP_PLACEHOLDER));
        assert_eq!(
            fs::read(out.join("shot.png")).unwrap(),
            [0x89, b'P', b'N', b'G', 0xff, 0xfe]
        );
        assert!(!out.join(".DS_Store").exists());
        let meta = fs::read_to_string(out.join(META_FILE)).unwrap();
        assert!(meta.contains(&format!("scrub_version = {SCRUB_VERSION}")));
        assert!(meta.starts_with("probe = \"PC-1\"\ncli = \"claude\""));
        for file in ["stdout.jsonl", "server/log.jsonl"] {
            let text = fs::read_to_string(out.join(file)).unwrap();
            assert!(check_text(file, &text, None).is_empty(), "{file}: {text}");
        }
        assert!(check_meta(META_FILE, &meta).is_empty());

        // A second scrub into the same, now non-empty, directory is refused.
        assert!(scrub_into(&raw, &out, &ScrubContext::default()).is_err());
        assert!(scrub_into(&raw, &raw, &ScrubContext::default()).is_err());
        let empty = base.join("empty");
        fs::create_dir_all(&empty).unwrap();
        assert!(scrub_into(&empty, &base.join("out2"), &ScrubContext::default()).is_err());
        let _ = fs::remove_dir_all(&base);
    }

    /// `fixtures scrub` fails with a clear message, and writes nothing, when the host-name rule
    /// cannot be built: a 4096-character host name pushes its regex over the size limit.
    #[test]
    fn scrub_fails_closed_when_the_host_rule_cannot_be_built() {
        let base = temp("host-rule");
        let (raw, out) = (base.join("raw"), base.join("out"));
        fs::create_dir_all(&raw).unwrap();
        raw_capture(&raw);
        let ctx = ScrubContext {
            host_names: vec!["a".repeat(4_096)],
            ..ScrubContext::default()
        };
        let err = format!("{:#}", scrub_into(&raw, &out, &ctx).unwrap_err());
        assert!(
            err.contains("cannot build the host-name scrub rule") && err.contains("size limit"),
            "{err}"
        );
        assert!(!out.exists());
        let before = read_tree(&raw).unwrap();
        assert!(scrub_in_place(&raw, &ctx).is_err());
        assert_eq!(read_tree(&raw).unwrap(), before);
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn scrub_in_place_is_idempotent() {
        let dir = temp("in-place");
        raw_capture(&dir);
        let ctx = ScrubContext::default();
        assert_eq!(scrub_in_place(&dir, &ctx).unwrap(), 3); // meta.toml, stdout, log
        let snapshot = read_tree(&dir).unwrap();
        assert_eq!(scrub_in_place(&dir, &ctx).unwrap(), 0);
        assert_eq!(read_tree(&dir).unwrap(), snapshot);
        let _ = fs::remove_dir_all(&dir);
    }

    /// A fixture with variants (PC-10's `sigint/` and `sigterm/`) was rebased as a whole; scrubbing it again changes
    /// nothing, also in the variant whose times are not the earliest, and the meta files of every level are stamped.
    #[test]
    fn rescrub_all_keeps_the_deltas_between_the_variants_of_a_fixture() {
        let root = temp("units");
        let fixture = root.join("crates/demo/testdata/probes/claude/PC-10");
        let meta = META.replace("scrub_version = 0", "scrub_version = 1");
        for (variant, at) in [("sigint", "00:00:00"), ("sigterm", "00:01:05")] {
            let dir = fixture.join(variant);
            fs::create_dir_all(&dir).unwrap();
            fs::write(dir.join(META_FILE), &meta).unwrap();
            fs::write(
                dir.join("stdout.jsonl"),
                format!("{{\"timestamp\":\"2026-01-01T{at}.000Z\"}}\n"),
            )
            .unwrap();
        }
        fs::write(fixture.join(META_FILE), &meta).unwrap();
        let tree = discover(&root).unwrap();
        assert_eq!(fixture_units(&tree), [fixture.as_path()]);
        assert_eq!(
            rescrub_all(&root, &ScrubContext::default()).unwrap(),
            (1, 3)
        );
        let late = fs::read_to_string(fixture.join("sigterm/stdout.jsonl")).unwrap();
        assert_eq!(late, "{\"timestamp\":\"2026-01-01T00:01:05.000Z\"}\n");
        let stamped = format!("scrub_version = {SCRUB_VERSION}");
        for dir in [&fixture, &fixture.join("sigint"), &fixture.join("sigterm")] {
            let text = fs::read_to_string(dir.join(META_FILE)).unwrap();
            assert!(text.contains(&stamped), "{text}");
        }
        assert_eq!(
            rescrub_all(&root, &ScrubContext::default()).unwrap(),
            (1, 0)
        );
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn discover_and_check_a_fixture_tree() {
        let root = temp("tree");
        let probes = root.join("crates/demo/testdata/probes");
        let good = probes.join("claude/PC-1");
        let bad = probes.join("claude/PC-2");
        let golden = root.join("crates/demo/testdata/golden/codex/two_tools");
        for dir in [&good, &bad, &golden] {
            fs::create_dir_all(dir).unwrap();
        }
        fs::write(
            good.join(META_FILE),
            META.replace(
                "scrub_version = 0",
                &format!("scrub_version = {SCRUB_VERSION}"),
            ),
        )
        .unwrap();
        fs::write(good.join("stdout.jsonl"), "{\"ok\":true}\n").unwrap();
        fs::write(bad.join("stdout.jsonl"), "key sk-abcdef\n").unwrap();
        fs::write(golden.join(META_FILE), "golden = \"two_tools\"\n").unwrap();
        fs::write(probes.join("durability.md"), "redb notes, no meta needed\n").unwrap();
        fs::write(probes.join(".DS_Store"), "x").unwrap();
        fs::write(good.join(".gitkeep"), "").unwrap();
        // Vendor profile captures are hidden files: reported, never skipped.
        fs::write(bad.join(".claude.json"), "{\"oauthAccount\":{}}").unwrap();
        fs::create_dir_all(bad.join(".codex")).unwrap();
        fs::write(bad.join(".codex/auth.json"), "{}").unwrap();
        fs::write(bad.join(".codex/.gitkeep"), "").unwrap();
        // A capture cut in the middle of a multi-byte character, and a screenshot.
        fs::write(bad.join("cut.jsonl"), b"{\"t\":\"\xE2\x82\"}\n").unwrap();
        fs::write(good.join("shot.jpg"), [0xFF, 0xD8, 0xFF, 0xE0, 0x00]).unwrap();

        let tree = discover(&root).unwrap();
        assert_eq!(
            tree.fixture_dirs,
            [golden.clone(), good.clone(), bad.clone()]
        );
        assert_eq!(tree.files.len(), 7);
        assert_eq!(
            tree.hidden,
            [
                bad.join(".claude.json"),
                bad.join(".codex/.gitkeep"),
                bad.join(".codex/auth.json")
            ]
        );

        let (_, findings) = check_tree(&root, None).unwrap();
        let lines: Vec<String> = findings.iter().map(ToString::to_string).collect();
        assert!(
            lines.iter().any(|l| l
                == "crates/demo/testdata/probes/claude/PC-2: fixture directory has no meta.toml"),
            "{lines:?}"
        );
        assert!(lines.iter().any(|l| l == "crates/demo/testdata/probes/claude/PC-2/stdout.jsonl:1:5: API key prefix `sk-`"), "{lines:?}");
        for hidden in [".claude.json", ".codex/auth.json", ".codex/.gitkeep"] {
            let line = format!(
                "crates/demo/testdata/probes/claude/PC-2/{hidden}: hidden file in a fixture tree"
            );
            assert!(lines.iter().any(|l| l.starts_with(&line)), "{lines:?}");
        }
        assert!(
            lines.iter().any(|l| l
                == "crates/demo/testdata/probes/claude/PC-2/cut.jsonl: neither UTF-8 nor a PNG/JPEG image, so it cannot be scrubbed"),
            "{lines:?}"
        );
        assert!(!lines.iter().any(|l| l.contains("shot.jpg")), "{lines:?}");
        assert!(
            lines.iter().any(|l| l.starts_with(
                "crates/demo/testdata/golden/codex/two_tools/meta.toml: missing key `cli`"
            )),
            "{lines:?}"
        );
        assert!(!lines.iter().any(|l| l.contains("PC-1")), "{lines:?}");
        assert!(
            !lines.iter().any(|l| l.contains("durability.md")),
            "{lines:?}"
        );
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn workspace_without_crates_has_no_fixtures() {
        let root = temp("empty-ws");
        assert_eq!(discover(&root).unwrap(), FixtureTree::default());
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn the_repository_fixtures_are_clean() {
        let (_, findings) = check_tree(&workspace_root(), None).unwrap();
        let lines: Vec<String> = findings.iter().map(ToString::to_string).collect();
        assert!(lines.is_empty(), "{}", lines.join("\n"));
    }

    #[test]
    fn meta_scrub_version_is_stamped_keeping_comments() {
        let meta = "probe = \"PC-1\"   # entry\nscrub_version = 0\n";
        assert_eq!(
            stamp_scrub_version(meta).unwrap(),
            format!("probe = \"PC-1\"   # entry\nscrub_version = {SCRUB_VERSION}\n")
        );
        let current = format!("probe = \"PC-1\"\nscrub_version = {SCRUB_VERSION} # current\n");
        assert_eq!(stamp_scrub_version(&current).unwrap(), current);
        assert!(stamp_scrub_version("probe = ").is_err());
    }

    #[test]
    fn hidden_paths_are_detected_relative_to_the_base() {
        let base = Path::new("/r/.cache/x");
        assert!(!is_hidden(&base.join("a/b.json"), base));
        assert!(is_hidden(&base.join(".git/config"), base));
        assert!(is_hidden(&base.join("a/.DS_Store"), base));
        assert_eq!(
            visibility(&base.join("a/b.json"), base),
            Visibility::Visible
        );
        assert_eq!(
            visibility(&base.join("a/.DS_Store"), base),
            Visibility::Allowed
        );
        assert_eq!(
            visibility(&base.join(".gitkeep"), base),
            Visibility::Allowed
        );
        assert_eq!(visibility(&base.join("a/.env"), base), Visibility::Hidden);
        assert_eq!(
            visibility(&base.join(".codex/.gitkeep"), base),
            Visibility::Hidden
        );
        assert_eq!(
            visibility(Path::new("/elsewhere/f"), base),
            Visibility::Visible
        );
        assert_eq!(visibility(base, base), Visibility::Visible);
    }

    #[test]
    fn scrub_refuses_non_utf8_text_and_copies_images() {
        let base = temp("non-utf8");
        let (raw, out) = (base.join("raw"), base.join("out"));
        fs::create_dir_all(&raw).unwrap();
        fs::write(raw.join(META_FILE), META).unwrap();
        fs::write(raw.join("shot.jpg"), [0xFF, 0xD8, 0xFF, 0xE0, 0x80]).unwrap();
        assert_eq!(scrub_into(&raw, &out, &ScrubContext::default()).unwrap(), 2);
        assert_eq!(
            fs::read(out.join("shot.jpg")).unwrap(),
            [0xFF, 0xD8, 0xFF, 0xE0, 0x80]
        );
        // A JSONL capture cut mid-character: nothing is written.
        fs::write(raw.join("cut.jsonl"), b"{\"token\":\"secret\xE2\x82").unwrap();
        let out2 = base.join("out2");
        let err = scrub_into(&raw, &out2, &ScrubContext::default()).unwrap_err();
        assert!(
            err.to_string().contains("cut.jsonl is not UTF-8"),
            "{err:#}"
        );
        assert!(!out2.exists());
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn run_check_on_the_repository() {
        assert!(
            run(FixturesArgs {
                action: FixturesAction::Check
            })
            .is_ok()
        );
    }

    /// Slow tier (`cargo nextest run --workspace --lib --profile slow`): this re-scrubs every fixture of the
    /// repository, so its time grows with the fixture count (about 130 to 170 ms alone with the step P fixtures,
    /// over the fast tier's 100 ms per test, spec 11 §5.1).
    mod slow {
        use super::super::{FixturesAction, FixturesArgs, run};

        /// Split from the check above (one flow per test, spec 11 §5.1). The fixtures are clean, so nothing is
        /// rewritten.
        #[test]
        fn run_scrub_on_the_repository() {
            assert!(
                run(FixturesArgs {
                    action: FixturesAction::Scrub {
                        raw_dir: None,
                        out: None
                    }
                })
                .is_ok()
            );
        }
    }

    /// Nothing exists below `out`, or it is empty.
    #[cfg(unix)]
    fn absent_or_empty(dir: &Path) -> bool {
        !dir.exists()
            || WalkDir::new(dir)
                .into_iter()
                .filter_map(Result::ok)
                .all(|e| e.file_type().is_dir())
    }

    #[cfg(unix)]
    #[test]
    fn scrub_into_rejects_backslash_names() {
        let base = temp("backslash");
        let raw = base.join("raw");
        let out = base.join("work/out");
        fs::create_dir_all(&raw).unwrap();
        fs::write(raw.join(META_FILE), META).unwrap();
        fs::write(raw.join("a\\..\\..\\escaped.txt"), "x\n").unwrap();
        let err = scrub_into(&raw, &out, &ScrubContext::default()).unwrap_err();
        assert!(format!("{err:#}").contains("backslash"), "{err:#}");
        assert!(!base.join("work/escaped.txt").exists());
        assert!(absent_or_empty(&out));
        let _ = fs::remove_dir_all(&base);
    }

    #[cfg(unix)]
    #[test]
    fn scrub_into_rejects_colliding_names() {
        let base = temp("collide");
        let raw = base.join("raw");
        let out = base.join("out");
        fs::create_dir_all(raw.join("a")).unwrap();
        fs::write(raw.join(META_FILE), META).unwrap();
        fs::write(raw.join("a/b.txt"), "first\n").unwrap();
        fs::write(raw.join("a\\b.txt"), "second\n").unwrap();
        assert!(scrub_into(&raw, &out, &ScrubContext::default()).is_err());
        assert!(absent_or_empty(&out));
        let _ = fs::remove_dir_all(&base);
    }

    #[cfg(unix)]
    #[test]
    fn scrub_in_place_never_writes_a_different_file() {
        let dir = temp("in-place-other");
        fs::create_dir_all(dir.join("a")).unwrap();
        fs::write(dir.join(META_FILE), META).unwrap();
        fs::write(dir.join("a/b.txt"), "clean\n").unwrap();
        fs::write(dir.join("a\\b.txt"), "key sk-abcdef\n").unwrap();
        assert!(scrub_in_place(&dir, &ScrubContext::default()).is_err());
        assert_eq!(fs::read(dir.join("a/b.txt")).unwrap(), b"clean\n");
        let _ = fs::remove_dir_all(&dir);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn non_utf8_names_are_rejected_not_merged() {
        use std::ffi::OsStr;
        use std::os::unix::ffi::OsStrExt as _;
        let base = temp("non-utf8-names");
        let raw = base.join("raw");
        fs::create_dir_all(&raw).unwrap();
        fs::write(raw.join(META_FILE), META).unwrap();
        fs::write(raw.join(OsStr::from_bytes(b"x\xff.txt")), "a\n").unwrap();
        fs::write(raw.join(OsStr::from_bytes(b"x\xfe.txt")), "b\n").unwrap();
        let err = scrub_into(&raw, &base.join("out"), &ScrubContext::default()).unwrap_err();
        assert!(format!("{err:#}").contains("not UTF-8"), "{err:#}");
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn rel_keys_join_normal_components_with_slashes() {
        assert_eq!(rel_key(Path::new("a/b.txt")).unwrap(), "a/b.txt");
        assert!(rel_key(Path::new("../x")).is_err());
        assert!(rel_key(Path::new("/abs")).is_err());
        assert!(rel_key(Path::new("a\\b")).is_err());
        let file = |rel: &str| FixtureFile {
            rel: rel.to_owned(),
            rel_path: PathBuf::from(rel),
            bytes: Vec::new(),
        };
        let out = Path::new("/o");
        assert!(destinations(out, &[file("a/b"), file("c")]).is_ok());
        assert!(destinations(out, &[file("a/../../x")]).is_err());
        assert!(destinations(out, &[file("a"), file("a")]).is_err());
    }

    #[test]
    fn host_names_come_from_the_hostname_command() {
        // Whatever the machine, the list holds no empty names and the full name first.
        let names = local_host_names();
        assert!(names.iter().all(|n| !n.is_empty()));
    }
}
