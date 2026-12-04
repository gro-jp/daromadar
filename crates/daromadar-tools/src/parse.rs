//! Argument parsing (spec 16 §7.3, §7.5): schema validation, defaults, normalisation and the typed arguments.
//!
//! `ToolRegistry::parse` turns the client's argument object into a [`ParsedCall`]: the resolved class and Cedar
//! action, the typed arguments ([`TypedArgs`]) and the normalised arguments that the call digest covers and the
//! ledger stores as `tool_calls.normalized_args`. Normalised arguments hold every property of the call plus
//! every property with a schema `default`; absent optional properties without a default are left out; strings
//! are normalised as each tool defines (here: `artifact_read.artifact_id` as a lower-case hyphenated UUID). A
//! stored intent is parsed again from its normalised arguments (`ToolRegistry::reparse`), which gives the same
//! normalised arguments and so the same digest.
//!
//! Parsing is pure: no I/O. Problem texts never echo argument values.

use crate::catalog::ToolSpec;
use crate::schemas;
use crate::services::NoticeLevel;
use daromadar_types::{ArtifactId, ToolClass};
use serde::de::DeserializeOwned;
use serde_json::{Map, Value};

/// What parsing may consult besides the arguments.
#[derive(Clone, Debug)]
pub struct ParseEnv {
    /// The workspace's time zone (for tools that take civil times).
    pub workspace_tz: jiff::tz::TimeZone,
    /// Now, from the injected clock.
    pub now_ms: i64,
}

/// One argument problem: an RFC 6901 pointer and a short sentence.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct ArgProblem {
    /// Where (`/vault_auth/handle`; `""` for the whole object).
    pub pointer: String,
    /// What is wrong; never the value itself.
    pub problem: String,
}

impl ArgProblem {
    /// A problem at `pointer`.
    pub fn new(pointer: &str, problem: impl Into<String>) -> Self {
        Self {
            pointer: pointer.to_owned(),
            problem: problem.into(),
        }
    }
}

/// The problems of one call, at most [`ArgProblems::MAX`] (the INVALID_ARGUMENTS text lists at most 20 lines).
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
pub struct ArgProblems {
    /// The problems in the order found.
    pub problems: Vec<ArgProblem>,
}

impl ArgProblems {
    /// The most problems kept.
    pub const MAX: usize = 20;

    /// One problem.
    pub fn one(pointer: &str, problem: impl Into<String>) -> Self {
        let mut p = Self::default();
        p.push(ArgProblem::new(pointer, problem));
        p
    }

    /// Adds a problem unless [`Self::MAX`] are kept already.
    pub fn push(&mut self, problem: ArgProblem) {
        if self.problems.len() < Self::MAX {
            self.problems.push(problem);
        }
    }

    /// `true` when there is none.
    pub fn is_empty(&self) -> bool {
        self.problems.is_empty()
    }

    /// How many are kept.
    pub fn len(&self) -> usize {
        self.problems.len()
    }
}

/// Why `ToolRegistry::parse` refused a call.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ParseFailure {
    /// No such tool in this registry (MCP answers −32602; the API path `ERROR not_found`).
    UnknownTool,
    /// The arguments are invalid (INVALID_ARGUMENTS).
    Invalid(ArgProblems),
}

/// A parsed call. Build it only with `ToolRegistry::parse` or `reparse`: the call digest covers `normalized`, and
/// the handler acts on `args`, which parsing derives from `normalized`. Two calls are equal when they name the very
/// same catalog entry and agree in every other field.
#[derive(Clone, Debug)]
pub struct ParsedCall {
    /// The catalog entry.
    pub tool: &'static ToolSpec,
    /// The resolved class.
    pub class: ToolClass,
    /// The resolved Cedar action.
    pub action: &'static str,
    /// The typed arguments, defaults applied.
    pub args: TypedArgs,
    /// The normalised arguments (a JSON object), stored as `tool_calls.normalized_args`.
    pub normalized: Value,
}

impl PartialEq for ParsedCall {
    fn eq(&self, other: &Self) -> bool {
        std::ptr::eq(self.tool, other.tool)
            && self.class == other.class
            && self.action == other.action
            && self.args == other.args
            && self.normalized == other.normalized
    }
}

impl From<ArgProblems> for ParseFailure {
    fn from(problems: ArgProblems) -> Self {
        ParseFailure::Invalid(problems)
    }
}

