//! The leak check of `cargo xtask fixtures check` (spec 11 §9).
//!
//! A fixture file fails when it contains `/Users/`, `/home/<name>`, an e-mail address outside
//! `example.invalid`, an `sk-` API-key prefix, an `eyJ` JWT prefix, a Google or GitHub credential shape
//! (`ya29.…`, `AIza…`, `1//0…`, `ghp_`/`gho_`/`ghu_`/`ghs_`/`ghr_…`, `github_pat_…`; the scrubber's
//! [`VENDOR_TOKEN_PATTERN`]), `Bearer ` followed by 16 or more token characters other than the MCP
//! placeholder (`dmcp_` + 43 `A`) or a scrubber placeholder (`REDACTED-TOKEN-<n>`), any other `dmcp_`
//! token, a value of a secret key ([`SECRET_KEYS`]) that is not a placeholder (in JSON, also when the
//! key and its value sit on different lines of a pretty-printed document, inside escaped JSON, and on
//! header lines `X-Api-Key: …`, with the scrubber's own patterns so the two cannot drift), a UUID that
//! is not a scrubber placeholder, the reset time or time-zone name of a vendor limit notice that is not the
//! scrubber's placeholder (rule 11, [`LIMIT_NOTICE_PATTERN`]), or (local runs only) the local `$USER` value.
//! A fixture's `meta.toml` fails when a key of spec 11 §9 is missing or has the wrong type. Hidden files
//! and files that are neither UTF-8 nor a PNG/JPEG image are reported by the caller
//! (`super::check_tree`).
//!
//! Findings name the file, line, column and rule, never the matched text: the matched text may be the
//! very secret the check exists to keep out of logs.

use std::fmt;
use std::sync::LazyLock;

use regex::Regex;

use super::scrub::{
    HOME_IN_DIR_NAME, LIMIT_NOTICE_PATTERN, MCP_PLACEHOLDER, NOTICE_TIME_PLACEHOLDER,
    NOTICE_ZONE_PLACEHOLDER, SCRUB_VERSION, SECRET_KEYS, UUID_PATTERN, UUID_PLACEHOLDER_PATTERN,
    VENDOR_TOKEN_PATTERN, escaped_json_pair, is_example_invalid, is_token_placeholder, json_pair,
    secret_header_pattern,
};

/// The keys every `meta.toml` holds besides `probe` or `golden` (spec 11 §9), with their TOML types.
pub const META_KEYS: &[(&str, MetaType)] = &[
    ("cli", MetaType::String),
    ("cli_version", MetaType::String),
    ("captured_on", MetaType::String),
    ("recipe_sha256", MetaType::String),
    ("synthetic", MetaType::Bool),
    ("source", MetaType::String),
    ("scrub_version", MetaType::Integer),
];

/// The TOML type of a `meta.toml` key.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MetaType {
    /// A string.
    String,
    /// A boolean.
    Bool,
    /// An integer.
    Integer,
}

/// One rule a fixture broke.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Finding {
    /// The file, relative to the repository root.
    pub file: String,
    /// 1-based line (0 for whole-file findings).
    pub line: usize,
    /// 1-based column in characters (0 for whole-file findings).
    pub column: usize,
    /// What is wrong.
    pub rule: String,
}

impl fmt::Display for Finding {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.line == 0 {
            write!(f, "{}: {}", self.file, self.rule)
        } else {
            write!(
                f,
                "{}:{}:{}: {}",
                self.file, self.line, self.column, self.rule
            )
        }
    }
}

#[allow(clippy::expect_used)] // constant patterns; every one is exercised by the unit tests
fn re(pattern: &str) -> Regex {
    Regex::new(pattern).expect("check patterns are valid regexes")
}

static HOME_HOME: LazyLock<Regex> = LazyLock::new(|| re(r"/home/[A-Za-z0-9._-]+"));
static EMAIL: LazyLock<Regex> =
    LazyLock::new(|| re(r"[A-Za-z0-9._%+-]+@([A-Za-z0-9-]+(?:\.[A-Za-z0-9-]+)*\.[A-Za-z]{2,})"));
