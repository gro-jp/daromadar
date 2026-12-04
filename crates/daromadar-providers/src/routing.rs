//! `routing.toml`: the schema, its validation and the template `daromadar init` writes (spec 05 §11).
//!
//! [`RoutingConfig::parse`] reads the file text into a [`RoutingConfig`] and checks every rule of §11 that
//! applies to the claude-only file of M2. It reports every problem it finds, not only the first (the
//! daemon refuses to start on any of them, exit 78; `daromadar doctor` prints them all), and each
//! [`RoutingError`] names the key path and the line and column. No error ever quotes the offending text,
//! because a value pasted into the wrong key may be a secret (spec 10 §9.2, spec 00 §11.3).
//!
//! Interim rules until the owning milestone (decision 83), each an error naming it:
//! - a provider id other than `claude`, or a kind other than `claude_cli`: **M6** (`m6-router`);
//! - `[providers.claude] resume = true`: **M2b** (`m2b-claude-resume`); claude's `resume` defaults to false
//!   until then, so every turn replays the transcript ([`RoutingConfig::resume_enabled`]);
//! - `[providers.claude] auth = "oauth_token"`: **M4** (`m4-vault-wiring`; the setup token lives in the vault).
//!
//! The file is read at boot only; routing reload arrives with `m6-router` (§11).

use std::collections::BTreeMap;
use std::fmt;

use daromadar_types::config::DurationMs;
use daromadar_types::{ErrorKind, HasErrorKind, ProviderId};
use serde::Serialize;

use crate::quota::CooldownPolicy;
use crate::types::{AuthMode, Effort, ProviderKind};

mod load;

/// The `routing.toml` that `daromadar init` writes (`config/routing.example.toml`): `[defaults]`,
/// `[sessions]`, `[roles.general] chain = ["claude"]` and `[providers.claude]` with
/// `models = { default = "claude-sonnet-5-5" }` (decision 85) and no `resume` key, so an installation made
/// at M2 resumes vendor sessions after the M2b upgrade without an edit (§11).
pub const TEMPLATE: &str = include_str!("../../../config/routing.example.toml");

/// A parsed and validated `routing.toml` (§11). Durations are kept as [`DurationMs`]; the Rust fields that
/// carry them elsewhere (`TurnLimits.deadline_ms`, `ResumeContext.max_idle_ms`, …) take
/// [`DurationMs::as_ms`].
#[derive(Clone, Debug, PartialEq)]
pub struct RoutingConfig {
    /// `version`; always 1.
    pub version: u32,
    /// `[defaults]`.
    pub defaults: Defaults,
    /// `[sessions]`.
    pub sessions: Sessions,
    /// `[roles.<name>]`: at least one, and `defaults.role` among them.
    pub roles: BTreeMap<String, Role>,
    /// `[providers.<id>]`: until `m6-router` only `claude`.
    pub providers: BTreeMap<ProviderId, ProviderConfig>,
    /// `[tribunal]` (transport keys only; used from `m6-router`), when the file has the table.
    pub tribunal: Option<Tribunal>,
}

impl RoutingConfig {
    /// Parses and validates `routing.toml` text. On failure every problem found is returned.
    pub fn parse(text: &str) -> Result<RoutingConfig, RoutingErrors> {
        load::load(text)
    }

    /// The configuration of the template `daromadar init` writes ([`TEMPLATE`]).
    pub fn template() -> Result<RoutingConfig, RoutingErrors> {
        Self::parse(TEMPLATE)
    }

    /// §4.11 condition 0: `sessions.resume` AND the provider's `resume`, whose default depends on its
    /// kind ([`ProviderConfig::resume_enabled`]). `false` for a provider the file does not define.
    pub fn resume_enabled(&self, provider: &ProviderId) -> bool {
        self.sessions.resume
            && self
                .providers
                .get(provider)
                .is_some_and(ProviderConfig::resume_enabled)
    }
}

