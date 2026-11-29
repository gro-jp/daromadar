//! `cargo xtask next-version` and `cargo xtask set-version <x.y.z>`: release versioning (spec 00
//! §4.1, spec 11 §8.2 steps 1–3, owner decisions D10 and D11).
//!
//! The repository always holds version `0.0.0`. Nothing bumps it in a commit; the release workflow
//! computes the next version from the existing tags and stamps it into its own checkout only:
//!
//! - `next-version` reads `git tag --list`, keeps the tags matching [`TAG_PATTERN`]
//!   (`^v[0-9]{1,2}\.[0-9]{1,2}\.[0-9]{1,2}$`), takes the highest by numeric order and prints the next
//!   tag on standard output. No tag gives `v0.0.1`. The last part goes up by one; a part above 99
//!   becomes 0 and carries into the part before it (`v0.0.99 → v0.1.0`, `v0.99.99 → v1.0.0`); a carry
//!   out of the first part fails with [`VersionError::SequenceExhausted`] (`v99.99.99`), exit 1.
//! - `set-version <x.y.z>` (no leading `v`, each part 0–99) rewrites, from the current workspace
//!   version to the new one, the `[workspace.package] version`, the `version` of every internal
//!   `[workspace.dependencies]` entry (each entry whose `path` is under `crates/`) and the `version` of
//!   every workspace-member `[[package]]` entry of `Cargo.lock` (the entries without `source`), so later
//!   `--locked` commands pass offline. It edits with `toml_edit`, which keeps every comment, alignment
//!   and blank line of both files. It fails without writing anything when the number of rewritten
//!   occurrences differs from the expected `1 + internal entries + members`, and fails after writing
//!   when `cargo metadata --locked` then rejects the checkout. That call resolves the whole dependency
//!   graph against the rewritten `Cargo.lock` (no `--no-deps`: without the resolve, `--locked` compares
//!   nothing), so a lockfile that no longer matches the manifests fails here and not in a later build.
//!
//! Only the release workflow runs `set-version`, in a throwaway checkout; nothing is pushed back.

use std::ffi::OsString;
use std::fmt;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::LazyLock;

use anyhow::{Context, bail};
use clap::Args;
use regex::Regex;
use toml_edit::{DocumentMut, Item, Value};

use crate::output;

/// The release tags `next-version` considers; every other tag is ignored (spec 00 §4.1).
pub const TAG_PATTERN: &str = r"^v[0-9]{1,2}\.[0-9]{1,2}\.[0-9]{1,2}$";

/// The largest value of each version part.
pub const MAX_PART: u8 = 99;

/// Path prefix of the internal `[workspace.dependencies]` entries `set-version` rewrites.
const INTERNAL_PATH_PREFIX: &str = "crates/";

#[allow(clippy::expect_used)] // a constant pattern; covered by the unit tests
static TAG_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(TAG_PATTERN).expect("TAG_PATTERN is a valid regex"));

/// Arguments of `cargo xtask next-version` (none; it reads `git tag --list`).
#[derive(Debug, Clone, Default, Args)]
pub struct NextVersionArgs {}

/// Arguments of `cargo xtask set-version`.
#[derive(Debug, Clone, Args)]
pub struct SetVersionArgs {
    /// The version to stamp, without a leading `v` (for example `0.0.7`); each part 0–99.
    #[arg(value_name = "X.Y.Z")]
    pub version: String,
}

/// What [`run`] does.
#[derive(Debug, Clone)]
pub enum VersionTask {
    /// `cargo xtask next-version`.
    Next(NextVersionArgs),
    /// `cargo xtask set-version <x.y.z>`.
    Set(SetVersionArgs),
}

/// A release version `major.minor.patch` with every part in `0..=99`.
///
/// The derived order compares `major`, then `minor`, then `patch` numerically, so `0.0.10` sorts
/// above `0.0.9`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Version {
    /// First part.
    pub major: u8,
    /// Second part.
    pub minor: u8,
    /// Third part.
    pub patch: u8,
}

impl Version {
    /// The first release, used when no release tag exists yet.
    pub const FIRST: Self = Self {
        major: 0,
        minor: 0,
        patch: 1,
    };

    /// Builds a version, checking that every part is at most [`MAX_PART`].
    ///
    /// # Errors
    ///
    /// [`VersionError::PartOutOfRange`] when a part is above 99.
    pub fn new(major: u8, minor: u8, patch: u8) -> Result<Self, VersionError> {
        for part in [major, minor, patch] {
            if part > MAX_PART {
                return Err(VersionError::PartOutOfRange {
                    input: format!("{major}.{minor}.{patch}"),
                    part: u64::from(part),
                });
            }
        }
        Ok(Self {
            major,
            minor,
            patch,
        })
    }