static SK: LazyLock<Regex> = LazyLock::new(|| re(r"(?:^|[^A-Za-z0-9])(sk-)"));
static JWT: LazyLock<Regex> = LazyLock::new(|| re(r"(?:^|[^A-Za-z0-9+/=_-])(eyJ)"));
static BEARER: LazyLock<Regex> = LazyLock::new(|| re(r"(?i)\bbearer\s+([A-Za-z0-9._~+/=-]{16,})"));
static DMCP: LazyLock<Regex> = LazyLock::new(|| re(r"\bdmcp_[A-Za-z0-9_-]+"));
static VENDOR_TOKEN: LazyLock<Regex> = LazyLock::new(|| re(VENDOR_TOKEN_PATTERN));
static SECRET_JSON: LazyLock<Regex> = LazyLock::new(|| re(&json_pair(SECRET_KEYS)));
static SECRET_JSON_ESCAPED: LazyLock<Regex> = LazyLock::new(|| re(&escaped_json_pair(SECRET_KEYS)));
static SECRET_HEADER: LazyLock<Regex> = LazyLock::new(|| re(&secret_header_pattern()));

/// The byte offset at which each line of a text starts, for turning a whole-text match offset into
/// a 1-based line and column (in characters).
struct LineIndex<'a> {
    text: &'a str,
    starts: Vec<usize>,
}

impl<'a> LineIndex<'a> {
    fn new(text: &'a str) -> Self {
        let starts = std::iter::once(0)
            .chain(text.match_indices('\n').map(|(i, _)| i + 1))
            .collect();
        Self { text, starts }
    }

    /// 1-based line and column of byte offset `at`.
    fn position(&self, at: usize) -> (usize, usize) {
        let line = self.starts.partition_point(|start| *start <= at);
        let start = self.starts[line.saturating_sub(1)];
        let column = self.text.get(start..at).map_or(0, |s| s.chars().count()) + 1;
        (line, column)
    }
}

/// Whether a secret key's value is something the scrubber leaves or writes: empty, `REDACTED`,
/// `REDACTED-TOKEN-<n>`, the MCP placeholder, or `Bearer ` followed by one of the last two.
fn is_scrubbed_secret(value: &str) -> bool {
    let token = match value.get(..7) {
        Some(prefix) if prefix.eq_ignore_ascii_case("bearer ") => &value[7..],
        _ => value,
    };
    value.is_empty()
        || value == "REDACTED"
        || token == MCP_PLACEHOLDER
        || is_token_placeholder(token)
}
static UUID: LazyLock<Regex> = LazyLock::new(|| re(UUID_PATTERN));
static UUID_PLACEHOLDER: LazyLock<Regex> = LazyLock::new(|| re(UUID_PLACEHOLDER_PATTERN));
/// The synthetic ids that spec 08 §5.5 fixes as inputs of its golden vectors (`chain_id`, `workspace_id`, `run_id`,
/// `actor_id` = `01937a2e-0000-7000-8000-00000000000N`). The expected hashes depend on them, so the golden files cannot
/// use the scrubber's placeholder; a real UUID v7 matches this shape with a chance of about 2 in 10^10 (spec 11 §9).
static SPEC_VECTOR_UUID: LazyLock<Regex> =
    LazyLock::new(|| re(r"^01937a2e-0000-7000-8000-[0-9]{12}$"));
static LIMIT_NOTICE: LazyLock<Regex> = LazyLock::new(|| re(LIMIT_NOTICE_PATTERN));

/// Whether a match of [`LIMIT_NOTICE_PATTERN`] holds only the scrubber's placeholders: `LOCAL-TIME`, and
/// `TIME-ZONE` when the notice names a zone. Returns the byte offset of the reset time in the line otherwise.
fn unscrubbed_notice(c: &regex::Captures<'_>) -> Option<usize> {
    let (prefix, whole) = (c.get(1)?, c.get(0)?);
    let clean = match (c.get(2), c.get(3)) {
        (Some(time), Some(zone)) => {
            time.as_str().trim() == NOTICE_TIME_PLACEHOLDER
                && zone.as_str() == NOTICE_ZONE_PLACEHOLDER
        }
        _ => whole.as_str()[prefix.len()..].trim() == NOTICE_TIME_PLACEHOLDER,
    };
    (!clean).then_some(prefix.end())
}