/// `[defaults]` (§11). Every key is optional; a missing key takes the value [`Defaults::default`] gives,
/// the defaults of §11 and decision 20.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Defaults {
    /// The role a run uses when it names none (`"general"`).
    pub role: String,
    /// Prefer the previous turn's provider while it is eligible (`true`).
    pub sticky: bool,
    /// Same-provider retries after a transient error, before failover (`2`).
    pub max_transient_retries: u32,
    /// What the router does when every provider waits for a reset.
    pub on_all_exhausted: OnAllExhausted,
    /// The first unknown-reset cooldown (`"15m"`, §10.3).
    pub unknown_reset_cooldown: DurationMs,
    /// The longest unknown-reset cooldown (`"4h"`); also how long a utilization without a reset time stays
    /// active (§10.1).
    pub max_unknown_reset_cooldown: DurationMs,
    /// The turn deadline (`"30m"`, §4.8) and the base of the MCP token expiry.
    pub turn_timeout: DurationMs,
    /// No stdout line and no in-flight dispatch for this long stops the turn (`"5m"`, §4.8).
    pub idle_timeout: DurationMs,
    /// From the prompt to `system/init` (`"25s"`, §4.8).
    pub startup_timeout: DurationMs,
    /// How long the model may go on after it was told to end its turn (`"30s"`, §4.9).
    pub pause_grace: DurationMs,
    /// SIGINT to the next step of the interrupt ladder (`"10s"`, §4.7).
    pub interrupt_grace: DurationMs,
    /// SIGTERM to SIGKILL (`"5s"`, §4.7).
    pub kill_grace: DurationMs,
    /// How long a turn waits for a provider slot and its profile lock (`"10m"`, §4.4 step 1).
    pub slot_wait: DurationMs,
}

impl Default for Defaults {
    fn default() -> Self {
        Self {
            role: "general".into(),
            sticky: true,
            max_transient_retries: 2,
            on_all_exhausted: OnAllExhausted::SleepUntilEarliestReset,
            unknown_reset_cooldown: DurationMs::from_ms(900_000),
            max_unknown_reset_cooldown: DurationMs::from_ms(14_400_000),
            turn_timeout: DurationMs::from_ms(1_800_000),
            idle_timeout: DurationMs::from_ms(300_000),
            startup_timeout: DurationMs::from_ms(25_000),
            pause_grace: DurationMs::from_ms(30_000),
            interrupt_grace: DurationMs::from_ms(10_000),
            kill_grace: DurationMs::from_ms(5_000),
            slot_wait: DurationMs::from_ms(600_000),
        }
    }
}

impl Defaults {
    /// The unknown-reset cooldown of §10.3 (`unknown_reset_cooldown`, `max_unknown_reset_cooldown`).
    pub fn cooldown(&self) -> CooldownPolicy {
        CooldownPolicy {
            base_ms: self.unknown_reset_cooldown.as_ms(),
            cap_ms: self.max_unknown_reset_cooldown.as_ms(),
        }
    }
}

string_enum! {
    /// `defaults.on_all_exhausted` (§12.2).
    pub enum OnAllExhausted {
        /// Wait for the earliest reset (`WaitUntil`).
        SleepUntilEarliestReset => "sleep_until_earliest_reset",
        /// Fail the run instead.
        Fail => "fail",
    }
}

/// `[sessions]` (§4.11).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Sessions {
    /// The master switch of vendor-session resume (`true`).
    pub resume: bool,
    /// §4.11 condition 9 (`"1h"`).
    pub resume_max_idle: DurationMs,
}

impl Default for Sessions {
    fn default() -> Self {
        Self {
            resume: true,
            resume_max_idle: DurationMs::from_ms(3_600_000),
        }
    }
}

/// `[roles.<name>]`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Role {
    /// The providers in the order the router tries them; each one defined under `[providers]`.
    pub chain: Vec<ProviderId>,
    /// The model per provider, for providers in `chain`; else the provider's `models.default`.
    pub models: BTreeMap<ProviderId, String>,
    /// The effort per provider, for providers in `chain`; else the provider's `effort`.
    pub effort: BTreeMap<ProviderId, Effort>,
}