    /// Parses `x.y.z` (no leading `v`): exactly three parts of ASCII digits, each at most 99.
    ///
    /// # Errors
    ///
    /// [`VersionError::Malformed`] for any other shape, [`VersionError::PartOutOfRange`] for a part
    /// above 99.
    pub fn parse(input: &str) -> Result<Self, VersionError> {
        let malformed = || VersionError::Malformed {
            input: input.to_string(),
        };
        let parts: Vec<&str> = input.split('.').collect();
        let [major, minor, patch] = parts.as_slice() else {
            return Err(malformed());
        };
        let mut values = [0_u8; 3];
        for (slot, text) in values.iter_mut().zip([major, minor, patch]) {
            if text.is_empty() || !text.bytes().all(|b| b.is_ascii_digit()) {
                return Err(malformed());
            }
            // Digits only, so the only possible parse failure is overflow: out of range as well.
            let value: u64 = text.parse().unwrap_or(u64::MAX);
            *slot = u8::try_from(value)
                .ok()
                .filter(|v| *v <= MAX_PART)
                .ok_or_else(|| VersionError::PartOutOfRange {
                    input: input.to_string(),
                    part: value,
                })?;
        }
        Self::new(values[0], values[1], values[2])
    }

    /// Reads a release tag. Returns `None` for any tag that does not match [`TAG_PATTERN`].
    pub fn from_tag(tag: &str) -> Option<Self> {
        if !TAG_RE.is_match(tag) {
            return None;
        }
        Self::parse(&tag[1..]).ok()
    }

    /// The tag of this version: `v` followed by [`Display`](fmt::Display), for example `v0.1.0`.
    pub fn tag(&self) -> String {
        format!("v{self}")
    }

    /// The version after this one: the last part plus one, carrying at 99.
    ///
    /// # Errors
    ///
    /// [`VersionError::SequenceExhausted`] after `99.99.99`.
    pub fn next(self) -> Result<Self, VersionError> {
        let Self {
            major,
            minor,
            patch,
        } = self;
        if patch < MAX_PART {
            Self::new(major, minor, patch + 1)
        } else if minor < MAX_PART {
            Self::new(major, minor + 1, 0)
        } else if major < MAX_PART {
            Self::new(major + 1, 0, 0)
        } else {
            Err(VersionError::SequenceExhausted { last: self })
        }
    }
}

impl fmt::Display for Version {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}.{}.{}", self.major, self.minor, self.patch)
    }
}

/// Why a version could not be computed or parsed.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum VersionError {
    /// The highest tag is `v99.99.99`; there is no next version.
    SequenceExhausted {
        /// The highest existing version.
        last: Version,
    },
    /// The text is not `x.y.z` made of ASCII digits.
    Malformed {
        /// The rejected text.
        input: String,
    },
    /// A part is above 99.
    PartOutOfRange {
        /// The rejected text.
        input: String,
        /// The offending part.
        part: u64,
    },
}

impl fmt::Display for VersionError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::SequenceExhausted { last } => write!(
                f,
                "version sequence exhausted: {} is the last release tag; each part ends at {MAX_PART}",
                last.tag()
            ),
            Self::Malformed { input } => write!(
                f,
                "`{input}` is not a version of the form x.y.z (digits only, no leading `v`)"
            ),
            Self::PartOutOfRange { input, part } => write!(
                f,
                "`{input}` has the part {part}; every part must be in 0..={MAX_PART}"
            ),
        }
    }
}

impl std::error::Error for VersionError {}

/// The next release version from the existing tags (spec 00 §4.1).
///
/// Tags that do not match [`TAG_PATTERN`] are ignored; the highest remaining tag by numeric order is
/// incremented. No matching tag gives [`Version::FIRST`] (`v0.0.1`).
///
/// # Errors
///
/// [`VersionError::SequenceExhausted`] when the highest tag is `v99.99.99`.
pub fn next_version(tags: &[&str]) -> Result<Version, VersionError> {
    match tags.iter().filter_map(|tag| Version::from_tag(tag)).max() {
        None => Ok(Version::FIRST),
        Some(highest) => highest.next(),
    }
}

/// The result of [`set_version`]: both files rewritten in memory, and the occurrence counts.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Stamped {
    /// The rewritten root `Cargo.toml`.
    pub manifest: String,
    /// The rewritten `Cargo.lock`.
    pub lockfile: String,
    /// The workspace version before the rewrite (`0.0.0` in the repository).
    pub from: String,
    /// The stamped version.
    pub to: Version,
    /// Number of internal `[workspace.dependencies]` entries rewritten.
    pub internal_entries: usize,
    /// Number of workspace-member `Cargo.lock` entries rewritten.
    pub lock_entries: usize,
}

impl Stamped {
    /// Total occurrences rewritten: the workspace version, the internal entries and the lock entries.
    pub fn rewritten(&self) -> usize {
        1 + self.internal_entries + self.lock_entries
    }
}

