//! Integration harness (spec 11 §5.3–§5.4), copied from zaamin-pg's reference harness without its PostgreSQL parts
//! (`TestDb`, roles, URL rewriting, process helpers): nuqta-embed's integration tier needs only the model cache, and
//! its dependency closure has no `sqlx` (spec 02 §2). The environment variables are those of spec 11 §5.3.
//!
//! Included from `tests/integration/main.rs` as `#[cfg(test)] #[path = "../support/mod.rs"] mod support;`, so the
//! SKIP lines printed by [`service_url`] count as test code for `allow-print-in-tests`.
// Not every crate that copies this harness uses every helper.
#![allow(dead_code)]

/// Engine prefix of this crate's variables (`NUQTA_IT_MODELS_DIR`, `NUQTA_IT_REQUIRED`, spec 11 §5.3).
pub const ENGINE: Option<&str> = Some("NUQTA");

/// An external service of the integration tier.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Service {
    /// PostgreSQL (`DAROMADAR_IT_PG_URL`).
    Pg,
    /// Qdrant (`DAROMADAR_IT_QDRANT_URL`).
    Qdrant,
    /// Valkey (`DAROMADAR_IT_VALKEY_URL`).
    Valkey,
    /// ClickHouse (`DAROMADAR_IT_CLICKHOUSE_URL`).
    ClickHouse,
    /// OTLP collector (`DAROMADAR_IT_OTLP_URL`).
    Otlp,
    /// Container runtime (`DAROMADAR_IT_DOCKER_HOST`).
    Docker,
    /// Model cache (`DAROMADAR_IT_MODELS_DIR`).
    Models,
}

impl Service {
    /// `(engine variable suffix, DAROMADAR_IT_* name)`.
    fn vars(self) -> (&'static str, &'static str) {
        match self {
            Self::Pg => ("PG_URL", "DAROMADAR_IT_PG_URL"),
            Self::Qdrant => ("QDRANT_URL", "DAROMADAR_IT_QDRANT_URL"),
            Self::Valkey => ("VALKEY_URL", "DAROMADAR_IT_VALKEY_URL"),
            Self::ClickHouse => ("CLICKHOUSE_URL", "DAROMADAR_IT_CLICKHOUSE_URL"),
            Self::Otlp => ("OTLP_URL", "DAROMADAR_IT_OTLP_URL"),
            Self::Docker => ("DOCKER_HOST", "DAROMADAR_IT_DOCKER_HOST"),
            Self::Models => ("MODELS_DIR", "DAROMADAR_IT_MODELS_DIR"),
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::Pg => "pg",
            Self::Qdrant => "qdrant",
            Self::Valkey => "valkey",
            Self::ClickHouse => "clickhouse",
            Self::Otlp => "otlp",
            Self::Docker => "docker",
            Self::Models => "models",
        }
    }
}

/// The environment, read only here (spec 00 §5: environment reads live in a `system` module).
pub mod system {
    /// A non-empty environment variable.
    #[allow(clippy::disallowed_methods)] // SYSTEM: the integration gate reads DAROMADAR_IT_* (spec 11 §5.3)
    pub fn var(name: &str) -> Option<String> {
        std::env::var(name).ok().filter(|v| !v.is_empty())
    }
}

/// `<ENGINE>_IT_<suffix>` first, then the `DAROMADAR_IT_*` name (spec 11 §5.3).
fn lookup(engine_prefix: Option<&str>, suffix: &str, daromadar: &str) -> Option<String> {
    engine_prefix
        .and_then(|p| system::var(&format!("{p}_IT_{suffix}")))
        .or_else(|| system::var(daromadar))
}

/// Whether `<ENGINE>_IT_REQUIRED` or `DAROMADAR_IT_REQUIRED` is `1`.
pub fn required(engine_prefix: Option<&str>) -> bool {
    lookup(engine_prefix, "REQUIRED", "DAROMADAR_IT_REQUIRED").as_deref() == Some("1")
}

/// `Some(value)` when configured; `None` after printing the SKIP line.
///
/// # Panics
///
/// When the service is unset and REQUIRED is `1`.
pub fn service_url(engine_prefix: Option<&str>, service: Service) -> Option<String> {
    let (suffix, name) = service.vars();
    if let Some(v) = lookup(engine_prefix, suffix, name) {
        return Some(v);
    }
    assert!(
        !required(engine_prefix),
        "{} required but {name} is unset",
        service.label()
    );
    println!("SKIP {}: {name} unset", service.label());
    None
}

/// Early-returns from the calling test when the service is not configured.
#[macro_export]
macro_rules! it_require {
    ($svc:expr) => {
        match $crate::support::service_url($crate::support::ENGINE, $svc) {
            Some(u) => u,
            None => return,
        }
    };
}
