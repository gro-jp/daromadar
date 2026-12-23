//! The crate-graph rules R1–R12 of spec 00 §3.1 and the constant tables they read.
//!
//! The tables transcribe spec 00 §2 (crate map, allowed workspace dependencies) and §3.1 (rule parameters).
//! Spec 00 is their only definition: a change here without the matching spec change is a bug.
//!
//! The rule functions are split by input:
//!
//! - [`declared`]: the declared graph and the manifests' `[features]` tables (R1, R4, R5, R6, R8 a–d manifest
//!   part, R12a declared part) and the crate-map check `MAP` (spec 11 §6.2);
//! - [`resolved`]: one resolved graph per target triple, confirmed by per-package resolution (R2, R3, R7, R8(d)
//!   resolved part, R9, R12a closure part);
//! - [`text`]: manifest and source text, `deny.toml` and `clippy.toml` (R10, R11, R12b, R12c).
//!
//! Every function takes the in-memory model of [`super::model`], so all of them are unit-tested on synthetic
//! fixtures (`xtask/testdata/dag/`) without running Cargo.

pub mod declared;
pub mod resolved;
pub mod text;

#[cfg(test)]
mod tests;

pub use declared::{check_crate_map, check_declared};
pub use resolved::check_resolved;
pub use text::{check_text, deny_content_problems};

/// The crate kinds of spec 00 §2; defined with the crate table in [`crate::crates`].
pub use crate::crates::Kind;

/// One allowed workspace dependency of a crate (`[dependencies]` and `[build-dependencies]`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Allowed {
    /// The dependency's package name.
    pub name: &'static str,
    /// `Some(f)`: the edge must be an `optional` normal edge that only the crate's own feature `f` enables.
    pub only_feature: Option<&'static str>,
    /// The edge must set `default-features = false`.
    pub no_default_features: bool,
}

/// A plain allowed dependency.
const fn dep(name: &'static str) -> Allowed {
    Allowed {
        name,
        only_feature: None,
        no_default_features: false,
    }
}

/// An optional dependency enabled only by the crate's feature `feature`.
const fn gated(name: &'static str, feature: &'static str) -> Allowed {
    Allowed {
        name,
        only_feature: Some(feature),
        no_default_features: false,
    }
}

/// A dependency that must turn default features off.
const fn no_defaults(name: &'static str) -> Allowed {
    Allowed {
        name,
        only_feature: None,
        no_default_features: true,
    }
}

/// The "allowed workspace deps" column of one spec 00 §2 row.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AllowedSet {
    /// Exactly these crates.
    Only(&'static [Allowed]),
    /// Every workspace member except these (and the crate itself): the composition root, row 31.
    AllMembersExcept(&'static [&'static str]),
}

/// One row of spec 00 §2's crate map.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CrateRow {
    /// Row number in spec 00 §2.
    pub row: u8,
    /// Package name.
    pub name: &'static str,
    /// Kind column.
    pub kind: Kind,
    /// Allowed workspace dependencies column (exhaustive for `[dependencies]` and `[build-dependencies]`).
    pub allowed: AllowedSet,
}

const ADAPTER_DEPS_OF_CLI: [Allowed; 14] = [
    dep("daromadar-daemon"),
    dep("daromadar-types"),
    dep("daromadar-console"),
    gated("daromadar-providers", "scripted-cli"),
    dep("zaamin-pg"),
    dep("zaamin-valkey"),
    dep("nuqta-pg"),
    dep("nuqta-redb"),
    dep("nuqta-qdrant"),
    dep("silsila-pg"),
    dep("silsila-redb"),
    dep("tijori-pg"),
    dep("tijori-redb"),
    dep("daromadar-store-pg"),
];