/// Why [`set_version`] refused to rewrite.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum SetVersionError {
    /// A file is not valid TOML.
    Parse {
        /// `Cargo.toml` or `Cargo.lock`.
        file: &'static str,
        /// The parser's message.
        message: String,
    },
    /// A required key is missing or has the wrong type.
    Missing {
        /// `Cargo.toml` or `Cargo.lock`.
        file: &'static str,
        /// The dotted key.
        key: &'static str,
    },
    /// The number of rewritten occurrences differs from `1 + internal entries + members`.
    CountMismatch {
        /// The workspace version that was searched for.
        from: String,
        /// Internal `[workspace.dependencies]` entries (path under `crates/`).
        internal_expected: usize,
        /// Internal entries whose `version` equalled `from` and were rewritten.
        internal_rewritten: usize,
        /// Workspace members listed in `[workspace] members`.
        members: usize,
        /// `Cargo.lock` entries without `source` whose `version` equalled `from` and were rewritten.
        lock_rewritten: usize,
    },
}

impl fmt::Display for SetVersionError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Parse { file, message } => write!(f, "{file} is not valid TOML: {message}"),
            Self::Missing { file, key } => {
                write!(f, "{file} has no `{key}` (or it has the wrong type)")
            }
            Self::CountMismatch {
                from,
                internal_expected,
                internal_rewritten,
                members,
                lock_rewritten,
            } => write!(
                f,
                "occurrence count mismatch, nothing written: expected 1 + {internal_expected} internal \
                 entries + {members} members = {} occurrences of version \"{from}\", found 1 + \
                 {internal_rewritten} + {lock_rewritten} = {}; an internal dependency or a member's \
                 Cargo.lock entry does not carry the workspace version",
                1 + internal_expected + members,
                1 + internal_rewritten + lock_rewritten
            ),
        }
    }
}

impl std::error::Error for SetVersionError {}

/// Rewrites the workspace version in the root manifest and lockfile text (spec 00 §4.1).
///
/// Pure: reads and returns text only. The current version is `[workspace.package] version`; every
/// internal `[workspace.dependencies]` entry (with a `path` under `crates/`) and every `Cargo.lock`
/// `[[package]]` entry without `source` must carry exactly that version string, and each is set to
/// `to`. Registry and git entries of `Cargo.lock` are never touched. Formatting (comments, alignment,
/// blank lines) is preserved.
///
/// # Errors
///
/// [`SetVersionError::Parse`] or [`SetVersionError::Missing`] for malformed input, and
/// [`SetVersionError::CountMismatch`] when the rewritten occurrences are not exactly
/// `1 + internal entries + members`.
pub fn set_version(
    manifest: &str,
    lockfile: &str,
    to: Version,
) -> Result<Stamped, SetVersionError> {
    let new = to.to_string();
    let mut manifest_doc: DocumentMut = manifest.parse().map_err(|e| SetVersionError::Parse {
        file: "Cargo.toml",
        message: format!("{e}"),
    })?;
    let mut lock_doc: DocumentMut = lockfile.parse().map_err(|e| SetVersionError::Parse {
        file: "Cargo.lock",
        message: format!("{e}"),
    })?;

    let workspace = manifest_doc
        .get_mut("workspace")
        .and_then(Item::as_table_like_mut)
        .ok_or(SetVersionError::Missing {
            file: "Cargo.toml",
            key: "workspace",
        })?;
    let members = workspace
        .get("members")
        .and_then(Item::as_array)
        .ok_or(SetVersionError::Missing {
            file: "Cargo.toml",
            key: "workspace.members",
        })?
        .len();

    let package_version = workspace
        .get_mut("package")
        .and_then(Item::as_table_like_mut)
        .and_then(|package| package.get_mut("version"))
        .ok_or(SetVersionError::Missing {
            file: "Cargo.toml",
            key: "workspace.package.version",
        })?;
    let from = package_version
        .as_str()
        .ok_or(SetVersionError::Missing {
            file: "Cargo.toml",
            key: "workspace.package.version",
        })?
        .to_string();
    replace_string(package_version, &new);

    let mut internal_expected = 0;
    let mut internal_rewritten = 0;
    if let Some(deps) = workspace
        .get_mut("dependencies")
        .and_then(Item::as_table_like_mut)
    {
        for (_, entry) in deps.iter_mut() {
            let Some(entry) = entry.as_table_like_mut() else {
                continue;
            };
            let internal = entry
                .get("path")
                .and_then(Item::as_str)
                .is_some_and(|path| {
                    path.trim_start_matches("./")
                        .starts_with(INTERNAL_PATH_PREFIX)
                });
            if !internal {
                continue;
            }
            internal_expected += 1;
            if let Some(version) = entry.get_mut("version")
                && version.as_str() == Some(from.as_str())
            {
                replace_string(version, &new);
                internal_rewritten += 1;
            }
        }
    }

    let packages = lock_doc
        .get_mut("package")
        .and_then(Item::as_array_of_tables_mut)
        .ok_or(SetVersionError::Missing {
            file: "Cargo.lock",
            key: "package",
        })?;
    let mut lock_rewritten = 0;
    for package in packages.iter_mut() {
        if package.contains_key("source") {
            continue;
        }
        if let Some(version) = package.get_mut("version")
            && version.as_str() == Some(from.as_str())
        {
            replace_string(version, &new);
            lock_rewritten += 1;
        }
    }

    if internal_rewritten != internal_expected || lock_rewritten != members {
        return Err(SetVersionError::CountMismatch {
            from,
            internal_expected,
            internal_rewritten,
            members,
            lock_rewritten,
        });
    }

    Ok(Stamped {
        manifest: manifest_doc.to_string(),
        lockfile: lock_doc.to_string(),
        from,
        to,
        internal_entries: internal_rewritten,
        lock_entries: lock_rewritten,
    })
}