/// The typed arguments, one variant per tool.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum TypedArgs {
    /// `ask_user`.
    AskUser(AskUserArgs),
    /// `notify_user`.
    NotifyUser(NotifyUserArgs),
    /// `artifact_read`.
    ArtifactRead(ArtifactReadArgs),
    /// `dev_effect_append` (feature `dev-tools`).
    #[cfg(any(test, feature = "dev-tools"))]
    DevEffectAppend(DevEffectAppendArgs),
    /// A `test_util` tool (feature `test-util`).
    #[cfg(any(test, feature = "test-util"))]
    Test(crate::test_util::TestArgs),
}

/// `ask_user` (spec 16 §5.4.28).
#[derive(Clone, Debug, PartialEq, Eq, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AskUserArgs {
    /// The question.
    pub question: String,
    /// Suggested answers.
    #[serde(default)]
    pub options: Option<Vec<String>>,
    /// Whether a free-text answer is allowed (default `true`).
    pub allow_free_text: bool,
}

impl AskUserArgs {
    /// The schema properties, sorted.
    pub const FIELDS: &'static [&'static str] = &["allow_free_text", "options", "question"];
}

/// `notify_user` (spec 16 §5.4.29).
#[derive(Clone, Debug, PartialEq, Eq, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NotifyUserArgs {
    /// The message.
    pub message: String,
    /// An optional title.
    #[serde(default)]
    pub title: Option<String>,
    /// The level (default `info`).
    pub level: NoticeLevel,
}

impl NotifyUserArgs {
    /// The schema properties, sorted.
    pub const FIELDS: &'static [&'static str] = &["level", "message", "title"];
}

/// `artifact_read` (spec 16 §5.4.30).
#[derive(Clone, Debug, PartialEq, Eq, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ArtifactReadArgs {
    /// The artifact.
    pub artifact_id: ArtifactId,
    /// The first character to read (default 0).
    pub offset: u64,
    /// How many characters (1 to 40 000, default 20 000).
    pub limit: u32,
    /// Search instead of reading.
    #[serde(default)]
    pub search: Option<String>,
}

impl ArtifactReadArgs {
    /// The schema properties, sorted.
    pub const FIELDS: &'static [&'static str] = &["artifact_id", "limit", "offset", "search"];
}

/// `dev_effect_append` (spec 16 §5.4.31, feature `dev-tools`).
#[cfg(any(test, feature = "dev-tools"))]
#[derive(Clone, Debug, PartialEq, Eq, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DevEffectAppendArgs {
    /// The line to append (no newline, carriage return or tab).
    pub line: String,
    /// How long to wait after the append (0 to 20 000 ms, default 0).
    pub hold_ms: u32,
}

#[cfg(any(test, feature = "dev-tools"))]
impl DevEffectAppendArgs {
    /// The schema properties, sorted.
    pub const FIELDS: &'static [&'static str] = &["hold_ms", "line"];
}

/// The schema properties of a catalog tool's argument struct (for the schema/struct agreement test).
pub fn args_fields(tool: &str) -> Option<&'static [&'static str]> {
    match tool {
        "ask_user" => Some(AskUserArgs::FIELDS),
        "notify_user" => Some(NotifyUserArgs::FIELDS),
        "artifact_read" => Some(ArtifactReadArgs::FIELDS),
        #[cfg(any(test, feature = "dev-tools"))]
        "dev_effect_append" => Some(DevEffectAppendArgs::FIELDS),
        _ => None,
    }
}

/// Parses the arguments of a catalog tool. The catalog handlers' `parse` calls this.
///
/// # Errors
///
/// [`ParseFailure::UnknownTool`] for a spec this build has no parser for, [`ParseFailure::Invalid`] otherwise.
pub fn parse_catalog_call(
    spec: &'static ToolSpec,
    args: &Map<String, Value>,
    _env: &ParseEnv,
) -> Result<ParsedCall, ParseFailure> {
    let (typed, normalized) = match spec.name {
        "ask_user" => {
            let (a, n) = typed_args::<AskUserArgs>(spec, args, |_| Ok(()))?;
            (TypedArgs::AskUser(a), n)
        }
        "notify_user" => {
            let (a, n) = typed_args::<NotifyUserArgs>(spec, args, |_| Ok(()))?;
            (TypedArgs::NotifyUser(a), n)
        }
        "artifact_read" => {
            let (a, n) = typed_args::<ArtifactReadArgs>(spec, args, normalise_artifact_id)?;
            (TypedArgs::ArtifactRead(a), n)
        }
        #[cfg(any(test, feature = "dev-tools"))]
        "dev_effect_append" => {
            let (a, n) = typed_args::<DevEffectAppendArgs>(spec, args, check_dev_line)?;
            (TypedArgs::DevEffectAppend(a), n)
        }
        _ => return Err(ParseFailure::UnknownTool),
    };
    resolve_call(spec, typed, normalized, None).map_err(ParseFailure::Invalid)
}