/// Checks one fixture file's text. `local_user` is the `$USER` value on local runs (`None` in CI).
pub fn check_text(file: &str, text: &str, local_user: Option<&str>) -> Vec<Finding> {
    let user_re = local_user
        .filter(|u| u.len() >= 2)
        .and_then(|u| Regex::new(&format!(r"\b{}\b", regex::escape(u))).ok());
    let mut findings = Vec::new();
    for (index, line) in text.lines().enumerate() {
        let mut hit = |byte: usize, rule: &str| {
            findings.push(Finding {
                file: file.to_string(),
                line: index + 1,
                column: line[..byte].chars().count() + 1,
                rule: rule.to_string(),
            });
        };
        if let Some(at) = line.find("/Users/") {
            hit(at, "home path `/Users/` (scrub to /HOME)");
        }
        for m in HOME_HOME.find_iter(line) {
            hit(m.start(), "home path `/home/<name>` (scrub to /HOME)");
        }
        for m in HOME_IN_DIR_NAME.find_iter(line) {
            hit(
                m.start(),
                "home path in a directory name, `-Users-<name>` or `-home-<name>` (scrub to -HOME)",
            );
        }
        for c in EMAIL.captures_iter(line) {
            if !is_example_invalid(&c[1]) {
                hit(
                    c.get(0).map_or(0, |m| m.start()),
                    "e-mail address outside example.invalid",
                );
            }
        }
        for c in SK.captures_iter(line) {
            hit(c.get(1).map_or(0, |m| m.start()), "API key prefix `sk-`");
        }
        for c in JWT.captures_iter(line) {
            hit(c.get(1).map_or(0, |m| m.start()), "JWT prefix `eyJ`");
        }
        for c in VENDOR_TOKEN.captures_iter(line) {
            hit(
                c.get(2).map_or(0, |m| m.start()),
                "Google or GitHub credential (`ya29.`, `AIza`, `1//0`, `gh?_`, `github_pat_`)",
            );
        }
        for c in BEARER.captures_iter(line) {
            let token = &c[1];
            if token != MCP_PLACEHOLDER && !is_token_placeholder(token) {
                hit(
                    c.get(0).map_or(0, |m| m.start()),
                    "unscrubbed `Bearer` token",
                );
            }
        }
        for m in DMCP.find_iter(line) {
            if m.as_str() != MCP_PLACEHOLDER {
                hit(m.start(), "`dmcp_` token other than the MCP placeholder");
            }
        }
        for m in UUID.find_iter(line) {
            if !UUID_PLACEHOLDER.is_match(m.as_str()) && !SPEC_VECTOR_UUID.is_match(m.as_str()) {
                hit(m.start(), "UUID that is not a scrub placeholder");
            }
        }
        for c in LIMIT_NOTICE.captures_iter(line) {
            if let Some(at) = unscrubbed_notice(&c) {
                hit(
                    at,
                    "reset time or time zone of a limit notice (scrub to LOCAL-TIME, TIME-ZONE)",
                );
            }
        }
        if let Some(user_re) = &user_re {
            for m in user_re.find_iter(line) {
                hit(m.start(), "the local $USER value");
            }
        }
    }
    // Secret-key values over the whole text: a pretty-printed `"password":\n  "…"` spans lines.
    let index = LineIndex::new(text);
    for c in SECRET_JSON
        .captures_iter(text)
        .chain(SECRET_JSON_ESCAPED.captures_iter(text))
        .chain(SECRET_HEADER.captures_iter(text))
    {
        if let Some(value) = c.get(2)
            && !is_scrubbed_secret(value.as_str())
        {
            let (line, column) = index.position(value.start());
            findings.push(Finding {
                file: file.to_string(),
                line,
                column,
                rule: "value of a secret key that is not a scrub placeholder".to_string(),
            });
        }
    }
    findings.sort_by_key(|f| (f.line, f.column));
    findings
}

