//! `cargo xtask next-version`, `cargo xtask tag-version <tag>` and `cargo xtask set-version
//! [--check] <x.y.z>`: release versioning (spec 00 §4.1, spec 11 §8.2 steps 1–3, owner decisions D10
//! and D11).
//!
//! The repository always holds version `0.0.0`. Nothing bumps it in a commit; the release workflow
//! computes the next version from the existing tags and stamps it into its own checkout only:
//!
//! - `next-version` reads `git tag --list`, keeps the tags matching [`TAG_PATTERN`]
//!   (`^v(0|[1-9][0-9]?)\.(0|[1-9][0-9]?)\.(0|[1-9][0-9]?)$`: each part 0–99 without a leading zero),
//!   drops `v0.0.0` (the unreleased repository version is never a release) and every tag that does not
//!   read back as itself, takes the highest by numeric order and prints the next tag on standard
//!   output. No tag gives `v0.0.1`. The last part goes up by one; a part above 99 becomes 0 and carries
//!   into the part before it (`v0.0.99 → v0.1.0`, `v0.99.99 → v1.0.0`); a carry out of the first part
//!   fails with [`VersionError::SequenceExhausted`] (`v99.99.99`), exit 1. Because a padded tag such
//!   as `v0.00.01` is not a version tag, every version tag is canonical: the version the workflow
//!   derives from it (`${tag#v}`) is exactly the text `set-version` stamps and `--version` prints.
//! - `tag-version <tag>` prints the version of a release tag (`v0.1.9 → 0.1.9`) and nothing else; any
//!   other tag fails with exit 1 and nothing on standard output, so the workflow can use it as the
//!   one reading of a tag.
//! - `set-version <x.y.z>` (no leading `v`, each part 0–99 without a leading zero, never `0.0.0`)
//!   rewrites, from the current workspace version to the new one, the `[workspace.package] version`,
//!   the `version` of every internal `[workspace.dependencies]` entry (each entry whose `path` is under
//!   `crates/`), the `version` of every workspace-member `[[package]]` entry of `Cargo.lock` (the
//!   entries without `source`), and every `"<member> <old>"` entry of a `Cargo.lock` `dependencies`
//!   list (cargo writes the version there when two packages share a name), so later `--locked`
//!   commands pass offline. It edits with `toml_edit`, which keeps every comment, alignment and blank
//!   line of both files. It fails without writing anything when the number of rewritten occurrences
//!   differs from the expected `1 + internal entries + members`, and fails after writing when
//!   [`POST_STAMP_CHECK`] (`cargo metadata --locked --offline --no-deps`, spec 00 §4.1) fails or
//!   reports a workspace member whose version is not the stamped one (a member with a literal
//!   `version = "0.0.0"` instead of `version.workspace = true`). That command needs no network and no
//!   crate cache, so it runs on a fresh release runner.
//! - `set-version --check <x.y.z>` does the same in a temporary copy of the workspace (manifests,
//!   sources, `Cargo.lock`, `rust-toolchain.toml`, `.cargo/`; never `target/`), then also runs a full
//!   `cargo metadata --locked --offline` there, which compares the rewritten `Cargo.lock` with every
//!   manifest (it needs the crates in the local cache, `cargo fetch --locked`). The real checkout keeps
//!   `0.0.0`; nothing is built.
//!
//! Only the release workflow runs `set-version` without `--check`, in a throwaway checkout; nothing is
//! pushed back.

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

/// The release tags `next-version` considers; every other tag is ignored (spec 00 §4.1). Each part is
/// 0–99 without a leading zero, so a tag and its version are one-to-one. The release workflow's
/// `VERSION_TAG_RE` (`grep -E`) must be this exact text; a unit test compares them.
pub const TAG_PATTERN: &str = r"^v(0|[1-9][0-9]?)\.(0|[1-9][0-9]?)\.(0|[1-9][0-9]?)$";

/// The command `set-version` runs after writing (spec 00 §4.1): it loads every manifest against the
/// rewritten `Cargo.lock` without a network or a crate cache, and its `--no-deps` output lists every
/// workspace member with the version cargo read for it.
pub const POST_STAMP_CHECK: &[&str] = &[
    "metadata",
    "--locked",
    "--offline",
    "--no-deps",
    "--format-version",
    "1",
];