/// Replaces a string value in place, keeping the whitespace and comment around it.
fn replace_string(item: &mut Item, new: &str) {
    if let Some(value) = item.as_value_mut() {
        let decor = value.decor().clone();
        *value = Value::from(new);
        *value.decor_mut() = decor;
    }
}

/// Stamps `to` into the checkout at `root` (its `Cargo.toml` and `Cargo.lock`).
///
/// With `write = false` it only reads both files and computes the rewrite (a dry run). With
/// `write = true` it writes both files and then requires `cargo metadata --locked` to succeed in
/// `root`. That command resolves the full graph, so `--locked` really compares `Cargo.lock` with the
/// manifests; it may download crates the local cache lacks (the release jobs build them next anyway).
///
/// # Errors
///
/// Fails when a file cannot be read or written, when [`set_version`] refuses, or when
/// `cargo metadata` fails after the rewrite.
pub fn stamp_checkout(root: &Path, to: Version, write: bool) -> anyhow::Result<Stamped> {
    let manifest_path = root.join("Cargo.toml");
    let lock_path = root.join("Cargo.lock");
    let manifest = fs::read_to_string(&manifest_path)
        .with_context(|| format!("reading {}", manifest_path.display()))?;
    let lockfile = fs::read_to_string(&lock_path)
        .with_context(|| format!("reading {}", lock_path.display()))?;
    let stamped = set_version(&manifest, &lockfile, to)?;
    if !write {
        return Ok(stamped);
    }
    fs::write(&manifest_path, &stamped.manifest)
        .with_context(|| format!("writing {}", manifest_path.display()))?;
    fs::write(&lock_path, &stamped.lockfile)
        .with_context(|| format!("writing {}", lock_path.display()))?;
    let status = Command::new(cargo_program())
        .args(["metadata", "--locked", "--format-version", "1"])
        .current_dir(root)
        .stdout(Stdio::null())
        .status()
        .context("running `cargo metadata`")?;
    if !status.success() {
        bail!(
            "`cargo metadata --locked` failed after stamping {to} ({status}); the rewritten \
             Cargo.toml / Cargo.lock in {} are inconsistent",
            root.display()
        );
    }
    Ok(stamped)
}

/// The cargo binary: `$CARGO` when run through cargo (as `cargo xtask` is), else `cargo` on `PATH`.
fn cargo_program() -> OsString {
    std::env::var_os("CARGO").unwrap_or_else(|| OsString::from("cargo"))
}

/// The repository root: the parent of this crate's directory.
fn workspace_root() -> anyhow::Result<PathBuf> {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .map(Path::to_path_buf)
        .context("xtask's manifest directory has no parent")
}

/// Whether `set-version` writes the real checkout. Unit-test builds never do: the lib.rs command
/// tests may run `set-version 0.0.7`, and the repository must keep `0.0.0` (spec 00 §4.1). In those
/// builds the command still reads both files and checks the occurrence count (a dry run).
const WRITES_REAL_CHECKOUT: bool = !cfg!(test);

/// Lists the repository's tags with `git tag --list`.
fn git_tags(root: &Path) -> anyhow::Result<Vec<String>> {
    let out = Command::new("git")
        .args(["tag", "--list"])
        .current_dir(root)
        .stderr(Stdio::inherit())
        .output()
        .context("running `git tag --list`")?;
    if !out.status.success() {
        bail!("`git tag --list` failed ({})", out.status);
    }
    let text = String::from_utf8(out.stdout).context("`git tag --list` printed non-UTF-8")?;
    Ok(text.lines().map(|l| l.trim().to_string()).collect())
}