/// Spec 00 §2, rows 1–33: kind and allowed workspace dependencies of every crate.
pub const ALLOWED_DEPS: &[CrateRow] = &[
    CrateRow {
        row: 1,
        name: "zaamin-core",
        kind: Kind::Core,
        allowed: AllowedSet::Only(&[]),
    },
    CrateRow {
        row: 2,
        name: "zaamin-pg",
        kind: Kind::Adapter,
        allowed: AllowedSet::Only(&[dep("zaamin-core")]),
    },
    CrateRow {
        row: 3,
        name: "zaamin-valkey",
        kind: Kind::Adapter,
        allowed: AllowedSet::Only(&[dep("zaamin-core")]),
    },
    CrateRow {
        row: 4,
        name: "nuqta-core",
        kind: Kind::Core,
        allowed: AllowedSet::Only(&[]),
    },
    CrateRow {
        row: 5,
        name: "nuqta-hnsw",
        kind: Kind::CoreIsh,
        allowed: AllowedSet::Only(&[dep("nuqta-core")]),
    },
    CrateRow {
        row: 6,
        name: "nuqta-embed",
        kind: Kind::CoreIsh,
        allowed: AllowedSet::Only(&[dep("nuqta-core")]),
    },
    CrateRow {
        row: 7,
        name: "nuqta-pg",
        kind: Kind::Adapter,
        allowed: AllowedSet::Only(&[dep("nuqta-core")]),
    },
    CrateRow {
        row: 8,
        name: "nuqta-redb",
        kind: Kind::Adapter,
        allowed: AllowedSet::Only(&[dep("nuqta-core")]),
    },
    CrateRow {
        row: 9,
        name: "nuqta-qdrant",
        kind: Kind::Adapter,
        allowed: AllowedSet::Only(&[dep("nuqta-core")]),
    },
    CrateRow {
        row: 10,
        name: "silsila-core",
        kind: Kind::Core,
        allowed: AllowedSet::Only(&[]),
    },
    CrateRow {
        row: 11,
        name: "silsila-pg",
        kind: Kind::Adapter,
        allowed: AllowedSet::Only(&[dep("silsila-core")]),
    },
    CrateRow {
        row: 12,
        name: "silsila-redb",
        kind: Kind::Adapter,
        allowed: AllowedSet::Only(&[dep("silsila-core")]),
    },
    CrateRow {
        row: 13,
        name: "tijori-core",
        kind: Kind::Core,
        allowed: AllowedSet::Only(&[]),
    },
    CrateRow {
        row: 14,
        name: "tijori-pg",
        kind: Kind::Adapter,
        allowed: AllowedSet::Only(&[dep("tijori-core")]),
    },
    CrateRow {
        row: 15,
        name: "tijori-redb",
        kind: Kind::Adapter,
        allowed: AllowedSet::Only(&[dep("tijori-core")]),
    },
    CrateRow {
        row: 16,
        name: "tijori-cli",
        kind: Kind::Binary,
        allowed: AllowedSet::Only(&[dep("tijori-core"), dep("tijori-redb"), dep("tijori-pg")]),
    },
    CrateRow {
        row: 17,
        name: "daromadar-types",
        kind: Kind::Pure,
        allowed: AllowedSet::Only(&[]),
    },
    CrateRow {
        row: 18,
        name: "daromadar-audit",
        kind: Kind::Pure,
        allowed: AllowedSet::Only(&[dep("daromadar-types")]),
    },
    CrateRow {
        row: 19,
        name: "daromadar-otel",
        kind: Kind::Lib,
        allowed: AllowedSet::Only(&[dep("daromadar-types")]),
    },
    CrateRow {
        row: 20,
        name: "daromadar-policy",
        kind: Kind::Pure,
        allowed: AllowedSet::Only(&[dep("daromadar-types")]),
    },
    // nuqta-embed is allowed only through TEST_FEATURE_EDGES (normal) and DEV_EXCEPTIONS (dev).
    CrateRow {
        row: 21,
        name: "daromadar-memory",
        kind: Kind::Pure,
        allowed: AllowedSet::Only(&[
            dep("daromadar-types"),
            dep("daromadar-audit"),
            dep("silsila-core"),
            dep("nuqta-core"),
        ]),
    },
    CrateRow {
        row: 22,
        name: "daromadar-egress",
        kind: Kind::Lib,
        allowed: AllowedSet::Only(&[dep("daromadar-types"), dep("tijori-core")]),
    },
    CrateRow {
        row: 23,
        name: "daromadar-sandbox",
        kind: Kind::Lib,
        allowed: AllowedSet::Only(&[
            dep("daromadar-types"),
            dep("daromadar-egress"),
            dep("tijori-core"),
        ]),
    },
    CrateRow {
        row: 24,
        name: "daromadar-relay",
        kind: Kind::Binary,
        allowed: AllowedSet::Only(&[]),
    },
    CrateRow {
        row: 25,
        name: "daromadar-tools",
        kind: Kind::Lib,
        allowed: AllowedSet::Only(&[
            dep("daromadar-types"),
            dep("daromadar-memory"),
            dep("daromadar-egress"),
            dep("daromadar-sandbox"),
            dep("tijori-core"),
        ]),
    },
    CrateRow {
        row: 26,
        name: "daromadar-mcp",
        kind: Kind::Lib,
        allowed: AllowedSet::Only(&[dep("daromadar-types")]),
    },
    CrateRow {
        row: 27,
        name: "daromadar-providers",
        kind: Kind::Lib,
        allowed: AllowedSet::Only(&[dep("daromadar-types")]),
    },
    CrateRow {
        row: 28,
        name: "daromadar-runtime",
        kind: Kind::Lib,
        allowed: AllowedSet::Only(&[
            dep("daromadar-types"),
            dep("daromadar-audit"),
            dep("daromadar-otel"),
            dep("daromadar-policy"),
            dep("daromadar-memory"),
            dep("daromadar-tools"),
            dep("daromadar-providers"),
            dep("daromadar-egress"),
            dep("zaamin-core"),
        ]),
    },
    CrateRow {
        row: 29,
        name: "daromadar-store-pg",
        kind: Kind::Adapter,
        allowed: AllowedSet::Only(&[
            dep("daromadar-types"),
            dep("daromadar-runtime"),
            dep("daromadar-audit"),
            dep("daromadar-memory"),
            dep("daromadar-otel"),
            dep("daromadar-policy"),
            dep("daromadar-providers"),
        ]),
    },
    CrateRow {
        row: 30,
        name: "daromadar-console",
        kind: Kind::Lib,
        allowed: AllowedSet::Only(&[dep("daromadar-types")]),
    },
    CrateRow {
        row: 31,
        name: "daromadar-daemon",
        kind: Kind::Root,
        allowed: AllowedSet::AllMembersExcept(&[
            "daromadar-cli",
            "daromadar-relay",
            "tijori-cli",
            "xtask",
        ]),
    },
    CrateRow {
        row: 32,
        name: "daromadar-cli",
        kind: Kind::Binary,
        allowed: AllowedSet::Only(&ADAPTER_DEPS_OF_CLI),
    },
    CrateRow {
        row: 33,
        name: "xtask",
        kind: Kind::Binary,
        allowed: AllowedSet::Only(&[no_defaults("nuqta-embed")]),
    },
];