/// `[providers.<id>]` of a CLI provider (until `m6-router`: `claude`). Serialised with the file's key
/// names, which is the profile's `config_snapshot` ([`ProviderConfig::snapshot`]).
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct ProviderConfig {
    /// `kind`; required.
    pub kind: ProviderKind,
    /// `enabled` (`true`).
    pub enabled: bool,
    /// `auth` (`subscription`, §14.1).
    pub auth: AuthMode,
    /// `allow_unattended` (`false`; every template ships `false`, spec 14 INV-20).
    pub allow_unattended: bool,
    /// `reserve_utilization` in 0..=1, at most `interactive_ceiling` (`0.8`, the template value).
    pub reserve_utilization: f64,
    /// `interactive_ceiling` in 0..=1 (`1.0`, §10.4).
    pub interactive_ceiling: f64,
    /// `allow_overage` (`false`, decision 13).
    pub allow_overage: bool,
    /// `max_concurrent_turns` ≥ 1 (`1`).
    pub max_concurrent_turns: u32,
    /// `resume`; `None` when the key is absent ([`ProviderConfig::resume_enabled`] then uses the kind's
    /// default).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub resume: Option<bool>,
    /// `binary`: `""` resolves the CLI on the daemon's PATH at boot (§4.3).
    pub binary: String,
    /// `on_version_change` (`self_test`, §4.10).
    pub on_version_change: OnVersionChange,
    /// `models`.
    pub models: ProviderModels,
    /// `effort`; `""` in the file is `None`. Never passed to claude before M6 (§5.1).
    #[serde(serialize_with = "effort_or_empty")]
    pub effort: Option<Effort>,
}

impl ProviderConfig {
    /// The provider's own `resume` switch (§4.11 condition 0, §11): the key's value, else the kind's
    /// default, which is `false` for every kind until M2b (claude's turns to `true` with M2b; codex and agy
    /// stay `false` until their resume probes pass; API kinds always replay). Combine it with
    /// `sessions.resume` through [`RoutingConfig::resume_enabled`].
    pub fn resume_enabled(&self) -> bool {
        self.kind.is_cli() && self.resume.unwrap_or(false)
    }

    /// The model a turn uses when the role names none: `models.default`, `None` when it is empty (the
    /// vendor's default; no `--model`).
    pub fn default_model(&self) -> Option<&str> {
        Some(self.models.default.as_str()).filter(|m| !m.is_empty())
    }

    /// The table as the profile's `config_snapshot` stores it (§4.10, §14.5): the file's key names with
    /// every default applied; display and audit only. Hash it with [`crate::state::config_digest`].
    pub fn snapshot(&self) -> serde_json::Value {
        // Every field serialises to a JSON string, bool or number, so this cannot fail; a failure would
        // give `null`, which no real snapshot is.
        serde_json::to_value(self).unwrap_or(serde_json::Value::Null)
    }
}

fn effort_or_empty<S: serde::Serializer>(
    effort: &Option<Effort>,
    serializer: S,
) -> Result<S::Ok, S::Error> {
    serializer.serialize_str(effort.map_or("", Effort::as_str))
}

/// `[providers.<id>] models`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct ProviderModels {
    /// `models.default`: the canary and turn model (the template sets `claude-sonnet-5-5`, decision 85);
    /// `""` (also when absent) = the vendor's default.
    pub default: String,
}

string_enum! {
    /// `[providers.<id>] on_version_change` (§4.10).
    pub enum OnVersionChange {
        /// Run a canary when the version or binary changes.
        SelfTest => "self_test",
        /// Only the owner's self-test certifies a changed pair.
        Disable => "disable",
    }
}

/// `[tribunal]`: the review transport keys (§13; used from `m6-router`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Tribunal {
    /// `reviewers`; required, each a defined provider.
    pub reviewers: Vec<ProviderId>,
    /// `quorum` in `1..=reviewers.len()`; required.
    pub quorum: u32,
    /// `timeout` per review (`"120s"`, decision 22).
    pub timeout: DurationMs,
}

/// A line and column in the file, both counted from 1 (the column in characters).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Position {
    /// The line.
    pub line: usize,
    /// The column.
    pub column: usize,
}