/// Computes or stamps a release version.
///
/// `next-version` prints the tag (for example `v0.0.1`) on standard output and nothing else, so the
/// release workflow can capture it.
///
/// # Errors
///
/// Fails when the version sequence is exhausted, the version is malformed, the rewrite count does
/// not match, or `git` / `cargo metadata` fails.
pub fn run(task: VersionTask) -> anyhow::Result<()> {
    let root = workspace_root()?;
    match task {
        VersionTask::Next(_) => {
            let tags = git_tags(&root)?;
            let tags: Vec<&str> = tags.iter().map(String::as_str).collect();
            let next = next_version(&tags)?;
            output::line(&next.tag());
            Ok(())
        }
        VersionTask::Set(args) => {
            let to = Version::parse(&args.version)?;
            let stamped = stamp_checkout(&root, to, WRITES_REAL_CHECKOUT)?;
            let verb = if WRITES_REAL_CHECKOUT {
                "stamped"
            } else {
                "dry run (unit-test build, nothing written):"
            };
            output::notice(&format!(
                "set-version: {verb} {} -> {} in {} occurrences (workspace version, {} internal \
                 dependencies, {} Cargo.lock members)",
                stamped.from,
                stamped.to,
                stamped.rewritten(),
                stamped.internal_entries,
                stamped.lock_entries
            ));
            Ok(())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn v(major: u8, minor: u8, patch: u8) -> Version {
        Version::new(major, minor, patch).unwrap()
    }

    // ---- next-version (spec 00 §Tests, spec 11 §Tests) ----

    #[test]
    fn no_tags_gives_v0_0_1() {
        assert_eq!(next_version(&[]).unwrap().tag(), "v0.0.1");
    }

    #[test]
    fn spec_examples() {
        for (tag, next) in [
            ("v0.0.1", "v0.0.2"),
            ("v0.0.99", "v0.1.0"),
            ("v0.99.99", "v1.0.0"),
            ("v1.2.3", "v1.2.4"),
            ("v0.5.99", "v0.6.0"),
            ("v98.99.99", "v99.0.0"),
        ] {
            assert_eq!(next_version(&[tag]).unwrap().tag(), next, "after {tag}");
        }
    }

    #[test]
    fn v99_99_99_is_exhausted() {
        let err = next_version(&["v99.99.99"]).unwrap_err();
        assert_eq!(
            err,
            VersionError::SequenceExhausted {
                last: v(99, 99, 99)
            }
        );
        assert!(err.to_string().contains("exhausted"));
    }

    #[test]
    fn non_matching_tags_are_ignored() {
        let tags = [
            "v1.2",
            "v0.0.100",
            "v100.0.0",
            "v1.2.3-rc1",
            "0.0.5",
            "V0.0.9",
            " v0.0.9",
            "v0.0.9 ",
            "release-1",
            "",
        ];
        assert_eq!(next_version(&tags).unwrap(), Version::FIRST);
        let mut with_real = tags.to_vec();
        with_real.push("v0.0.3");
        assert_eq!(next_version(&with_real).unwrap().tag(), "v0.0.4");
    }

    #[test]
    fn highest_tag_is_numeric_not_lexical() {
        assert_eq!(
            next_version(&["v0.0.9", "v0.0.10", "v0.0.2"])
                .unwrap()
                .tag(),
            "v0.0.11"
        );
        assert_eq!(
            next_version(&["v0.10.0", "v0.9.99", "v0.2.50"])
                .unwrap()
                .tag(),
            "v0.10.1"
        );
        assert_eq!(
            next_version(&["v2.0.0", "v10.0.0"]).unwrap().tag(),
            "v10.0.1"
        );
    }

    #[test]
    fn two_digit_parts_with_leading_zero_match_the_pattern() {
        assert_eq!(Version::from_tag("v00.01.09"), Some(v(0, 1, 9)));
    }

    // ---- Version parsing ----

    #[test]
    fn parse_accepts_x_y_z() {
        assert_eq!(Version::parse("0.0.7").unwrap(), v(0, 0, 7));
        assert_eq!(Version::parse("99.99.99").unwrap(), v(99, 99, 99));
        assert_eq!(Version::parse("1.20.3").unwrap().to_string(), "1.20.3");
    }

    #[test]
    fn parse_rejects_parts_above_99() {
        for input in [
            "0.0.100",
            "100.0.0",
            "0.256.0",
            "0.0.99999999999999999999999",
        ] {
            assert!(
                matches!(
                    Version::parse(input),
                    Err(VersionError::PartOutOfRange { .. })
                ),
                "{input}"
            );
        }
        assert!(Version::new(0, 100, 0).is_err());
    }

    #[test]
    fn parse_rejects_malformed() {
        for input in [
            "v0.0.7",
            "0.7",
            "0.0.7.1",
            "0.0.",
            "a.b.c",
            "0.-1.0",
            "",
            "0.0.7-rc1",
        ] {
            assert!(
                matches!(Version::parse(input), Err(VersionError::Malformed { .. })),
                "{input}"
            );
        }
        let message = Version::parse("v1.2.3").unwrap_err().to_string();
        assert!(message.contains("no leading `v`"), "{message}");
    }

    // ---- set-version on fixture text ----

    const MANIFEST: &str = r#"[workspace]
resolver = "3"
members = [
    "crates/alpha", "crates/beta",
    "xtask",
]

[workspace.package]
version = "0.0.0"                # never bumped in the repository
edition = "2024"

[workspace.dependencies]
# ---- internal ----
alpha = { path = "crates/alpha",   version = "0.0.0" }
beta  = { path = "./crates/beta",  version = "0.0.0" }   # keep this comment

# ---- external ----
serde = { version = "1.0", features = ["derive"] }
local-tool = { path = "tools/local", version = "0.0.0" }

[workspace.dependencies.gamma-dep]
version = "0.0.0"
"#;

    const LOCKFILE: &str = r#"# This file is automatically @generated by Cargo.
# It is not intended for manual editing.
version = 4

[[package]]
name = "alpha"
version = "0.0.0"
dependencies = [
 "serde",
]

[[package]]
name = "beta"
version = "0.0.0"

[[package]]
name = "serde"
version = "0.0.0"
source = "registry+https://github.com/rust-lang/crates.io-index"
checksum = "0000000000000000000000000000000000000000000000000000000000000000"

[[package]]
name = "xtask"
version = "0.0.0"
"#;

    #[test]
    fn set_version_rewrites_exactly_the_expected_occurrences() {
        let stamped = set_version(MANIFEST, LOCKFILE, v(0, 0, 7)).unwrap();
        assert_eq!(stamped.from, "0.0.0");
        assert_eq!(stamped.internal_entries, 2);
        assert_eq!(stamped.lock_entries, 3);
        assert_eq!(stamped.rewritten(), 6);

        let expected_manifest = MANIFEST
            .replace(
                "version = \"0.0.0\"                # never",
                "version = \"0.0.7\"                # never",
            )
            .replace(
                "\"crates/alpha\",   version = \"0.0.0\"",
                "\"crates/alpha\",   version = \"0.0.7\"",
            )
            .replace(
                "\"./crates/beta\",  version = \"0.0.0\"",
                "\"./crates/beta\",  version = \"0.0.7\"",
            );
        assert_eq!(stamped.manifest, expected_manifest);

        // Registry entry untouched; the three members rewritten.
        let expected_lock = LOCKFILE
            .replace(
                "name = \"alpha\"\nversion = \"0.0.0\"",
                "name = \"alpha\"\nversion = \"0.0.7\"",
            )
            .replace(
                "name = \"beta\"\nversion = \"0.0.0\"",
                "name = \"beta\"\nversion = \"0.0.7\"",
            )
            .replace(
                "name = \"xtask\"\nversion = \"0.0.0\"",
                "name = \"xtask\"\nversion = \"0.0.7\"",
            );
        assert_eq!(stamped.lockfile, expected_lock);
        assert!(
            stamped
                .lockfile
                .contains("name = \"serde\"\nversion = \"0.0.0\"\nsource = \"registry+")
        );
    }

    #[test]
    fn non_internal_path_dependencies_are_untouched() {
        let stamped = set_version(MANIFEST, LOCKFILE, v(1, 2, 3)).unwrap();
        assert!(
            stamped
                .manifest
                .contains("local-tool = { path = \"tools/local\", version = \"0.0.0\" }")
        );
        assert!(
            stamped
                .manifest
                .contains("[workspace.dependencies.gamma-dep]\nversion = \"0.0.0\"")
        );
    }

    #[test]
    fn stamping_twice_moves_from_the_current_version() {
        let first = set_version(MANIFEST, LOCKFILE, v(0, 0, 7)).unwrap();
        let second = set_version(&first.manifest, &first.lockfile, v(0, 10, 12)).unwrap();
        assert_eq!(second.from, "0.0.7");
        assert_eq!(second.rewritten(), 6);
        assert!(!second.manifest.contains("0.0.7"));
        assert!(second.manifest.contains("version = \"0.10.12\""));
    }

    #[test]
    fn internal_entry_with_another_version_is_a_count_mismatch() {
        let manifest = MANIFEST.replace(
            "\"./crates/beta\",  version = \"0.0.0\"",
            "\"./crates/beta\",  version = \"0.0.1\"",
        );
        let err = set_version(&manifest, LOCKFILE, v(0, 0, 7)).unwrap_err();
        assert_eq!(
            err,
            SetVersionError::CountMismatch {
                from: "0.0.0".to_string(),
                internal_expected: 2,
                internal_rewritten: 1,
                members: 3,
                lock_rewritten: 3,
            }
        );
        assert!(err.to_string().contains("nothing written"));
    }

    #[test]
    fn missing_member_lock_entry_is_a_count_mismatch() {
        let lockfile = LOCKFILE.replace("[[package]]\nname = \"xtask\"\nversion = \"0.0.0\"\n", "");
        let err = set_version(MANIFEST, &lockfile, v(0, 0, 7)).unwrap_err();
        assert!(matches!(
            err,
            SetVersionError::CountMismatch {
                members: 3,
                lock_rewritten: 2,
                ..
            }
        ));
    }

    #[test]
    fn internal_entry_without_version_is_a_count_mismatch() {
        let manifest = MANIFEST.replace(
            "alpha = { path = \"crates/alpha\",   version = \"0.0.0\" }",
            "alpha = { path = \"crates/alpha\" }",
        );
        assert!(matches!(
            set_version(&manifest, LOCKFILE, v(0, 0, 7)),
            Err(SetVersionError::CountMismatch {
                internal_expected: 2,
                internal_rewritten: 1,
                ..
            })
        ));
    }

    #[test]
    fn malformed_inputs_are_reported() {
        assert!(matches!(
            set_version("[workspace", LOCKFILE, v(0, 0, 1)),
            Err(SetVersionError::Parse {
                file: "Cargo.toml",
                ..
            })
        ));
        assert!(matches!(
            set_version(MANIFEST, "[[package]", v(0, 0, 1)),
            Err(SetVersionError::Parse {
                file: "Cargo.lock",
                ..
            })
        ));
        assert!(matches!(
            set_version("[package]\nname = \"x\"\n", LOCKFILE, v(0, 0, 1)),
            Err(SetVersionError::Missing {
                key: "workspace",
                ..
            })
        ));
        assert!(matches!(
            set_version("[workspace]\nmembers = []\n", LOCKFILE, v(0, 0, 1)),
            Err(SetVersionError::Missing {
                key: "workspace.package.version",
                ..
            })
        ));
        assert!(matches!(
            set_version(
                "[workspace.package]\nversion = \"0.0.0\"\n",
                LOCKFILE,
                v(0, 0, 1)
            ),
            Err(SetVersionError::Missing {
                key: "workspace.members",
                ..
            })
        ));
        assert!(matches!(
            set_version(
                "[workspace]\nmembers = []\n[workspace.package]\nversion = \"0.0.0\"\n",
                "version = 4\n",
                v(0, 0, 1)
            ),
            Err(SetVersionError::Missing {
                file: "Cargo.lock",
                ..
            })
        ));
    }

    /// `[workspace.package] version` of a root manifest.
    fn workspace_version(manifest: &str) -> String {
        let table: toml::Table = toml::from_str(manifest).unwrap();
        table["workspace"]["package"]["version"]
            .as_str()
            .unwrap()
            .to_string()
    }

    /// Runs on whatever version the checkout holds: `0.0.0` in the repository, the stamped release
    /// version in the release workflow's `gates` job (which stamps first and then runs this tier).
    /// That the repository itself holds `0.0.0` is checked by ci.yml's lint job, not here.
    #[test]
    fn real_workspace_files_rewrite_cleanly() {
        let root = workspace_root().unwrap();
        let manifest = fs::read_to_string(root.join("Cargo.toml")).unwrap();
        let lockfile = fs::read_to_string(root.join("Cargo.lock")).unwrap();
        let current = workspace_version(&manifest);
        let other = if current == "0.0.7" {
            v(0, 0, 8)
        } else {
            v(0, 0, 7)
        };
        let stamped = set_version(&manifest, &lockfile, other).unwrap();
        assert_eq!(stamped.from, current);
        assert!(stamped.internal_entries > 0);
        assert!(stamped.lock_entries > 0);
        // Each occurrence sits on its own line, and nothing else changes.
        let changed = |a: &str, b: &str| {
            assert_eq!(a.lines().count(), b.lines().count());
            a.lines().zip(b.lines()).filter(|(x, y)| x != y).count()
        };
        assert_eq!(
            changed(&manifest, &stamped.manifest),
            1 + stamped.internal_entries
        );
        assert_eq!(changed(&lockfile, &stamped.lockfile), stamped.lock_entries);
        // A no-op stamp reproduces both files byte for byte.
        let same = set_version(&manifest, &lockfile, Version::parse(&current).unwrap()).unwrap();
        assert_eq!(same.manifest, manifest);
        assert_eq!(same.lockfile, lockfile);
    }

    #[test]
    fn dry_run_reads_but_never_writes() {
        let root = workspace_root().unwrap();
        let before = fs::read_to_string(root.join("Cargo.toml")).unwrap();
        let stamped = stamp_checkout(&root, v(0, 0, 7), false).unwrap();
        assert_eq!(stamped.to, v(0, 0, 7));
        assert_eq!(fs::read_to_string(root.join("Cargo.toml")).unwrap(), before);
    }

    #[test]
    fn unit_test_builds_never_write_the_real_checkout() {
        const { assert!(!WRITES_REAL_CHECKOUT) };
        let set = SetVersionArgs {
            version: "0.0.7".to_string(),
        };
        assert!(run(VersionTask::Set(set)).is_ok());
        let bad = SetVersionArgs {
            version: "0.0.100".to_string(),
        };
        assert!(run(VersionTask::Set(bad)).is_err());
    }

    mod slow {
        //! Slow tier: builds `daromadar-cli` in a temporary copy of the workspace (spec 00 §Tests,
        //! spec 11 §3.1 exit: after `set-version 0.0.7`, `daromadar --version` prints 0.0.7).

        use std::process::Command;

        use walkdir::WalkDir;

        use super::super::*;

        /// Top-level entries a build of the workspace needs; `target/`, `.git/` and docs stay behind.
        const COPIED: &[&str] = &[
            "Cargo.toml",
            "Cargo.lock",
            "rust-toolchain.toml",
            ".cargo",
            "crates",
            "xtask",
        ];

        fn copy_workspace(from: &Path, to: &Path) {
            for entry in COPIED {
                let source = from.join(entry);
                if source.is_file() {
                    fs::copy(&source, to.join(entry)).unwrap();
                    continue;
                }
                let walker = WalkDir::new(&source)
                    .into_iter()
                    .filter_entry(|e| e.file_name() != "target");
                for item in walker {
                    let item = item.unwrap();
                    let rel = item.path().strip_prefix(from).unwrap();
                    let dest = to.join(rel);
                    if item.file_type().is_dir() {
                        fs::create_dir_all(&dest).unwrap();
                    } else if item.file_type().is_file() {
                        fs::copy(item.path(), &dest).unwrap();
                    }
                }
            }
        }

        #[test]
        fn set_version_0_0_7_in_a_temp_copy_makes_daromadar_report_0_0_7() {
            let root = workspace_root().unwrap();
            let tmp =
                std::env::temp_dir().join(format!("xtask-set-version-{}", std::process::id()));
            let _ = fs::remove_dir_all(&tmp);
            fs::create_dir_all(&tmp).unwrap();
            copy_workspace(&root, &tmp);
            let real_before = fs::read_to_string(root.join("Cargo.toml")).unwrap();

            let stamped = stamp_checkout(&tmp, Version::parse("0.0.7").unwrap(), true).unwrap();
            assert_eq!(stamped.from, super::workspace_version(&real_before));

            let target = tmp.join("target");
            let status = Command::new(cargo_program())
                .args(["build", "--locked", "--offline", "-p", "daromadar-cli"])
                .current_dir(&tmp)
                .env("CARGO_TARGET_DIR", &target)
                .status()
                .unwrap();
            assert!(status.success(), "cargo build -p daromadar-cli failed");

            let out = Command::new(target.join("debug").join("daromadar"))
                .arg("--version")
                .output()
                .unwrap();
            assert!(out.status.success());
            assert_eq!(
                String::from_utf8(out.stdout).unwrap().trim(),
                "daromadar 0.0.7"
            );

            // The real checkout is untouched.
            let real = fs::read_to_string(root.join("Cargo.toml")).unwrap();
            assert_eq!(real, real_before);
            let _ = fs::remove_dir_all(&tmp);
        }

        /// A checkout whose `Cargo.lock` no longer matches the manifests passes the occurrence count
        /// but must fail the post-write `cargo metadata --locked` check. Here a member gains a
        /// dependency its lock entry does not list (`--no-deps` would not notice).
        #[test]
        fn stamp_checkout_fails_when_the_lockfile_no_longer_matches() {
            let root = workspace_root().unwrap();
            let tmp = std::env::temp_dir()
                .join(format!("xtask-set-version-stale-{}", std::process::id()));
            let _ = fs::remove_dir_all(&tmp);
            fs::create_dir_all(&tmp).unwrap();
            copy_workspace(&root, &tmp);
            let member = tmp.join("crates/daromadar-types/Cargo.toml");
            let mut text = fs::read_to_string(&member).unwrap();
            text.push_str("\n[dependencies.regex]\nworkspace = true\n");
            fs::write(&member, text).unwrap();

            let err = stamp_checkout(&tmp, Version::parse("0.0.7").unwrap(), true)
                .expect_err("a stale lockfile must be rejected");
            assert!(
                err.to_string().contains("cargo metadata --locked"),
                "{err:#}"
            );
            let _ = fs::remove_dir_all(&tmp);
        }
    }
}