/// Dev edges allowed beyond the dev rule of spec 00 §2, each with `default-features = false`.
pub const DEV_EXCEPTIONS: &[(&str, &str)] = &[("daromadar-memory", "nuqta-embed")];

/// `(crate, dependency, feature)`: a normal edge allowed only as `optional`, with `default-features = false`,
/// and enabled by no `[features]` entry other than `feature` (a `TEST_FEATURES` member).
pub const TEST_FEATURE_EDGES: &[(&str, &str, &str)] =
    &[("daromadar-memory", "nuqta-embed", "test-util")];

/// The core, core-ish and pure crates (rows 1, 4, 5, 6, 10, 13, 17, 18, 20, 21): the crates R2 and R3 check.
pub const CORE_SET: &[&str] = &[
    "zaamin-core",
    "nuqta-core",
    "nuqta-hnsw",
    "nuqta-embed",
    "silsila-core",
    "tijori-core",
    "daromadar-types",
    "daromadar-audit",
    "daromadar-policy",
    "daromadar-memory",
];

/// The adapter crates R5 restricts.
pub const ADAPTERS: &[&str] = &[
    "zaamin-pg",
    "zaamin-valkey",
    "nuqta-pg",
    "nuqta-redb",
    "nuqta-qdrant",
    "silsila-pg",
    "silsila-redb",
    "tijori-pg",
    "tijori-redb",
    "daromadar-store-pg",
];

/// The crates that may declare any adapter as a normal dependency (R5); `tijori-cli` may in addition declare
/// the tijori adapters.
pub const ADAPTER_USERS: &[&str] = &["daromadar-daemon", "daromadar-cli"];

/// The family-local adapter user of R5.
pub const FAMILY_ADAPTER_USER: (&str, &str) = ("tijori-cli", "tijori");

/// I/O crates that must not be in the normal or dev closure of a [`CORE_SET`] crate (R2).
pub const IO_CRATES: &[&str] = &[
    "sqlx",
    "sqlx-core",
    "redis",
    "redb",
    "qdrant-client",
    "tonic",
    "bollard",
    "reqwest",
    "hyper",
    "axum",
    "rmcp",
];

/// `tokio` features a [`CORE_SET`] crate's normal closure must not enable (R3).
pub const TOKIO_IO_FEATURES: &[&str] = &["net", "process", "fs", "full"];

/// Build helpers that compile native code (R7).
pub const NATIVE_BUILD_CRATES: &[&str] = &["cc", "cmake", "bindgen", "pkg-config", "vcpkg"];