impl Position {
    /// The position of byte `offset` in `text` (clamped to the text).
    pub fn at(text: &str, offset: usize) -> Position {
        let mut end = offset.min(text.len());
        while !text.is_char_boundary(end) {
            end -= 1;
        }
        let before = &text[..end];
        let line_start = before.rfind('\n').map_or(0, |i| i + 1);
        Position {
            line: before.matches('\n').count() + 1,
            column: before[line_start..].chars().count() + 1,
        }
    }
}

/// One problem in `routing.toml`. Its text names the key path, the line and column where known, and the
/// rule; it never quotes a value.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RoutingError {
    /// The key path (`providers.claude.resume`); empty for a syntax error of the document.
    pub key: String,
    /// Where the key or value is; `None` when neither is in the file (a missing `version`, no `[roles]`).
    pub at: Option<Position>,
    /// What is wrong.
    pub kind: RoutingErrorKind,
}

impl fmt::Display for RoutingError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.key)?;
        if let Some(at) = self.at {
            if !self.key.is_empty() {
                f.write_str(" at ")?;
            }
            write!(f, "line {} column {}", at.line, at.column)?;
        }
        write!(f, ": {}", self.kind)
    }
}

impl std::error::Error for RoutingError {}

/// What is wrong with a key (§11). The texts name rules and expected forms, never the value found.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum RoutingErrorKind {
    /// The text is not valid TOML. `detail` is the parser's description, which names what it expected,
    /// never the input.
    Syntax {
        /// The parser's description.
        detail: String,
    },
    /// A key the schema does not have.
    UnknownKey,
    /// A key an earlier draft had; `replacement` says what to write instead.
    RemovedKey {
        /// The replacement key.
        replacement: &'static str,
    },
    /// A key of another provider kind.
    KeyNotForKind {
        /// The provider's kind.
        kind: ProviderKind,
    },
    /// A required key is absent.
    MissingKey,
    /// The value has the wrong TOML type.
    WrongType {
        /// The expected type.
        expected: &'static str,
    },
    /// The value has the right type but is outside its allowed set or range.
    InvalidValue {
        /// The expected form.
        expected: &'static str,
    },
    /// A rule between keys does not hold.
    Rule {
        /// The rule.
        rule: &'static str,
    },
    /// Refused until a later milestone (decision 83).
    NotUntil {
        /// The milestone that lifts the rule (`M2b`, `M4`, `M6`).
        milestone: &'static str,
        /// What is refused, and why.
        detail: &'static str,
    },
}

impl fmt::Display for RoutingErrorKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            RoutingErrorKind::Syntax { detail } => write!(f, "invalid TOML: {detail}"),
            RoutingErrorKind::UnknownKey => f.write_str("unknown key"),
            RoutingErrorKind::RemovedKey { replacement } => {
                write!(f, "removed key; use {replacement}")
            }
            RoutingErrorKind::KeyNotForKind { kind } => write!(f, "not allowed for kind {kind}"),
            RoutingErrorKind::MissingKey => f.write_str("missing key"),
            RoutingErrorKind::WrongType { expected } => write!(f, "expected {expected}"),
            RoutingErrorKind::InvalidValue { expected } => {
                write!(f, "invalid value; expected {expected}")
            }
            RoutingErrorKind::Rule { rule } => f.write_str(rule),
            RoutingErrorKind::NotUntil { milestone, detail } => {
                write!(f, "not supported until {milestone}: {detail}")
            }
        }
    }
}

/// Every problem [`RoutingConfig::parse`] found, sorted by position (errors without one first); never empty.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RoutingErrors(pub Vec<RoutingError>);

impl fmt::Display for RoutingErrors {
    /// One line per problem.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for (i, e) in self.0.iter().enumerate() {
            if i > 0 {
                f.write_str("\n")?;
            }
            write!(f, "routing.toml: {e}")?;
        }
        Ok(())
    }
}

impl std::error::Error for RoutingErrors {}

impl HasErrorKind for RoutingErrors {
    fn kind(&self) -> ErrorKind {
        ErrorKind::InvalidInput
    }
}

#[cfg(test)]
mod tests;