/// Validates `args` against `spec`'s schema, runs the tool's own checks on the normalised object (they may
/// rewrite it, for example to normalise a string), then reads the typed arguments from it.
///
/// # Errors
///
/// The schema problems, then the tool's own problems.
pub fn typed_args<T: DeserializeOwned>(
    spec: &ToolSpec,
    args: &Map<String, Value>,
    check: impl FnOnce(&mut Map<String, Value>) -> Result<(), ArgProblems>,
) -> Result<(T, Map<String, Value>), ArgProblems> {
    let schema: Value = serde_json::from_str(spec.input_schema)
        .map_err(|_| ArgProblems::one("", "the tool's schema is unavailable"))?;
    let mut normalized = schemas::validate(&schema, args)?;
    check(&mut normalized)?;
    let typed = serde_json::from_value(Value::Object(normalized.clone()))
        .map_err(|_| ArgProblems::one("", "the arguments do not match the tool's schema"))?;
    Ok((typed, normalized))
}

/// Builds the [`ParsedCall`]: resolves class and action (by `method` for the `ByHttpMethod` rules).
///
/// # Errors
///
/// A problem at `/method` when a rule needs a method and none is given.
pub fn resolve_call(
    spec: &'static ToolSpec,
    args: TypedArgs,
    normalized: Map<String, Value>,
    method: Option<crate::binding::HttpMethod>,
) -> Result<ParsedCall, ArgProblems> {
    match (spec.class.resolve(method), spec.action.resolve(method)) {
        (Some(class), Some(action)) => Ok(ParsedCall {
            tool: spec,
            class,
            action,
            args,
            normalized: Value::Object(normalized),
        }),
        _ => Err(ArgProblems::one("/method", "is required")),
    }
}

/// `artifact_read.artifact_id` is a UUID (the schema's withheld `format: uuid`, spec 16 §5.3); normalised to
/// the lower-case hyphenated form so equal ids give equal digests.
fn normalise_artifact_id(normalized: &mut Map<String, Value>) -> Result<(), ArgProblems> {
    let id = normalized
        .get("artifact_id")
        .and_then(Value::as_str)
        .and_then(|s| s.parse::<ArtifactId>().ok())
        .ok_or_else(|| ArgProblems::one("/artifact_id", "must be a UUID"))?;
    normalized.insert("artifact_id".into(), Value::String(id.to_string()));
    Ok(())
}

/// `dev_effect_append.line`: the schema pattern `^[^\n\r\t]*$`.
#[cfg(any(test, feature = "dev-tools"))]
fn check_dev_line(normalized: &mut Map<String, Value>) -> Result<(), ArgProblems> {
    match normalized.get("line").and_then(Value::as_str) {
        Some(line) if line.contains(['\n', '\r', '\t']) => Err(ArgProblems::one(
            "/line",
            "must not contain a newline, carriage return or tab",
        )),
        _ => Ok(()),
    }
}

/// Normalises an RFC 3339 time with an offset (or `Z`) to UTC `YYYY-MM-DDTHH:MM:SS.sssZ` (spec 16 §7.5);
/// returns the epoch milliseconds and the text. Sub-millisecond digits are cut, not rounded.
///
/// ```
/// use daromadar_tools::parse::normalize_rfc3339;
/// let (ms, text) = normalize_rfc3339("2026-12-04T09:30:00+09:00").unwrap();
/// assert_eq!(text, "2026-12-04T00:30:00.000Z");
/// assert_eq!(normalize_rfc3339("2026-12-04T00:30:00Z").unwrap(), (ms, text));
/// assert!(normalize_rfc3339("2026-12-04T00:30:00").is_err());
/// ```
///
/// # Errors
///
/// A fixed sentence when the text is not a time with an offset.
pub fn normalize_rfc3339(text: &str) -> Result<(i64, String), &'static str> {
    const BAD: &str =
        "must be an RFC 3339 time with an offset, for example 2026-12-04T09:30:00+09:00";
    let ts: jiff::Timestamp = text.parse().map_err(|_| BAD)?;
    let ms = ts.as_millisecond();
    let truncated = jiff::Timestamp::from_millisecond(ms).map_err(|_| BAD)?;
    let formatted =
        jiff::fmt::strtime::format("%Y-%m-%dT%H:%M:%S%.3fZ", truncated).map_err(|_| BAD)?;
    Ok((ms, formatted))
}

#[cfg(test)]
mod tests;