/// The only packages allowed a build edge to a [`NATIVE_BUILD_CRATES`] crate (R7, spec 00 §13): `ring` (C and
/// assembly, the rustls provider) and `psm` and `stacker` (cedar-policy-core's stack guard; psm assembles only).
pub const NATIVE_ALLOW: &[&str] = &["psm", "ring", "stacker"];

/// Test and dev features that stay off shipped builds (R8; the same list as spec 11 §7.4).
pub const TEST_FEATURES: &[&str] = &["test-util", "testkit", "mock", "dev-tools", "scripted-cli"];

/// `(crate, feature, crates allowed to enable it)` (R8(d)).
pub const RESTRICTED_FEATURES: &[(&str, &str, &[&str])] =
    &[("tijori-core", "reveal", &["tijori-cli"])];

/// The only crates that may declare `daromadar-tools`, any edge kind (R12a).
pub const TOOLS_DECLARERS: &[&str] = &["daromadar-runtime", "daromadar-daemon"];

/// Crates whose resolved normal closure must not contain `daromadar-tools` (R12a).
pub const TOOLS_UNREACHABLE_FROM: &[&str] = &["daromadar-mcp", "daromadar-providers"];

/// Files and directories outside `crates/daromadar-tools/src/` where `ToolRegistry::new` may occur (R12b).
pub const REGISTRY_CALL_SITES: &[&str] = &[
    "crates/daromadar-daemon/src/wiring.rs",
    "crates/daromadar-daemon/src/wiring/",
];

/// The `test_util` module of `daromadar-tools`, the one other place `ToolRegistry::new` may occur (R12b).
pub const REGISTRY_TEST_UTIL_SITES: &[&str] = &[
    "crates/daromadar-tools/src/test_util.rs",
    "crates/daromadar-tools/src/test_util/",
];

/// The `clippy.toml` `disallowed-methods` path R12c requires.
pub const REGISTRY_DISALLOWED_PATH: &str = "daromadar_tools::ToolRegistry::new";

/// The four crates of R6 (brief §2).
pub const R6_FOUR: &[&str] = &[
    "daromadar-egress",
    "daromadar-sandbox",
    "daromadar-memory",
    "tijori-core",
];

/// Crates allowed to declare all four of [`R6_FOUR`].
pub const R6_ALL_FOUR_ALLOWED: &[&str] = &["daromadar-tools", "daromadar-daemon"];

/// Crates `daromadar-runtime` never declares, any edge kind (R6).
pub const RUNTIME_NEVER: &[&str] = &["daromadar-sandbox", "tijori-core"];

/// The crates whose resolved closure must not give `serde_json` the feature `arbitrary_precision` (R9).
pub const R9_CRATES: &[&str] = &["daromadar-cli", "daromadar-daemon"];

/// The licence every member declares (R10).
pub const LICENSE: &str = "MIT OR Apache-2.0";

/// The `deny.toml` `[licenses] allow` list: brief §11 / CLAUDE.md §1.1 / spec 00 §6.
pub const LICENCE_ALLOWLIST: &[&str] = &[
    "MIT",
    "Apache-2.0",
    "Apache-2.0 WITH LLVM-exception",
    "BSD-2-Clause",
    "BSD-3-Clause",
    "ISC",
    "Unicode-3.0",
    "Zlib",
    "CC0-1.0",
];

/// Crates `deny.toml` `[bans] deny` must list (spec 11 §3.1 Exit).
pub const REQUIRED_DENIES: &[&str] =
    &["openssl-sys", "native-tls", "aws-lc-sys", "aws-lc-fips-sys"];

/// The spec 00 §2 row of `name`.
#[must_use]
pub fn row(name: &str) -> Option<&'static CrateRow> {
    ALLOWED_DEPS.iter().find(|r| r.name == name)
}

/// The family of a crate: the part of the name before the first `-` (`zaamin`, `nuqta`, `silsila`, `tijori`,
/// `daromadar`, `xtask`).
#[must_use]
pub fn family(name: &str) -> &str {
    name.split_once('-').map_or(name, |(f, _)| f)
}

/// Whether `name` belongs to one of the four engines (`zaamin-*`, `nuqta-*`, `silsila-*`, `tijori-*`).
#[must_use]
pub fn is_engine(name: &str) -> bool {
    matches!(family(name), "zaamin" | "nuqta" | "silsila" | "tijori")
}

/// Whether a feature name is a [`TEST_FEATURES`] member.
#[must_use]
pub fn is_test_feature(feature: &str) -> bool {
    TEST_FEATURES.contains(&feature)
}