/// The extra command `set-version --check` runs in its temporary copy: a full resolve, so `--locked`
/// compares the rewritten `Cargo.lock` with every manifest (needs the crates in the local cache).
pub const FULL_LOCK_CHECK: &[&str] =
    &["metadata", "--locked", "--offline", "--format-version", "1"];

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
    /// Stamp a temporary copy of the workspace instead of this checkout, then check the copy's
    /// lockfile with a full `cargo metadata --locked --offline`; the checkout is never written.
    #[arg(long)]
    pub check: bool,
    /// The version to stamp, without a leading `v` (for example `0.0.7`); each part 0–99 without a
    /// leading zero, and never `0.0.0`.
    #[arg(value_name = "X.Y.Z")]
    pub version: String,
}

/// Arguments of `cargo xtask tag-version`.
#[derive(Debug, Clone, Args)]
pub struct TagVersionArgs {
    /// A release tag such as `v0.1.9`.
    #[arg(value_name = "TAG")]
    pub tag: String,
}

/// What [`run`] does.
#[derive(Debug, Clone)]
pub enum VersionTask {
    /// `cargo xtask next-version`.
    Next(NextVersionArgs),
    /// `cargo xtask tag-version <tag>`.
    Tag(TagVersionArgs),
    /// `cargo xtask set-version [--check] <x.y.z>`.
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
    /// `0.0.0`, the version the repository always holds; never a release (spec 00 §4.1).
    pub const ZERO: Self = Self {
        major: 0,
        minor: 0,
        patch: 0,
    };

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