/// Checks a fixture's `meta.toml`: every key of spec 11 §9 present with its type, `probe` or `golden`
/// present, `scrub_version` equal to the current [`SCRUB_VERSION`], and a `source` for synthetic
/// fixtures.
pub fn check_meta(file: &str, text: &str) -> Vec<Finding> {
    let finding = |rule: String| Finding {
        file: file.to_string(),
        line: 0,
        column: 0,
        rule,
    };
    let table: toml::Table = match toml::from_str(text) {
        Ok(table) => table,
        Err(err) => return vec![finding(format!("not valid TOML: {}", err.message()))],
    };
    let mut findings = Vec::new();
    let has_string = |key: &str| table.get(key).is_some_and(toml::Value::is_str);
    if !has_string("probe") && !has_string("golden") {
        findings.push(finding("missing key `probe` (or `golden`)".to_string()));
    }
    for (key, ty) in META_KEYS {
        let ok = match (table.get(*key), ty) {
            (None, _) => {
                findings.push(finding(format!("missing key `{key}`")));
                continue;
            }
            (Some(v), MetaType::String) => v.is_str(),
            (Some(v), MetaType::Bool) => v.is_bool(),
            (Some(v), MetaType::Integer) => v.is_integer(),
        };
        if !ok {
            findings.push(finding(
                format!("key `{key}` must be a {ty:?}").to_lowercase(),
            ));
        }
    }
    if let Some(version) = table.get("scrub_version").and_then(toml::Value::as_integer)
        && version != SCRUB_VERSION
    {
        findings.push(finding(format!(
            "scrub_version = {version}, current is {SCRUB_VERSION}: re-run `cargo xtask fixtures scrub`"
        )));
    }
    let synthetic = table.get("synthetic").and_then(toml::Value::as_bool) == Some(true);
    let source_empty = table
        .get("source")
        .and_then(toml::Value::as_str)
        .is_none_or(|s| s.trim().is_empty());
    if synthetic && source_empty {
        findings.push(finding(
            "synthetic fixture needs a `source` (the research citation)".to_string(),
        ));
    }
    findings
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rules(text: &str) -> Vec<String> {
        check_text("f.jsonl", text, None)
            .into_iter()
            .map(|f| f.rule)
            .collect()
    }

    #[test]
    fn each_forbidden_pattern_is_detected() {
        for (text, rule) in [
            ("cwd /Users/someone/x", "home path `/Users/`"),
            ("cwd /home/someone/x", "home path `/home/<name>`"),
            (
                "mail me@corp.example.com",
                "e-mail address outside example.invalid",
            ),
            ("key sk-ant-123", "API key prefix `sk-`"),
            ("\"eyJhbGciOiJIUzI1NiJ9\"", "JWT prefix `eyJ`"),
            ("t ya29.a0AfH6SMB", "Google or GitHub credential"),
            (
                "k AIzaBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBB",
                "Google or GitHub credential",
            ),
            (
                "r \"1//0gAbCdEfGhIjKlMnOpQr\"",
                "Google or GitHub credential",
            ),
            (
                "g ghs_abcdefghijabcdefghijabcdefghij123456",
                "Google or GitHub credential",
            ),
            ("p github_pat_11AB_cd", "Google or GitHub credential"),
            (
                r#"{"password":"hunter2"}"#,
                "value of a secret key that is not a scrub placeholder",
            ),
            (
                r#"{"input":"{\"refresh_token\":\"rt-1\"}"}"#,
                "value of a secret key that is not a scrub placeholder",
            ),
            (
                "Authorization: Bearer abcdefghijklmnop",
                "unscrubbed `Bearer` token",
            ),
            (
                "token dmcp_abc",
                "`dmcp_` token other than the MCP placeholder",
            ),
            (
                "id 0190c3a1-2b3c-7d4e-8f50-123456789abc",
                "UUID that is not a scrub placeholder",
            ),
            (
                "Fable limit · resets Dec 7 at 11am (Europe/Berlin).",
                "reset time or time zone of a limit notice",
            ),
            (
                "Fable limit · resets LOCAL-TIME (Europe/Berlin).",
                "reset time or time zone of a limit notice",
            ),
            (
                "5-hour limit reached · resets 3pm",
                "reset time or time zone of a limit notice",
            ),
        ] {
            let found = rules(text);
            assert!(
                found.iter().any(|r| r.starts_with(rule)),
                "{text:?} → {found:?}"
            );
        }
    }

    #[test]
    fn spec_08_vector_ids_pass_and_other_uuids_fail() {
        assert!(rules("\"chain_id\": \"01937a2e-0000-7000-8000-000000000001\"\n").is_empty());
        for other in [
            "01937a2e-0000-7000-8000-00000000000a",
            "01937a2e-1234-7000-8000-000000000001",
            "01937a2f-0000-7000-8000-000000000001",
            "0193b1c4-5e6f-7a8b-9c0d-1e2f3a4b5c6d",
        ] {
            let found = rules(&format!("{other}\n"));
            assert!(
                found
                    .iter()
                    .any(|r| r.starts_with("UUID that is not a scrub placeholder")),
                "{other} → {found:?}"
            );
        }
    }

    #[test]
    fn scrubbed_output_passes() {
        let text = format!(
            "Bearer {MCP_PLACEHOLDER}\nBearer REDACTED-TOKEN-12\nuser@example.invalid\n\
             00000000-0000-7000-8000-000000000001 /HOME/x /TMP/y task-17 disk-free iVBORw0+eyJh \
             dmcp_*** Bearer short ghp_short myya29.x\n\
             {{\"token\":\"{MCP_PLACEHOLDER}\",\"password\":\"REDACTED-TOKEN-3\",\"cookie\":\"\",\
             \"authorization\":\"Bearer REDACTED-TOKEN-1\",\"x-api-key\":\"REDACTED\",\
             \"input_tokens\":\"5\"}}\n\
             limit · resets LOCAL-TIME (TIME-ZONE). limit reached · resets LOCAL-TIME\n\
             the window resets daily (UTC)\n"
        );
        assert!(rules(&text).is_empty(), "{:?}", rules(&text));
    }

    #[test]
    fn mcp_placeholder_after_bearer_passes_and_other_dmcp_tokens_fail() {
        assert!(rules(&format!("Bearer {MCP_PLACEHOLDER}")).is_empty());
        let other = format!("Bearer {}B", &MCP_PLACEHOLDER[..MCP_PLACEHOLDER.len() - 1]);
        let found = rules(&other);
        assert!(found.iter().any(|r| r.contains("Bearer")), "{found:?}");
        assert!(found.iter().any(|r| r.contains("dmcp_")), "{found:?}");
        assert!(!rules(&format!("x {MCP_PLACEHOLDER}A")).is_empty());
    }

    #[test]
    fn secret_header_lines_are_checked() {
        let found = check_text("f", "X-Api-Key: opaqueValue1234567890abcdef\n", None);
        assert_eq!(found.len(), 1, "{found:?}");
        assert_eq!(found[0].line, 1);
        assert_eq!(found[0].column, 12);
        assert_eq!(
            found[0].rule,
            "value of a secret key that is not a scrub placeholder"
        );
        for clean in [
            "Authorization: Bearer REDACTED-TOKEN-1\n",
            "X-Api-Key: REDACTED-TOKEN-2\n",
            "Cookie: REDACTED\n",
        ] {
            assert!(check_text("f", clean, None).is_empty(), "{clean}");
        }
    }

    #[test]
    fn a_secret_value_on_the_line_after_its_key_is_found() {
        let text = "{\n  \"password\":\n    \"hunter2-real-pass\"\n}\n";
        let found = check_text("f", text, None);
        assert_eq!(found.len(), 1, "{found:?}");
        assert_eq!((found[0].line, found[0].column), (3, 6));
        assert!(!found[0].to_string().contains("hunter2"));
    }

    #[test]
    fn scrubbed_header_and_multi_line_inputs_pass() {
        use crate::fixtures::scrub::{ScrubContext, scrub_fixture};
        for raw in [
            "X-Api-Key: opaqueValue1234567890abcdef\n",
            "{\n  \"password\":\n    \"hunter2-real-pass\"\n}\n",
        ] {
            let files = vec![("f.jsonl".to_string(), raw.to_string())];
            let scrubbed = scrub_fixture(&files, &ScrubContext::default())
                .unwrap()
                .remove(0)
                .1;
            let found = check_text("f", &scrubbed, None);
            assert!(found.is_empty(), "{scrubbed:?}: {found:?}");
            for finding in check_text("f", raw, None) {
                let shown = finding.to_string();
                assert!(
                    !shown.contains("opaqueValue") && !shown.contains("hunter2"),
                    "{shown}"
                );
            }
        }
    }

    #[test]
    fn line_index_positions() {
        let index = LineIndex::new("ab\ncdé\nf");
        assert_eq!(index.position(0), (1, 1));
        assert_eq!(index.position(1), (1, 2));
        assert_eq!(index.position(3), (2, 1));
        assert_eq!(index.position(8), (3, 1));
        assert_eq!(index.position(5), (2, 3));
    }

    #[test]
    fn local_user_is_detected_on_local_runs_only() {
        let text = "owner someone wrote this";
        assert_eq!(check_text("f", text, Some("someone")).len(), 1);
        assert!(check_text("f", text, None).is_empty());
        assert!(check_text("f", "someones", Some("someone")).is_empty());
        assert!(check_text("f", text, Some("s")).is_empty());
    }

    #[test]
    fn findings_name_the_position_not_the_secret() {
        let found = check_text(
            "crates/x/testdata/probes/c/P/a.jsonl",
            "ab sk-secretvalue",
            None,
        );
        assert_eq!(found.len(), 1);
        let text = found[0].to_string();
        assert_eq!(
            text,
            "crates/x/testdata/probes/c/P/a.jsonl:1:4: API key prefix `sk-`"
        );
        assert!(!text.contains("secretvalue"));
    }

    const META: &str = r#"
probe = "PC-1"
cli = "claude"
cli_version = "2.1.332"
captured_on = "2026-12-01"
recipe_sha256 = "00"
synthetic = false
source = ""
scrub_version = 2
"#;

    #[test]
    fn complete_meta_passes() {
        assert!(check_meta("meta.toml", META).is_empty());
        let golden = META.replace("probe = \"PC-1\"", "golden = \"two_tools\"");
        assert!(check_meta("meta.toml", &golden).is_empty());
    }

    #[test]
    fn missing_meta_keys_are_detected() {
        for key in [
            "probe",
            "cli",
            "cli_version",
            "captured_on",
            "recipe_sha256",
            "synthetic",
            "source",
            "scrub_version",
        ] {
            let text: String = META
                .lines()
                .filter(|l| !l.starts_with(&format!("{key} =")))
                .map(|l| format!("{l}\n"))
                .collect();
            let found = check_meta("meta.toml", &text);
            assert!(
                found.iter().any(|f| f.rule.contains(&format!("`{key}`"))),
                "{key}: {found:?}"
            );
        }
    }

    #[test]
    fn wrong_types_stale_scrub_and_unsourced_synthetic_fixtures_fail() {
        let wrong = META.replace("synthetic = false", "synthetic = \"no\"");
        assert!(
            check_meta("m", &wrong)[0]
                .rule
                .contains("`synthetic` must be a bool")
        );
        let stale = META.replace("scrub_version = 2", "scrub_version = 1");
        assert!(check_meta("m", &stale)[0].rule.contains("re-run"));
        let synthetic = META.replace("synthetic = false", "synthetic = true");
        assert!(check_meta("m", &synthetic)[0].rule.contains("source"));
        let sourced = synthetic.replace("source = \"\"", "source = \"research: claude Q2c\"");
        assert!(check_meta("m", &sourced).is_empty());
        assert!(
            check_meta("m", "probe = ")[0]
                .rule
                .starts_with("not valid TOML")
        );
        assert_eq!(
            check_meta("m", "probe = ")[0]
                .to_string()
                .split(": ")
                .next(),
            Some("m")
        );
    }
}