    /// Parses `x.y.z` (no leading `v`): exactly three parts of ASCII digits, each at most 99 and
    /// without a leading zero (`0` itself is fine, `00` and `07` are not), so the text is exactly
    /// what [`Display`](fmt::Display) prints.
    ///
    /// # Errors
    ///
    /// [`VersionError::Malformed`] for any other shape (a leading zero included),
    /// [`VersionError::PartOutOfRange`] for a part above 99.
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
            if text.len() > 1 && text.starts_with('0') {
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

    /// Reads a release tag. Returns `None` for any tag that does not match [`TAG_PATTERN`], for
    /// `v0.0.0`, and for any tag that does not read back as itself (so the result never depends on
    /// the pattern alone).
    pub fn from_tag(tag: &str) -> Option<Self> {
        if !TAG_RE.is_match(tag) {
            return None;
        }
        let version = Self::parse(tag.strip_prefix('v')?).ok()?;
        (version != Self::ZERO && version.tag() == tag).then_some(version)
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
                "`{input}` is not a version of the form x.y.z (digits only, no leading zero, no \
                 leading `v`)"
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
    /// Number of `"<member> <from>"` strings rewritten inside `Cargo.lock` `dependencies` lists
    /// (cargo writes a version there only when two packages share a name).
    pub lock_dependency_entries: usize,
}

impl Stamped {
    /// Occurrences checked by the count rule: the workspace version, the internal entries and the
    /// member lock entries (the dependency-list strings are extra and not counted).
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
/// `to`. In the `dependencies` list of every `Cargo.lock` package, an entry `"<name> <from>"` without
/// a source suffix, whose `<name>` is one of the rewritten members, becomes `"<name> <to>"`; that is
/// how cargo names a member that shares its name with a registry crate (`"semver 0.0.0"` next to
/// `"semver 1.0.28"`). Registry and git entries of `Cargo.lock`, and every dependency string with a
/// `(registry+…)`/`(git+…)` suffix or another version, are never touched. Formatting (comments,
/// alignment, blank lines) is preserved.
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
    let mut members_rewritten: Vec<String> = Vec::new();
    for package in packages.iter_mut() {
        if package.contains_key("source") {
            continue;
        }
        if let Some(version) = package.get_mut("version")
            && version.as_str() == Some(from.as_str())
        {
            replace_string(version, &new);
            lock_rewritten += 1;
            if let Some(name) = package.get("name").and_then(Item::as_str) {
                members_rewritten.push(name.to_owned());
            }
        }
    }

    let mut lock_dependency_rewritten = 0;
    for package in packages.iter_mut() {
        let Some(deps) = package.get_mut("dependencies").and_then(Item::as_array_mut) else {
            continue;
        };
        for dep in deps.iter_mut() {
            let Some(text) = dep.as_str() else {
                continue;
            };
            // `"<name> <version>"` only: a third part is a source suffix and names another package.
            let mut parts = text.split(' ');
            let (Some(name), Some(version), None) = (parts.next(), parts.next(), parts.next())
            else {
                continue;
            };
            if version == from && members_rewritten.iter().any(|m| m == name) {
                let decor = dep.decor().clone();
                *dep = Value::from(format!("{name} {new}"));
                *dep.decor_mut() = decor;
                lock_dependency_rewritten += 1;
            }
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
        lock_dependency_entries: lock_dependency_rewritten,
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
/// `write = true` it writes both files and then runs [`POST_STAMP_CHECK`] in `root`: it must succeed,
/// and every workspace member it lists must report version `to`.
///
/// # Errors
///
/// Fails when a file cannot be read or written, when [`set_version`] refuses, when the post-stamp
/// `cargo metadata` fails (its standard error is part of the message), or when a member keeps
/// another version (each such member is named).
pub fn stamp_checkout(root: &Path, to: Version, write: bool) -> anyhow::Result<Stamped> {
    stamp_checkout_with_env(root, to, write, &[])
}

/// [`stamp_checkout`] with extra environment variables for the post-stamp `cargo metadata` (tests
/// use it to run that command with an empty `CARGO_HOME` and an unreachable proxy).
fn stamp_checkout_with_env(
    root: &Path,
    to: Version,
    write: bool,
    env: &[(&str, &Path)],
) -> anyhow::Result<Stamped> {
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
    let out = Command::new(cargo_program())
        .args(POST_STAMP_CHECK)
        .envs(env.iter().copied())
        .current_dir(root)
        .stdin(Stdio::null())
        .output()
        .context("running `cargo metadata`")?;
    if !out.status.success() {
        bail!(
            "`cargo {}` failed after stamping {to} in {} ({}): {}",
            POST_STAMP_CHECK.join(" "),
            root.display(),
            out.status,
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    let stdout =
        String::from_utf8(out.stdout).context("`cargo metadata` printed non-UTF-8 output")?;
    let off = members_off_version(&stdout, to)?;
    if !off.is_empty() {
        bail!(
            "after stamping {to}, these workspace members still report another version: {}. Each \
             member must take `version.workspace = true` (spec 00 §4.1), not a literal version",
            off.join(", ")
        );
    }
    Ok(stamped)
}

/// The workspace members of a `cargo metadata --no-deps --format-version 1` document whose version
/// is not `to`, as `name (version)`, sorted.
///
/// # Errors
///
/// When the document is not JSON or lacks `packages` / `workspace_members`.
pub fn members_off_version(metadata_json: &str, to: Version) -> anyhow::Result<Vec<String>> {
    let doc: serde_json::Value =
        serde_json::from_str(metadata_json).context("`cargo metadata` printed invalid JSON")?;
    let members: Vec<&str> = doc
        .get("workspace_members")
        .and_then(serde_json::Value::as_array)
        .context("`cargo metadata` output has no `workspace_members`")?
        .iter()
        .filter_map(serde_json::Value::as_str)
        .collect();
    let packages = doc
        .get("packages")
        .and_then(serde_json::Value::as_array)
        .context("`cargo metadata` output has no `packages`")?;
    let want = to.to_string();
    let mut off: Vec<String> = packages
        .iter()
        .filter(|p| {
            p.get("id")
                .and_then(serde_json::Value::as_str)
                .is_some_and(|id| members.contains(&id))
        })
        .filter_map(|p| {
            let name = p.get("name").and_then(serde_json::Value::as_str)?;
            let version = p.get("version").and_then(serde_json::Value::as_str)?;
            (version != want).then(|| format!("{name} ({version})"))
        })
        .collect();
    off.sort();
    Ok(off)
}

/// Top-level entries of the workspace a stamp check copies; `target/`, `.git/` and docs stay behind.
const COPIED: &[&str] = &[
    "Cargo.toml",
    "Cargo.lock",
    "rust-toolchain.toml",
    ".cargo",
    "crates",
    "xtask",
];

/// Copies the parts of the workspace at `from` that cargo reads into the empty directory `to`.
/// `target/` directories are skipped at any depth; a missing optional entry (`.cargo`) is skipped.
///
/// # Errors
///
/// When a file cannot be read or written.
pub fn copy_workspace(from: &Path, to: &Path) -> anyhow::Result<()> {
    for entry in COPIED {
        let source = from.join(entry);
        if source.is_file() {
            fs::copy(&source, to.join(entry))
                .with_context(|| format!("copying {}", source.display()))?;
            continue;
        }
        if source.is_dir() {
            copy_tree(&source, &to.join(entry))?;
        }
    }
    Ok(())
}

/// Copies the directory tree `from` into `to` (created as needed), skipping `target/` directories.
///
/// # Errors
///
/// When a file cannot be read or written.
pub fn copy_tree(from: &Path, to: &Path) -> anyhow::Result<()> {
    let walker = walkdir::WalkDir::new(from)
        .into_iter()
        .filter_entry(|e| e.file_name() != "target");
    for item in walker {
        let item = item.with_context(|| format!("walking {}", from.display()))?;
        let rel = item
            .path()
            .strip_prefix(from)
            .context("walked outside the tree")?;
        let dest = to.join(rel);
        if item.file_type().is_dir() {
            fs::create_dir_all(&dest).with_context(|| format!("creating {}", dest.display()))?;
        } else if item.file_type().is_file() {
            fs::copy(item.path(), &dest)
                .with_context(|| format!("copying {}", item.path().display()))?;
        }
    }
    Ok(())
}

/// `set-version --check`: stamps `to` into a temporary copy of the workspace at `root` (with the
/// post-stamp check), then runs [`FULL_LOCK_CHECK`] in the copy. The copy is removed afterwards;
/// `root` is only read.
///
/// # Errors
///
/// As [`stamp_checkout`], or when the full lock check fails in the copy.
pub fn stamp_check_in_copy(root: &Path, to: Version) -> anyhow::Result<Stamped> {
    let tmp = std::env::temp_dir().join(format!("xtask-stamp-check-{}", std::process::id()));
    let _ = fs::remove_dir_all(&tmp);
    fs::create_dir_all(&tmp).with_context(|| format!("creating {}", tmp.display()))?;
    let result = copy_workspace(root, &tmp).and_then(|()| {
        let stamped = stamp_checkout(&tmp, to, true)?;
        full_lock_check(&tmp)?;
        Ok(stamped)
    });
    let _ = fs::remove_dir_all(&tmp);
    result
}

/// Runs [`FULL_LOCK_CHECK`] in `dir`.
///
/// # Errors
///
/// When the command fails, with its standard error.
pub fn full_lock_check(dir: &Path) -> anyhow::Result<()> {
    let out = Command::new(cargo_program())
        .args(FULL_LOCK_CHECK)
        .current_dir(dir)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .output()
        .context("running `cargo metadata`")?;
    if out.status.success() {
        Ok(())
    } else {
        bail!(
            "`cargo {}` failed in {} ({}): {}. Run `cargo fetch --locked` first if the crate cache \
             is cold",
            FULL_LOCK_CHECK.join(" "),
            dir.display(),
            out.status,
            String::from_utf8_lossy(&out.stderr).trim()
        )
    }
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

/// Reads a release tag for `tag-version`: the canonical `x.y.z`.
///
/// # Errors
///
/// A value-free message when `tag` is not a release tag (the tag itself is not repeated).
pub fn tag_version(tag: &str) -> anyhow::Result<Version> {
    Version::from_tag(tag).with_context(|| {
        format!(
            "not a release tag: release tags match {TAG_PATTERN} (each part 0-99 without a leading \
             zero), and the unreleased repository version is never one"
        )
    })
}

/// The version `set-version` accepts: [`Version::parse`], and never [`Version::ZERO`].
///
/// # Errors
///
/// A malformed version, or `0.0.0`.
pub fn release_version(text: &str) -> anyhow::Result<Version> {
    let version = Version::parse(text)?;
    if version == Version::ZERO {
        bail!("0.0.0 is the unreleased repository version, never a release (spec 00 §4.1)");
    }
    Ok(version)
}

/// Computes, reads or stamps a release version.
///
/// `next-version` prints the tag (for example `v0.0.1`) and `tag-version` the version (for example
/// `0.0.1`) on standard output and nothing else, so the release workflow can capture them.
///
/// # Errors
///
/// Fails when the version sequence is exhausted, a tag or version is malformed, the rewrite count
/// does not match, or `git` / `cargo metadata` fails.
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
        VersionTask::Tag(args) => {
            let version = tag_version(&args.tag)?;
            output::line(&version.to_string());
            Ok(())
        }
        VersionTask::Set(args) => {
            let to = release_version(&args.version)?;
            let (stamped, verb) = if args.check {
                (
                    stamp_check_in_copy(&root, to)?,
                    "checked in a temporary copy (this checkout untouched):",
                )
            } else if WRITES_REAL_CHECKOUT {
                (stamp_checkout(&root, to, true)?, "stamped")
            } else {
                (
                    stamp_checkout(&root, to, false)?,
                    "dry run (unit-test build, nothing written):",
                )
            };
            output::notice(&format!(
                "set-version: {verb} {} -> {} in {} occurrences (workspace version, {} internal \
                 dependencies, {} Cargo.lock members) and {} Cargo.lock dependency entries",
                stamped.from,
                stamped.to,
                stamped.rewritten(),
                stamped.internal_entries,
                stamped.lock_entries,
                stamped.lock_dependency_entries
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
    fn leading_zero_tags_are_ignored() {
        for tag in [
            "v00.01.09",
            "v0.01.0",
            "v01.0.0",
            "v0.0.00",
            "v0.00.01",
            "v0.0.07",
        ] {
            assert_eq!(Version::from_tag(tag), None, "{tag}");
        }
        assert_eq!(
            next_version(&["v0.0.99", "v0.01.0"]).unwrap().tag(),
            "v0.1.0"
        );
    }

    #[test]
    fn v0_0_0_is_not_a_release_tag() {
        assert_eq!(Version::from_tag("v0.0.0"), None);
        assert_eq!(next_version(&["v0.0.0"]).unwrap().tag(), "v0.0.1");
    }

    /// Every value of each part (0..=99), combined with the edge values of the other two parts,
    /// reads back from its tag; only `v0.0.0` does not. (All 10^6 versions would exceed the
    /// fast-tier budget; the parts are independent, so this covers every part value.)
    #[test]
    fn every_version_round_trips_through_its_tag() {
        const EDGES: [u8; 6] = [0, 1, 9, 10, 90, 99];
        let mut versions = Vec::new();
        for value in 0..=MAX_PART {
            for a in EDGES {
                for b in EDGES {
                    versions.extend([v(value, a, b), v(a, value, b), v(a, b, value)]);
                }
            }
        }
        for version in versions {
            let back = Version::from_tag(&version.tag());
            if version == Version::ZERO {
                assert_eq!(back, None);
            } else {
                assert_eq!(back, Some(version), "{version}");
            }
        }
    }

    // ---- tag-version ----

    #[test]
    fn tag_version_prints_the_canonical_version() {
        for (tag, version) in [
            ("v0.0.7", "0.0.7"),
            ("v0.1.9", "0.1.9"),
            ("v10.0.99", "10.0.99"),
        ] {
            assert_eq!(tag_version(tag).unwrap().to_string(), version, "{tag}");
        }
    }

    #[test]
    fn tag_version_rejects_every_other_tag_without_echoing_it() {
        for tag in [
            "v0.00.01",
            "v00.01.09",
            "v0.0.100",
            "0.0.1",
            "v0.0.1-rc1",
            "v0.0.0",
            "release-SECRETISH",
        ] {
            let err = tag_version(tag).unwrap_err().to_string();
            assert!(err.contains("not a release tag"), "{tag}: {err}");
            assert!(!err.contains(tag), "{tag} echoed in: {err}");
        }
        let run_tag = |tag: &str| {
            run(VersionTask::Tag(TagVersionArgs {
                tag: tag.to_owned(),
            }))
        };
        assert!(run_tag("v0.0.7").is_ok());
        assert!(run_tag("v0.00.01").is_err());
    }

    #[test]
    fn release_version_rejects_0_0_0_and_padded_parts() {
        let err = release_version("0.0.0").unwrap_err().to_string();
        assert!(err.contains("never a release"), "{err}");
        assert!(release_version("0.00.01").is_err());
        assert_eq!(release_version("0.0.1").unwrap(), Version::FIRST);
    }

    #[test]
    fn the_release_workflow_uses_the_same_tag_pattern() {
        let root = workspace_root().unwrap();
        let workflow = fs::read_to_string(root.join(".github/workflows/release.yml")).unwrap();
        let line = workflow
            .lines()
            .map(str::trim)
            .find(|l| l.starts_with("VERSION_TAG_RE:"))
            .expect("release.yml sets VERSION_TAG_RE");
        let value = line
            .trim_start_matches("VERSION_TAG_RE:")
            .trim()
            .trim_matches('\'')
            .trim_matches('"');
        assert_eq!(
            value, TAG_PATTERN,
            "release.yml VERSION_TAG_RE differs from TAG_PATTERN"
        );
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
            "0.01.0",
            "00.0.1",
            "0.0.07",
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
    fn padded_versions_are_never_stamped() {
        // `0.00.01` would stamp as `0.0.1`, which the workflow (`${tag#v}`) would not match.
        assert!(Version::parse("0.00.01").is_err());
        let stamped = set_version(MANIFEST, LOCKFILE, Version::parse("0.0.1").unwrap()).unwrap();
        assert!(stamped.manifest.contains("version = \"0.0.1\""));
    }

    #[test]
    fn lock_dependency_strings_of_members_move_with_the_version() {
        let manifest = r#"[workspace]
members = ["crates/semver", "crates/app"]

[workspace.package]
version = "0.0.0"

[workspace.dependencies]
semver = { path = "crates/semver", version = "0.0.0" }
"#;
        let lockfile = r#"version = 4

[[package]]
name = "app"
version = "0.0.0"
dependencies = [
 "semver 0.0.0",
 "semver 1.0.28",
]

[[package]]
name = "semver"
version = "0.0.0"

[[package]]
name = "semver"
version = "1.0.28"
source = "registry+https://github.com/rust-lang/crates.io-index"
checksum = "1111111111111111111111111111111111111111111111111111111111111111"

[[package]]
name = "uses-registry"
version = "0.0.0"
source = "registry+https://github.com/rust-lang/crates.io-index"
dependencies = [
 "semver 0.0.0 (registry+https://github.com/rust-lang/crates.io-index)",
]
"#;
        let stamped = set_version(manifest, lockfile, v(0, 0, 1)).unwrap();
        assert_eq!(stamped.lock_entries, 2);
        assert_eq!(stamped.lock_dependency_entries, 1);
        assert!(
            stamped
                .lockfile
                .contains("\"semver 0.0.1\",\n \"semver 1.0.28\",")
        );
        assert!(!stamped.lockfile.contains("\"semver 0.0.0\","));
        // The registry row and a source-qualified dependency string are untouched.
        assert!(
            stamped
                .lockfile
                .contains("name = \"semver\"\nversion = \"1.0.28\"\nsource = \"registry+")
        );
        assert!(
            stamped.lockfile.contains(
                "\"semver 0.0.0 (registry+https://github.com/rust-lang/crates.io-index)\""
            )
        );
        assert!(
            stamped
                .lockfile
                .contains("name = \"uses-registry\"\nversion = \"0.0.0\"")
        );
    }

    #[test]
    fn post_stamp_check_is_the_spec_00_command() {
        assert_eq!(
            POST_STAMP_CHECK,
            [
                "metadata",
                "--locked",
                "--offline",
                "--no-deps",
                "--format-version",
                "1"
            ]
        );
    }

    #[test]
    fn members_with_another_version_are_named() {
        let doc = r#"{"workspace_members":["a 0.0.1","b 0.0.0"],"packages":[
            {"id":"a 0.0.1","name":"alpha","version":"0.0.1"},
            {"id":"b 0.0.0","name":"beta","version":"0.0.0"},
            {"id":"x","name":"not-a-member","version":"9.9.9"}]}"#;
        assert_eq!(
            members_off_version(doc, v(0, 0, 1)).unwrap(),
            ["beta (0.0.0)"]
        );
        assert!(members_off_version(doc, v(0, 0, 0)).unwrap() == ["alpha (0.0.1)"]);
        assert!(members_off_version("nope", v(0, 0, 1)).is_err());
        assert!(members_off_version("{}", v(0, 0, 1)).is_err());
        assert!(members_off_version(r#"{"workspace_members":[]}"#, v(0, 0, 1)).is_err());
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
        assert_eq!(
            changed(&lockfile, &stamped.lockfile),
            stamped.lock_entries + stamped.lock_dependency_entries
        );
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
        let set = |version: &str| {
            run(VersionTask::Set(SetVersionArgs {
                check: false,
                version: version.to_string(),
            }))
        };
        assert!(set("0.0.7").is_ok());
        assert!(set("0.0.100").is_err());
        assert!(set("0.0.0").is_err());
        assert!(set("0.00.01").is_err());
    }

    mod slow {
        //! Slow tier: stamps temporary copies of the workspace and runs cargo there (spec 00
        //! §Tests, spec 11 §3.1 exit: after `set-version 0.0.7`, `daromadar --version` prints 0.0.7).

        use std::process::Command;

        use super::super::*;

        /// A fresh temporary directory for one slow test.
        fn temp(name: &str) -> PathBuf {
            let tmp = std::env::temp_dir().join(format!("xtask-{name}-{}", std::process::id()));
            let _ = fs::remove_dir_all(&tmp);
            fs::create_dir_all(&tmp).unwrap();
            tmp
        }

        fn temp_copy(name: &str) -> PathBuf {
            let tmp = temp(name);
            copy_workspace(&workspace_root().unwrap(), &tmp).unwrap();
            tmp
        }

        #[test]
        fn set_version_0_0_7_in_a_temp_copy_makes_daromadar_report_0_0_7() {
            let root = workspace_root().unwrap();
            let tmp = temp_copy("set-version");
            let real_before = fs::read_to_string(root.join("Cargo.toml")).unwrap();

            let stamped = stamp_checkout(&tmp, Version::parse("0.0.7").unwrap(), true).unwrap();
            assert_eq!(stamped.from, super::workspace_version(&real_before));
            full_lock_check(&tmp).unwrap();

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

        /// Spec 00 §4.1's post-stamp check needs no network and no crate cache: it passes with an
        /// empty `CARGO_HOME` and every proxy pointing at a closed port (a fresh release runner).
        #[test]
        fn post_stamp_check_runs_without_network_or_cache() {
            let tmp = temp_copy("set-version-offline");
            let home = tmp.join("empty-cargo-home");
            fs::create_dir_all(&home).unwrap();
            let proxy = Path::new("http://127.0.0.1:9");
            let env = [
                ("CARGO_HOME", home.as_path()),
                ("https_proxy", proxy),
                ("http_proxy", proxy),
                ("HTTPS_PROXY", proxy),
                ("HTTP_PROXY", proxy),
            ];
            stamp_checkout_with_env(&tmp, Version::parse("0.0.7").unwrap(), true, &env).unwrap();
            let _ = fs::remove_dir_all(&tmp);
        }

        /// `set-version --check` (ci.yml's lint step) stamps and checks only its own temporary
        /// copy: the checkout it reads keeps `Cargo.toml` and `Cargo.lock` byte for byte. The
        /// checkout here is itself a temporary copy, so a regression cannot touch the repository.
        #[test]
        fn set_version_check_leaves_the_checkout_byte_identical() {
            let checkout = temp_copy("set-version-check-source");
            let read = |name: &str| fs::read(checkout.join(name)).unwrap();
            let (manifest, lockfile) = (read("Cargo.toml"), read("Cargo.lock"));

            let stamped = stamp_check_in_copy(&checkout, Version::parse("0.0.1").unwrap()).unwrap();
            assert_eq!(stamped.to, Version::parse("0.0.1").unwrap());
            assert!(stamped.rewritten() > 0);

            assert!(read("Cargo.toml") == manifest, "Cargo.toml changed");
            assert!(read("Cargo.lock") == lockfile, "Cargo.lock changed");
            let _ = fs::remove_dir_all(&checkout);
        }

        /// A member with a literal `version = "0.0.0"` passes the occurrence count (its lock row
        /// is rewritten) but must be named by the post-stamp member check.
        #[test]
        fn literal_member_version_is_named() {
            let tmp = temp_copy("set-version-literal");
            let member = tmp.join("crates/daromadar-types/Cargo.toml");
            let text = fs::read_to_string(&member).unwrap();
            assert!(text.contains("version.workspace = true"));
            fs::write(
                &member,
                text.replace("version.workspace = true", "version = \"0.0.0\""),
            )
            .unwrap();
            let err = stamp_checkout(&tmp, Version::parse("0.0.7").unwrap(), true)
                .expect_err("a literal member version must be rejected");
            let text = format!("{err:#}");
            assert!(
                text.contains("daromadar-types (0.0.0)") || text.contains("daromadar-types"),
                "{text}"
            );
            let _ = fs::remove_dir_all(&tmp);
        }

        /// A checkout whose `Cargo.lock` no longer matches the manifests passes the occurrence count
        /// and the `--no-deps` post-stamp check, but `set-version --check`'s full lock check
        /// rejects it. Here a member gains a dependency its lock entry does not list.
        #[test]
        fn full_lock_check_fails_when_the_lockfile_no_longer_matches() {
            let tmp = temp_copy("set-version-stale");
            let member = tmp.join("crates/daromadar-types/Cargo.toml");
            let mut text = fs::read_to_string(&member).unwrap();
            text.push_str("\n[dependencies.regex]\nworkspace = true\n");
            fs::write(&member, text).unwrap();
            stamp_checkout(&tmp, Version::parse("0.0.7").unwrap(), true).unwrap();
            let err = full_lock_check(&tmp).expect_err("a stale lockfile must be rejected");
            assert!(
                err.to_string().contains("cargo metadata --locked"),
                "{err:#}"
            );
            let _ = fs::remove_dir_all(&tmp);
        }

        /// A member that shares its name with a registry crate: after stamping, the lockfile still
        /// resolves offline (its `"semver 0.0.0"` dependency string moved with the version).
        #[test]
        fn a_member_named_like_a_registry_crate_resolves_after_stamping() {
            let tmp = temp("set-version-shared-name");
            let write = |rel: &str, text: &str| {
                let path = tmp.join(rel);
                fs::create_dir_all(path.parent().unwrap()).unwrap();
                fs::write(path, text).unwrap();
            };
            write(
                "Cargo.toml",
                "[workspace]\nresolver = \"3\"\nmembers = [\"crates/semver\", \"crates/app\"]\n\n\
                 [workspace.package]\nversion = \"0.0.0\"\nedition = \"2024\"\n\n\
                 [workspace.dependencies]\nsemver = { path = \"crates/semver\", version = \"0.0.0\" }\n",
            );
            write(
                "crates/semver/Cargo.toml",
                "[package]\nname = \"semver\"\nversion.workspace = true\nedition.workspace = true\n",
            );
            write("crates/semver/src/lib.rs", "");
            write(
                "crates/app/Cargo.toml",
                "[package]\nname = \"app\"\nversion.workspace = true\nedition.workspace = true\n\n\
                 [dependencies]\nsemver = { workspace = true }\n\
                 registry-semver = { package = \"semver\", version = \"=1.0.28\" }\n",
            );
            write("crates/app/src/lib.rs", "");
            let status = Command::new(cargo_program())
                .args(["generate-lockfile", "--offline"])
                .current_dir(&tmp)
                .status()
                .unwrap();
            assert!(
                status.success(),
                "generate-lockfile (semver 1.0.28 must be cached)"
            );
            let lock = fs::read_to_string(tmp.join("Cargo.lock")).unwrap();
            assert!(lock.contains("\"semver 0.0.0\""), "{lock}");

            let stamped = stamp_checkout(&tmp, Version::parse("0.0.1").unwrap(), true).unwrap();
            assert_eq!(stamped.lock_dependency_entries, 1);
            full_lock_check(&tmp).unwrap();
            let _ = fs::remove_dir_all(&tmp);
        }
    }
}
