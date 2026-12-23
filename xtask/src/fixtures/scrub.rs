//! The deterministic, idempotent fixture scrubber of spec 11 §9.
//!
//! All files of one fixture directory are scrubbed together with one [`ScrubState`], so a value that
//! appears in several files gets the same replacement everywhere. Files are processed in path order.
//! The rules, applied in this order to each file:
//!
//! | # | finds | replaced by |
//! |---|---|---|
//! | 0 | the `authorization` value `REDACTED` of a probe-server log line for a request that authenticated (`"dir":"c2s"`, `"auth":"valid"`) | `Bearer ` and the MCP placeholder (spec 16 §13; the server never writes the token, spec 11 §3.2) |
//! | 1 | `Bearer <token>` | `dmcp_` + 43 `A` for a `dmcp_` token, else `REDACTED-TOKEN-<n>` (also for the runner's own `Bearer REDACTED`) |
//! | 2 | values of the secret keys of [`SECRET_KEYS`] (`authorization`, `x-api-key`, `token`, `password`, `secret`, `access_token`, `refresh_token`, `client_id`, `code_verifier`, `cookie`, …) in JSON (`"key": "v"`), in JSON embedded as an escaped string (`\"key\":\"v\"`, as stream-json output carries tool input) and in header lines (`key: v`) | `REDACTED-TOKEN-<n>`; a `dmcp_…` value becomes the MCP placeholder (a `Bearer …` value was already handled by rule 1) |
//! | 3 | API keys `sk-…`, JWTs `eyJ…`, Google OAuth access tokens `ya29.…`, Google API keys `AIza…`, Google refresh tokens `1//0…`, GitHub tokens `ghp_`/`gho_`/`ghu_`/`ghs_`/`ghr_…` and `github_pat_…`, bare `dmcp_…` tokens | `REDACTED-TOKEN-<n>`; the MCP placeholder |
//! | 4 | values of account, organisation, user and plan id keys (plain and escaped JSON) | `ACCOUNT-<n>` |
//! | 5 | values of session, conversation, thread and request id keys (plain and escaped JSON, and `Mcp-Session-Id` headers) | a placeholder UUID |
//! | 6 | every other UUID | `00000000-0000-7000-8000-<12-digit counter>` |
//! | 7 | home and temp paths (`/Users/<name>`, `/home/<name>`, `/var/folders/…/T`, `/tmp`), also the home path as Claude writes it into the name of a project directory (`-Users-<name>…`, also after `-private` or `-System-Volumes-Data`): this machine's home whole, any other up to the first dash of the name | `/HOME`, `-HOME`, `/TMP` |
//! | 8 | e-mail addresses outside `example.invalid` | `user@example.invalid` |
//! | 9 | the dev machine's host names | `HOST-<n>` |
//! | 10 | RFC 3339 timestamps with a zone, and 10/13-digit epoch values of timestamp keys (JSON `"key": n`, and TOML `key = n` at the start of a line) | rebased so the earliest becomes `2026-01-01T00:00:00Z`, deltas kept |
//! | 11 | the local reset time and the time-zone name of a vendor limit notice (`… limit · resets Dec 7 at 11am (Area/City)`, also `reset at …` and a notice without a zone): with the UTC stamps of the capture they would give the owner's UTC offset | `LOCAL-TIME` and `TIME-ZONE` |
//!
//! Model names, token counts, utilisation values, status strings and field names are kept: they are
//! what the replay tests check. Every replacement is itself left alone by every rule, and the counters
//! continue after the highest placeholder already present, so scrubbing twice equals scrubbing once.
//!
//! Rule 9 runs as one regex per fixture ([`HostMatcher`]): the scrubber's own placeholders come first
//! as protected alternatives, then the host names, longest first. A host name such as `user`,
//! `example`, `token`, `home` or `7000` therefore never rewrites a placeholder of an earlier rule
//! (`user@example.invalid`, `REDACTED-TOKEN-1`, `/HOME`, a placeholder UUID), and `host.local` and
//! `host` are replaced in one pass, so the output never holds `HOST-2-1`. When that regex cannot be
//! built (it is over [`HOST_PATTERN_SIZE_LIMIT`]), scrubbing fails: a fixture is never written with
//! the dev machine's host names left in it.

use std::collections::HashMap;
use std::sync::LazyLock;

use anyhow::Context as _;
use regex::{Captures, Regex, RegexBuilder};

/// Bumped whenever a rule changes; written into each fixture's `meta.toml` as `scrub_version`.
pub const SCRUB_VERSION: i64 = 2;

/// The fixed MCP bearer placeholder: `dmcp_` followed by 43 `A` (well-formed for spec 16's
/// `hash_presented`; it decodes to 32 zero bytes).
pub const MCP_PLACEHOLDER: &str = "dmcp_AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA";

/// The replacement for every e-mail address.
pub const EMAIL_PLACEHOLDER: &str = "user@example.invalid";

/// The instant the earliest timestamp of a fixture is moved to: 2026-01-01T00:00:00Z, in seconds.
pub const REBASE_EPOCH_SECONDS: i64 = 1_767_225_600;

/// Keys whose string values are secrets (rule 2), as a regex alternation matched case-insensitively
/// against the whole key (so `accessToken` matches `accesstoken`, and `input_tokens` matches nothing).
/// `fixtures check` uses the same list to find a secret value that escaped the scrubber.
pub const SECRET_KEYS: &str = "authorization|proxy-authorization|x-api-key|api-key|api_key|apikey|\
     x-auth-token|auth_token|authtoken|token|access_token|accesstoken|refresh_token|refreshtoken|\
     id_token|idtoken|client_id|clientid|client_secret|clientsecret|session_token|sessiontoken|\
     oauth_token|oauthtoken|code_verifier|codeverifier|password|passwd|secret|private_key|privatekey|\
     cookie|set-cookie|x-goog-api-key";

/// Credential shapes recognised anywhere in the text (rule 3, after `sk-` and `eyJ`): Google OAuth
/// access tokens, Google API keys, Google OAuth refresh tokens, GitHub tokens. Group 1 is the
/// boundary before the token, group 2 the token. `fixtures check` reports the same shapes.
pub const VENDOR_TOKEN_PATTERN: &str = r"(^|[^A-Za-z0-9_])(ya29\.[A-Za-z0-9_-]+|AIza[0-9A-Za-z_-]{35}|1//0[0-9A-Za-z_-]{16,}|gh[pousr]_[A-Za-z0-9]{36,}|github_pat_[A-Za-z0-9_]+)";

/// Keys whose values identify an account, organisation, user or plan (rule 4).
const ACCOUNT_KEYS: &str = "account_id|accountid|account_uuid|accountuuid|org_id|orgid|\
     organization_id|organizationid|organization_uuid|organizationuuid|user_id|userid|plan_id|planid|\
     chatgpt_account_id|chatgptaccountid|chatgpt_user_id|chatgptuserid";

/// Keys whose values are session-like ids (rule 5).
const SESSION_KEYS: &str = "session_id|sessionid|conversation_id|conversationid|thread_id|threadid|\
     request_id|requestid|mcp-session-id";

/// Keys whose 10-digit (seconds) or 13-digit (milliseconds) integer values are timestamps (rule 10).
const TIME_KEYS: &str = "timestamp|ts|time|created|created_at|createdat|updated_at|updatedat|\
     started_at|startedat|ended_at|endedat|resetsat|resets_at|resetat|reset_at|expires_at|expiresat|\
     captured_at|capturedat|t_ms|at_ms|mtime_ms|spawned_at_ms";

/// A JSON string value: `"…"` with backslash escapes.
const JSON_STRING: &str = r#""((?:[^"\\]|\\.)*)""#;

/// `"key": "value"` for one of `keys`; group 1 is everything before the value's opening quote, group 2
/// the value.
pub fn json_pair(keys: &str) -> String {
    format!(r#"("(?i:{keys})"\s*:\s*){JSON_STRING}"#)
}

/// The same pair inside a JSON document that is itself embedded as a string (`\"key\":\"value\"`,
/// as stream-json output carries tool input): group 1 is everything before the value's escaped
/// opening quote, group 2 the value (escape sequences of the inner document, `\\x`, included).
pub fn escaped_json_pair(keys: &str) -> String {
    format!(r#"(\\"(?i:{keys})\\"\s*:\s*)\\"((?:[^"\\]|\\\\.)*)\\""#)
}

/// A vendor limit notice's reset time and time-zone name (rule 11), as Claude 2.1.332 prints it in the CLI's own
/// `assistant` line and in the `result`: `You've hit your Fable limit · resets Dec 7 at 11am (Area/City). Switch to …`.
/// The verb (`resets`, or `reset at`; not the noun `reset`) must follow the word `limit` within 40 characters, so a
/// `resets` elsewhere is left alone. Group 1 is everything up to the reset time. With a zone, group 2 is the local
/// reset time (it may hold commas, and a period only before a digit) and group 3 what the parentheses after it hold.
/// Without one, the reset time is the rest of the match, up to `(`, `)`, `.`, `,`, `;`, a quote, a backslash or the
/// end of the line. An escape of JSON (`\u00b7`) counts as one character. Neither time has an upper bound, so the
/// placeholders, which match again, give the same text: the rule is idempotent. `fixtures check` uses the same
/// pattern.
pub const LIMIT_NOTICE_PATTERN: &str = r#"(?i)(\blimit\b(?:[^"\\\r\n]|\\u[0-9A-Fa-f]{4}){0,40}?\breset(?:s|\s+at)\s+)(?:((?:[^()"\\\r\n.]|\.[0-9]|\\u[0-9A-Fa-f]{4})+?)\s*\(((?:[^()"\\\r\n]|\\u[0-9A-Fa-f]{4})+)\)|(?:[^()"\\\r\n.,;]|\\u[0-9A-Fa-f]{4})+)"#;

/// What rule 11 writes for the local reset time of a limit notice.
pub const NOTICE_TIME_PLACEHOLDER: &str = "LOCAL-TIME";

/// What rule 11 writes for the time-zone name of a limit notice.
pub const NOTICE_ZONE_PLACEHOLDER: &str = "TIME-ZONE";

/// A UUID in any case.
pub const UUID_PATTERN: &str =
    r"\b[0-9A-Fa-f]{8}-[0-9A-Fa-f]{4}-[0-9A-Fa-f]{4}-[0-9A-Fa-f]{4}-[0-9A-Fa-f]{12}\b";

/// A placeholder UUID produced by the scrubber.
pub const UUID_PLACEHOLDER_PATTERN: &str = r"^00000000-0000-7000-8000-[0-9]{12}$";

#[allow(clippy::expect_used)] // constant patterns; every one is exercised by the unit tests
fn re(pattern: &str) -> Regex {
    Regex::new(pattern).expect("scrub patterns are valid regexes")
}

static BEARER: LazyLock<Regex> = LazyLock::new(|| re(r"(?i)\b(bearer)(\s+)([A-Za-z0-9._~+/=-]+)"));
static SECRET_JSON: LazyLock<Regex> = LazyLock::new(|| re(&json_pair(SECRET_KEYS)));
static SECRET_JSON_ESCAPED: LazyLock<Regex> = LazyLock::new(|| re(&escaped_json_pair(SECRET_KEYS)));
/// A header line `key: value` for one of the [`SECRET_KEYS`] (rule 2): group 1 is everything before
/// the value, group 2 the value. `fixtures check` uses the same pattern, so the two cannot drift.
pub fn secret_header_pattern() -> String {
    format!(r"(?m)^([ \t]*(?i:{SECRET_KEYS})[ \t]*:[ \t]*)([^\r\n]*[^\s])")
}

static SECRET_HEADER: LazyLock<Regex> = LazyLock::new(|| re(&secret_header_pattern()));
static SK_KEY: LazyLock<Regex> = LazyLock::new(|| re(r"(^|[^A-Za-z0-9])(sk-[A-Za-z0-9_-]*)"));
static JWT: LazyLock<Regex> =
    LazyLock::new(|| re(r"(^|[^A-Za-z0-9+/=_-])(eyJ[A-Za-z0-9_-]*(?:\.[A-Za-z0-9_-]+){0,2})"));
static VENDOR_TOKEN: LazyLock<Regex> = LazyLock::new(|| re(VENDOR_TOKEN_PATTERN));
static DMCP: LazyLock<Regex> = LazyLock::new(|| re(r"\bdmcp_[A-Za-z0-9_-]+"));
static ACCOUNT_JSON: LazyLock<Regex> = LazyLock::new(|| re(&json_pair(ACCOUNT_KEYS)));
static ACCOUNT_JSON_ESCAPED: LazyLock<Regex> =
    LazyLock::new(|| re(&escaped_json_pair(ACCOUNT_KEYS)));
static SESSION_JSON: LazyLock<Regex> = LazyLock::new(|| re(&json_pair(SESSION_KEYS)));
static SESSION_JSON_ESCAPED: LazyLock<Regex> =
    LazyLock::new(|| re(&escaped_json_pair(SESSION_KEYS)));
static SESSION_HEADER: LazyLock<Regex> =
    LazyLock::new(|| re(r"(?m)^([ \t]*(?i:mcp-session-id)[ \t]*:[ \t]*)([^\r\n]*[^\s])"));
static UUID: LazyLock<Regex> = LazyLock::new(|| re(UUID_PATTERN));
static UUID_PLACEHOLDER: LazyLock<Regex> = LazyLock::new(|| re(UUID_PLACEHOLDER_PATTERN));
static HOME_PATH: LazyLock<Regex> = LazyLock::new(|| re(r#"/(?:Users|home)/[^/\s"'<>`]+"#));
/// What may come before the home in such a name: macOS has several spellings of the same directory.
const DIR_NAME_PREFIX: &str = "(?:-System-Volumes-Data|-private)?";

/// What may come before such a name: not a letter, a digit or a dash (`x-Users-y`, `--home-dir`), except as the end of
/// an escape.
const DIR_NAME_START: &str = r"^|[^A-Za-z0-9-]|\\[nrt]|%2[Ff]|\\u002[Ff]";

/// A home path as Claude writes it into the name of a project directory, up to the first dash of the login name.
/// Group 1 is what comes before it. `-home-…` counts only where a path or a string begins: it can be a flag.
pub static HOME_IN_DIR_NAME: LazyLock<Regex> = LazyLock::new(|| {
    let path_start = r#"[/"'`]|%2[Ff]|\\u002[Ff]"#;
    re(&format!(
        r"(?m)({DIR_NAME_START}){DIR_NAME_PREFIX}-Users--*[A-Za-z0-9]+|(?m)({path_start}){DIR_NAME_PREFIX}-home--*[A-Za-z0-9]+"
    ))
});
static TEMP_PATH: LazyLock<Regex> = LazyLock::new(|| {
    re(r#"(?:/private)?/var/folders/[^/\s"'<>`]+/[^/\s"'<>`]+/T\b|(?:/private)?/tmp\b"#)
});
static EMAIL: LazyLock<Regex> =
    LazyLock::new(|| re(r"[A-Za-z0-9._%+-]+@([A-Za-z0-9-]+(?:\.[A-Za-z0-9-]+)*\.[A-Za-z]{2,})"));
static RFC3339: LazyLock<Regex> = LazyLock::new(|| {
    re(
        r"\b([0-9]{4})-([0-9]{2})-([0-9]{2})([Tt ])([0-9]{2}):([0-9]{2}):([0-9]{2})(\.[0-9]{1,9})?(Z|z|[+-][0-9]{2}:[0-9]{2})",
    )
});
static EPOCH_JSON: LazyLock<Regex> = LazyLock::new(|| {
    re(&format!(
        r#"(?m)("(?i:{TIME_KEYS})"\s*:\s*|^(?i:{TIME_KEYS}) = )([0-9]{{13}}|[0-9]{{10}})\b"#
    ))
});
static TOKEN_PLACEHOLDER: LazyLock<Regex> = LazyLock::new(|| re(r"REDACTED-TOKEN-([0-9]+)"));
static ACCOUNT_PLACEHOLDER: LazyLock<Regex> = LazyLock::new(|| re(r"ACCOUNT-([0-9]+)"));
static HOST_PLACEHOLDER: LazyLock<Regex> = LazyLock::new(|| re(r"HOST-([0-9]+)"));
static UUID_COUNTER: LazyLock<Regex> = LazyLock::new(|| re(r"00000000-0000-7000-8000-([0-9]{12})"));
static LIMIT_NOTICE: LazyLock<Regex> = LazyLock::new(|| re(LIMIT_NOTICE_PATTERN));

/// What the scrubber knows about the machine the capture was made on.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ScrubContext {
    /// Host names of the dev machine (for example the output of `hostname`), replaced by `HOST-<n>`.
    pub host_names: Vec<String>,
    /// The home directory of the dev machine, as given and resolved, for its form in the names of project directories.
    pub homes: Vec<String>,
}

/// One numbered placeholder family: a counter and the value → placeholder map.
#[derive(Debug, Clone, Default)]
struct Family {
    next: u64,
    map: HashMap<String, String>,
}

impl Family {
    fn get(&mut self, raw: &str, make: impl Fn(u64) -> String) -> String {
        if let Some(found) = self.map.get(raw) {
            return found.clone();
        }
        self.next += 1;
        let placeholder = make(self.next);
        self.map.insert(raw.to_string(), placeholder.clone());
        placeholder
    }
}

/// Per-fixture scrub state: placeholder numbering and the timestamp rebase offset.
#[derive(Debug, Clone, Default)]
pub struct ScrubState {
    uuids: Family,
    tokens: Family,
    accounts: Family,
    hosts: Family,
    /// Nanoseconds to add to every timestamp, or `None` when the fixture has none.
    shift_ns: Option<i128>,
}

impl ScrubState {
    /// Prepares the state for one fixture: counters continue after the highest placeholder present
    /// in `texts`, and the rebase offset moves their earliest timestamp to 2026-01-01T00:00:00Z.
    pub fn for_fixture<'a>(texts: impl IntoIterator<Item = &'a str> + Clone) -> Self {
        let max = |re: &Regex| {
            texts
                .clone()
                .into_iter()
                .flat_map(|t| re.captures_iter(t).filter_map(|c| c[1].parse::<u64>().ok()))
                .max()
                .unwrap_or(0)
        };
        let earliest = texts.clone().into_iter().flat_map(timestamps_ns).min();
        Self {
            uuids: Family {
                next: max(&UUID_COUNTER),
                ..Family::default()
            },
            tokens: Family {
                next: max(&TOKEN_PLACEHOLDER),
                ..Family::default()
            },
            accounts: Family {
                next: max(&ACCOUNT_PLACEHOLDER),
                ..Family::default()
            },
            hosts: Family {
                next: max(&HOST_PLACEHOLDER),
                ..Family::default()
            },
            shift_ns: earliest.map(|t| i128::from(REBASE_EPOCH_SECONDS) * NANOS - t),
        }
    }

    fn token(&mut self, raw: &str) -> String {
        if is_token_placeholder(raw) || raw == "REDACTED" {
            return raw.to_string();
        }
        self.tokens.get(raw, |n| format!("REDACTED-TOKEN-{n}"))
    }

    fn uuid(&mut self, raw: &str) -> String {
        if UUID_PLACEHOLDER.is_match(raw) {
            return raw.to_string();
        }
        let key = if UUID.is_match(raw) {
            raw.to_ascii_lowercase()
        } else {
            raw.to_string()
        };
        self.uuids
            .get(&key, |n| format!("00000000-0000-7000-8000-{n:012}"))
    }

    fn account(&mut self, raw: &str) -> String {
        if is_numbered(raw, "ACCOUNT-") {
            return raw.to_string();
        }
        self.accounts.get(raw, |n| format!("ACCOUNT-{n}"))
    }

    fn host(&mut self, raw: &str) -> String {
        if is_numbered(raw, "HOST-") {
            return raw.to_string();
        }
        self.hosts
            .get(&raw.to_ascii_lowercase(), |n| format!("HOST-{n}"))
    }
}

/// Whether `value` is `REDACTED-TOKEN-<n>`.
pub fn is_token_placeholder(value: &str) -> bool {
    is_numbered(value, "REDACTED-TOKEN-")
}

fn is_numbered(value: &str, prefix: &str) -> bool {
    value
        .strip_prefix(prefix)
        .is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
}

/// The scrubber's own placeholders, which rule 9 must never rewrite (case-insensitive like the host
/// names; `REDACTED-TOKEN-<n>` before `REDACTED`).
const PROTECTED_PLACEHOLDERS: &str = r"HOST-[0-9]+|REDACTED-TOKEN-[0-9]+|REDACTED|ACCOUNT-[0-9]+|00000000-0000-7000-8000-[0-9]{12}|dmcp_A{43}|user@example\.invalid|/HOME\b|(?-i:-HOME)\b|/TMP\b|LOCAL-TIME\b|TIME-ZONE\b";

/// The compiled-size limit of rule 9's regex, in bytes. Two host names of the longest form
/// `hostname` prints (255 and 63 characters) compile to about 85 KB, so real names fit with room
/// to spare; the limit is explicit so that the failure it causes is deterministic.
pub const HOST_PATTERN_SIZE_LIMIT: usize = 256 * 1024;

/// Rule 9's single regex for one [`ScrubContext`]: protected placeholders (group `keep`) first,
/// then the host names longest first (group `host`), all case-insensitive.
#[derive(Debug, Clone)]
pub struct HostMatcher {
    re: Option<Regex>,
    /// This machine's home in the name of a project directory.
    homes: Vec<Regex>,
}

impl HostMatcher {
    /// Builds the matcher; names shorter than two characters are ignored, and with no name left the
    /// rule does nothing.
    ///
    /// # Errors
    ///
    /// When the regex cannot be built, for example because the host names make it larger than
    /// [`HOST_PATTERN_SIZE_LIMIT`]. Scrubbing without the rule would leave the host names in the
    /// fixture, so the caller must not write anything.
    pub fn new(ctx: &ScrubContext) -> anyhow::Result<Self> {
        let mut names: Vec<&str> = ctx
            .host_names
            .iter()
            .map(String::as_str)
            .filter(|n| n.len() >= 2)
            .collect();
        names.sort_by(|a, b| b.len().cmp(&a.len()).then(a.cmp(b)));
        names.dedup();
        let mut homes = Vec::new();
        for home in &ctx.homes {
            let home = home.trim_end_matches('/');
            let home = home
                .strip_prefix("/System/Volumes/Data")
                .or_else(|| home.strip_prefix("/private"))
                .unwrap_or(home);
            // A home of one component (`/root`) has no login name in it, and its form is an ordinary word.
            if home.matches('/').count() < 2 {
                continue;
            }
            let name = crate::probes::canary::project_name(std::path::Path::new(home));
            let pattern = format!(
                r"(?m)(?P<start>{DIR_NAME_START}){DIR_NAME_PREFIX}{}(?P<end>[^A-Za-z0-9]|$)",
                regex::escape(&name)
            );
            homes.push(Regex::new(&pattern).context("cannot build the home scrub rule (rule 7)")?);
        }
        if names.is_empty() {
            return Ok(Self { re: None, homes });
        }
        let hosts: Vec<String> = names.iter().map(|n| regex::escape(n)).collect();
        let pattern = format!(
            r"(?i)(?P<keep>{PROTECTED_PLACEHOLDERS})|\b(?P<host>{})\b",
            hosts.join("|")
        );
        // The names themselves stay out of the message: they are what this rule hides.
        let re = RegexBuilder::new(&pattern)
            .size_limit(HOST_PATTERN_SIZE_LIMIT)
            .build()
            .with_context(|| {
                format!(
                    "cannot build the host-name scrub rule (rule 9) for {} host name(s) of up to {} \
                     characters; refusing to scrub without it, so nothing is written",
                    names.len(),
                    names.iter().map(|n| n.chars().count()).max().unwrap_or(0)
                )
            })?;
        Ok(Self {
            re: Some(re),
            homes,
        })
    }

    /// Replaces this machine's home in the names of project directories (rule 7), whole: [`HOME_IN_DIR_NAME`] cannot
    /// know where a login name with a dot or a dash ends.
    fn replace_home_dir_name(&self, text: &str) -> String {
        self.homes.iter().fold(text.to_string(), |text, re| {
            re.replace_all(&text, "${start}-HOME${end}").into_owned()
        })
    }

    /// Replaces every host name of `text` that is not part of a placeholder.
    fn apply(&self, text: &str, state: &mut ScrubState) -> String {
        match &self.re {
            None => text.to_string(),
            Some(re) => re
                .replace_all(text, |c: &Captures<'_>| match c.name("host") {
                    Some(host) => state.host(host.as_str()),
                    None => c[0].to_string(),
                })
                .into_owned(),
        }
    }
}

/// Scrubs every file of one fixture. `files` are `(relative path, text)` pairs; the result keeps the
/// paths and is sorted by path.
///
/// # Errors
///
/// When rule 9's matcher cannot be built ([`HostMatcher::new`]); no text is scrubbed then.
pub fn scrub_fixture(
    files: &[(String, String)],
    ctx: &ScrubContext,
) -> anyhow::Result<Vec<(String, String)>> {
    Ok(scrub_fixture_with(files, &HostMatcher::new(ctx)?))
}

/// [`scrub_fixture`] with rule 9's matcher built once by the caller, for example once for every fixture of the
/// workspace (`fixtures scrub` without arguments).
pub fn scrub_fixture_with(
    files: &[(String, String)],
    hosts: &HostMatcher,
) -> Vec<(String, String)> {
    let mut sorted: Vec<&(String, String)> = files.iter().collect();
    sorted.sort_by(|a, b| a.0.cmp(&b.0));
    let mut state = ScrubState::for_fixture(sorted.iter().map(|(_, text)| text.as_str()));
    sorted
        .into_iter()
        .map(|(path, text)| (path.clone(), scrub_with_hosts(text, &mut state, hosts)))
        .collect()
}

/// Applies every rule to one text.
///
/// # Errors
///
/// When rule 9's matcher cannot be built ([`HostMatcher::new`]).
pub fn scrub_text(
    text: &str,
    state: &mut ScrubState,
    ctx: &ScrubContext,
) -> anyhow::Result<String> {
    Ok(scrub_with_hosts(text, state, &HostMatcher::new(ctx)?))
}

/// [`scrub_text`] with rule 9's matcher built once per fixture.
fn scrub_with_hosts(text: &str, state: &mut ScrubState, hosts: &HostMatcher) -> String {
    // 0. Requests of a probe-server log that authenticated.
    let text = restore_mcp_bearers(text);
    // 1. Bearer tokens.
    let text = BEARER.replace_all(&text, |c: &Captures<'_>| {
        let token = &c[3];
        let new = if token.starts_with("dmcp_") {
            MCP_PLACEHOLDER.to_string()
        } else if token == "REDACTED" {
            // The runner's stand-in for its own token (`turn-files/mcp.json`). `fixtures check` takes
            // only numbered placeholders after `Bearer `.
            state.tokens.get(token, |n| format!("REDACTED-TOKEN-{n}"))
        } else {
            state.token(token)
        };
        format!("{}{}{new}", &c[1], &c[2])
    });
    // 2. Secret keys (JSON values, escaped-JSON values and header lines).
    let secret = |state: &mut ScrubState, value: &str| {
        let starts_with_bearer = value
            .get(..7)
            .is_some_and(|p| p.eq_ignore_ascii_case("bearer "));
        if starts_with_bearer {
            value.to_string()
        } else if value.starts_with("dmcp_") {
            MCP_PLACEHOLDER.to_string()
        } else {
            state.token(value)
        }
    };
    let text = SECRET_JSON.replace_all(&text, |c: &Captures<'_>| {
        format!("{}\"{}\"", &c[1], secret(state, &c[2]))
    });
    let text = SECRET_JSON_ESCAPED.replace_all(&text, |c: &Captures<'_>| {
        format!(r#"{}\"{}\""#, &c[1], secret(state, &c[2]))
    });
    let text = SECRET_HEADER.replace_all(&text, |c: &Captures<'_>| {
        format!("{}{}", &c[1], secret(state, &c[2]))
    });
    // 3. API keys, JWTs, Google and GitHub tokens, bare MCP tokens.
    let text = SK_KEY.replace_all(&text, |c: &Captures<'_>| {
        format!("{}{}", &c[1], state.token(&c[2]))
    });
    let text = JWT.replace_all(&text, |c: &Captures<'_>| {
        format!("{}{}", &c[1], state.token(&c[2]))
    });
    let text = VENDOR_TOKEN.replace_all(&text, |c: &Captures<'_>| {
        format!("{}{}", &c[1], state.token(&c[2]))
    });
    let text = DMCP.replace_all(&text, MCP_PLACEHOLDER);
    // 4. Account, organisation, user and plan ids.
    let text = ACCOUNT_JSON.replace_all(&text, |c: &Captures<'_>| {
        format!("{}\"{}\"", &c[1], state.account(&c[2]))
    });
    let text = ACCOUNT_JSON_ESCAPED.replace_all(&text, |c: &Captures<'_>| {
        format!(r#"{}\"{}\""#, &c[1], state.account(&c[2]))
    });
    // 5. Session-like ids.
    let text = SESSION_JSON.replace_all(&text, |c: &Captures<'_>| {
        format!("{}\"{}\"", &c[1], state.uuid(&c[2]))
    });
    let text = SESSION_JSON_ESCAPED.replace_all(&text, |c: &Captures<'_>| {
        format!(r#"{}\"{}\""#, &c[1], state.uuid(&c[2]))
    });
    let text = SESSION_HEADER.replace_all(&text, |c: &Captures<'_>| {
        format!("{}{}", &c[1], state.uuid(&c[2]))
    });
    // 6. Every other UUID.
    let text = UUID.replace_all(&text, |c: &Captures<'_>| state.uuid(&c[0]));
    // 7. Home and temp paths.
    let text = HOME_PATH.replace_all(&text, "/HOME");
    let text = hosts.replace_home_dir_name(&text);
    let text = HOME_IN_DIR_NAME.replace_all(&text, "${1}${2}-HOME");
    let text = TEMP_PATH.replace_all(&text, "/TMP");
    // 8. E-mail addresses.
    let text = EMAIL.replace_all(&text, |c: &Captures<'_>| {
        if is_example_invalid(&c[1]) {
            c[0].to_string()
        } else {
            EMAIL_PLACEHOLDER.to_string()
        }
    });
    // 9. Host names of the dev machine, never inside a placeholder.
    let text = hosts.apply(&text, state);
    // 10. Timestamps.
    let text = match state.shift_ns {
        Some(shift) => rebase_timestamps(&text, shift),
        None => text,
    };
    // 11. The reset time and time zone of a limit notice.
    scrub_limit_notices(&text)
}

/// Rule 11: replaces the local reset time and the time-zone name of every limit notice ([`LIMIT_NOTICE_PATTERN`]).
/// The placeholders match the pattern again and give the same text, so the rule is idempotent.
pub fn scrub_limit_notices(text: &str) -> String {
    LIMIT_NOTICE
        .replace_all(text, |c: &Captures<'_>| {
            let zone = if c.get(3).is_some() {
                format!(" ({NOTICE_ZONE_PLACEHOLDER})")
            } else {
                String::new()
            };
            format!("{}{NOTICE_TIME_PLACEHOLDER}{zone}", &c[1])
        })
        .into_owned()
}

/// Rule 0: the probe server logs `REDACTED` instead of every `Authorization` value (spec 11 §3.2),
/// but a replayed MCP fixture must authenticate, so spec 16 §13 wants the placeholder bearer there.
/// Only a request line the server classified `valid` gets it: a missing, malformed or wrong bearer
/// stays `REDACTED` and is refused in the replay too.
fn restore_mcp_bearers(text: &str) -> String {
    const REDACTED_HEADER: &str = r#""authorization":"REDACTED""#;
    if !text.contains(REDACTED_HEADER) {
        return text.to_string();
    }
    text.split_inclusive('\n')
        .map(|line| {
            let valid_request = serde_json::from_str::<serde_json::Value>(line).is_ok_and(|v| {
                v["dir"] == "c2s"
                    && v["auth"] == "valid"
                    && v["headers"]["authorization"] == "REDACTED"
            });
            // The server writes `headers` before `body`, so the first hit is the header.
            if valid_request {
                line.replacen(
                    REDACTED_HEADER,
                    &format!(r#""authorization":"Bearer {MCP_PLACEHOLDER}""#),
                    1,
                )
            } else {
                line.to_string()
            }
        })
        .collect()
}

/// Whether an e-mail domain is `example.invalid` or one of its subdomains.
pub fn is_example_invalid(domain: &str) -> bool {
    let domain = domain.to_ascii_lowercase();
    domain == "example.invalid" || domain.ends_with(".example.invalid")
}

// ---- timestamps ----

const NANOS: i128 = 1_000_000_000;

/// Days since 1970-01-01 of a proleptic Gregorian date (H. Hinnant's `days_from_civil`).
fn days_from_civil(year: i64, month: i64, day: i64) -> i64 {
    let y = if month <= 2 { year - 1 } else { year };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let mp = (month + 9) % 12;
    let doy = (153 * mp + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// The date of a day number (inverse of [`days_from_civil`]).
fn civil_from_days(days: i64) -> (i64, i64, i64) {
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    (year, month, day)
}

/// A parsed RFC 3339 timestamp: its instant and how it was written.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Rfc3339 {
    ns: i128,
    separator: char,
    fraction_digits: usize,
}

fn parse_rfc3339(c: &Captures<'_>) -> Option<Rfc3339> {
    let num = |i: usize| c[i].parse::<i64>().ok();
    let (year, month, day) = (num(1)?, num(2)?, num(3)?);
    let (hour, minute, second) = (num(5)?, num(6)?, num(7)?);
    if !(1..=12).contains(&month) || hour > 23 || minute > 59 || second > 59 {
        return None;
    }
    let days = days_from_civil(year, month, day);
    if civil_from_days(days) != (year, month, day) {
        return None; // for example February 30
    }
    let fraction = c.get(8).map_or("", |m| &m.as_str()[1..]);
    let mut frac_ns: i128 = 0;
    for (i, digit) in fraction.bytes().enumerate() {
        let exp = u32::try_from(8 - i).ok()?;
        frac_ns += i128::from(digit - b'0') * 10_i128.pow(exp);
    }
    let zone = &c[9];
    let offset_s: i64 = if zone.eq_ignore_ascii_case("z") {
        0
    } else {
        let sign = if zone.starts_with('-') { -1 } else { 1 };
        let h: i64 = zone[1..3].parse().ok()?;
        let m: i64 = zone[4..6].parse().ok()?;
        sign * (h * 3600 + m * 60)
    };
    let seconds = days * 86_400 + hour * 3600 + minute * 60 + second - offset_s;
    Some(Rfc3339 {
        ns: i128::from(seconds) * NANOS + frac_ns,
        separator: c[4].chars().next().unwrap_or('T'),
        fraction_digits: fraction.len(),
    })
}

/// Formats an instant as RFC 3339 in UTC (`Z`), with the given separator and fraction digits
/// (truncated).
fn format_rfc3339(ns: i128, separator: char, fraction_digits: usize) -> String {
    let seconds = ns.div_euclid(NANOS);
    let frac = ns.rem_euclid(NANOS);
    let Ok(seconds) = i64::try_from(seconds) else {
        return String::new();
    };
    let (days, secs) = (seconds.div_euclid(86_400), seconds.rem_euclid(86_400));
    let (year, month, day) = civil_from_days(days);
    let mut out = format!(
        "{year:04}-{month:02}-{day:02}{separator}{:02}:{:02}:{:02}",
        secs / 3600,
        secs % 3600 / 60,
        secs % 60
    );
    if fraction_digits > 0 {
        let digits = format!("{frac:09}");
        out.push('.');
        out.push_str(&digits[..fraction_digits.min(9)]);
    }
    out.push('Z');
    out
}

/// An epoch value of a timestamp key: 10 digits are seconds, 13 digits milliseconds.
fn epoch_ns(digits: &str) -> Option<i128> {
    let value: i128 = digits.parse().ok()?;
    match digits.len() {
        10 => Some(value * NANOS),
        13 => Some(value * 1_000_000),
        _ => None,
    }
}

/// Every timestamp instant (nanoseconds since the epoch) in `text`.
fn timestamps_ns(text: &str) -> impl Iterator<Item = i128> + '_ {
    let rfc = RFC3339
        .captures_iter(text)
        .filter_map(|c| parse_rfc3339(&c).map(|t| t.ns));
    let epoch = EPOCH_JSON
        .captures_iter(text)
        .filter_map(|c| epoch_ns(&c[2]));
    rfc.chain(epoch)
}

/// Adds `shift` nanoseconds to every timestamp of `text`, keeping each one's written form.
fn rebase_timestamps(text: &str, shift: i128) -> String {
    let text = RFC3339.replace_all(text, |c: &Captures<'_>| match parse_rfc3339(c) {
        Some(t) => format_rfc3339(t.ns + shift, t.separator, t.fraction_digits),
        None => c[0].to_string(),
    });
    EPOCH_JSON
        .replace_all(&text, |c: &Captures<'_>| {
            let digits = &c[2];
            let unit: i128 = if digits.len() == 10 { NANOS } else { 1_000_000 };
            match epoch_ns(digits) {
                Some(ns) => format!("{}{}", &c[1], (ns + shift).div_euclid(unit)),
                None => c[0].to_string(),
            }
        })
        .into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scrub_one(text: &str) -> String {
        scrub_with(text, &ScrubContext::default())
    }

    fn scrub_with(text: &str, ctx: &ScrubContext) -> String {
        let files = vec![("capture.jsonl".to_string(), text.to_string())];
        scrub_fixture(&files, ctx).unwrap().remove(0).1
    }

    /// A host name long enough to push rule 9's regex over [`HOST_PATTERN_SIZE_LIMIT`]: each
    /// literal character costs about 80 compiled bytes, so 4096 of them need about 330 KB.
    fn oversized_host_context() -> ScrubContext {
        ScrubContext {
            host_names: vec!["devbox".to_string(), "a".repeat(4_096)],
            ..ScrubContext::default()
        }
    }

    /// The matcher used to turn a build failure into "no host scrubbing" (`Regex::new(..).ok()`),
    /// which kept the host names in the fixture. It fails closed now, without naming the hosts.
    #[test]
    fn an_unbuildable_host_rule_fails_instead_of_skipping_host_scrubbing() {
        let ctx = oversized_host_context();
        let err = format!("{:#}", HostMatcher::new(&ctx).unwrap_err());
        assert!(
            err.contains("cannot build the host-name scrub rule")
                && err.contains("2 host name(s) of up to 4096 characters")
                && err.contains("size limit"),
            "{err}"
        );
        assert!(!err.contains("devbox"), "{err}");
        let files = vec![("capture.jsonl".to_string(), "on devbox\n".to_string())];
        assert!(scrub_fixture(&files, &ctx).is_err());
        let mut state = ScrubState::for_fixture(["on devbox\n"]);
        assert!(scrub_text("on devbox\n", &mut state, &ctx).is_err());
        // The same names under the limit scrub normally.
        let ok = ScrubContext {
            host_names: vec!["devbox".to_string(), "a".repeat(255)],
            ..ScrubContext::default()
        };
        let mut state = ScrubState::for_fixture(["on devbox\n"]);
        assert_eq!(
            scrub_text("on devbox\n", &mut state, &ok).unwrap(),
            "on HOST-1\n"
        );
    }

    const RAW: &str = concat!(
        r#"{"type":"system","subtype":"init","session_id":"9F1C2D3E-4B5A-4C6D-8E7F-0A1B2C3D4E5F","model":"claude-sonnet-4","cwd":"/Users/someone/work/turn-1","usage":{"input_tokens":1234}}"#,
        "\n",
        r#"{"headers":{"Authorization":"Bearer dmcp_Zm9vYmFyYmF6cXV4Zm9vYmFyYmF6cXV4Zm9vYmFyYmE","x-api-key":"sk-ant-api03-abcdefghijklmnop","Mcp-Session-Id":"sess-1"},"ts":"2026-11-29T10:00:00.500Z"}"#,
        "\n",
        r#"{"account_id":"acct_12345","email":"someone@corp.example.com","thread_id":"9f1c2d3e-4b5a-4c6d-8e7f-0a1b2c3d4e5f","resetsAt":1795946400,"created_at":"2026-11-29T10:00:05Z"}"#,
        "\n",
        "Authorization: Basic dXNlcjpwYXNz\n",
        "tmp file /private/var/folders/ab/cdef123/T/xyz and /tmp/run-7 and /home/runner/x\n",
        "token eyJhbGciOiJIUzI1NiJ9.eyJzdWIiOiIxIn0.c2lnbmF0dXJl end\n",
        "other bearer: Bearer abcdefghijklmnopqrstuvwxyz0123\n",
    );

    #[test]
    fn every_rule_applies_to_a_synthetic_capture() {
        let out = scrub_one(RAW);
        // UUIDs and session ids: one consistent mapping (the two spellings are the same UUID).
        assert!(out.contains(r#""session_id":"00000000-0000-7000-8000-000000000001""#));
        assert!(out.contains(r#""thread_id":"00000000-0000-7000-8000-000000000001""#));
        assert!(out.contains(r#""Mcp-Session-Id":"00000000-0000-7000-8000-000000000002""#));
        // MCP bearer → fixed placeholder; other secrets → numbered tokens.
        assert!(out.contains(&format!(r#""Authorization":"Bearer {MCP_PLACEHOLDER}""#)));
        // Rules run in order over the whole text, so the plain bearer token (rule 1) is numbered first.
        assert!(out.contains("Bearer REDACTED-TOKEN-1"));
        assert!(out.contains(r#""x-api-key":"REDACTED-TOKEN-2""#));
        assert!(out.contains("Authorization: REDACTED-TOKEN-3"));
        assert!(out.contains("token REDACTED-TOKEN-4 end"));
        // Accounts, e-mail, paths.
        assert!(out.contains(r#""account_id":"ACCOUNT-1""#));
        assert!(out.contains(r#""email":"user@example.invalid""#));
        assert!(out.contains(r#""cwd":"/HOME/work/turn-1""#));
        assert!(out.contains("tmp file /TMP/xyz and /TMP/run-7 and /HOME/x"));
        // Timestamps rebased, deltas kept. `resetsAt` 1795946400 is 2026-11-29T10:00:00Z, the
        // earliest instant, so it becomes exactly the rebase epoch; the others keep their offsets.
        assert!(out.contains(&format!(r#""resetsAt":{REBASE_EPOCH_SECONDS}"#)));
        assert!(out.contains(r#""ts":"2026-01-01T00:00:00.500Z""#));
        assert!(out.contains(r#""created_at":"2026-01-01T00:00:05Z""#));
        // Kept: model names, token counts, field names.
        assert!(out.contains(r#""model":"claude-sonnet-4""#));
        assert!(out.contains(r#""input_tokens":1234"#));
        for leaked in [
            "someone",
            "acct_12345",
            "sk-ant",
            "eyJ",
            "dXNlcjpwYXNz",
            "9f1c2d3e",
            "9F1C2D3E",
        ] {
            assert!(!out.contains(leaked), "{leaked} survived:\n{out}");
        }
    }

    /// Claude names a project directory after its path, with every other character turned into `-`: the home path in
    /// that form holds the owner's login name too, and a name with a dot or a dash in it has lost its end.
    #[test]
    fn home_paths_in_project_directory_names_are_redacted() {
        let text = |dir: &str| format!("path = \"/x/projects/{dir}/memory/MEMORY.md\"\n");
        let clean =
            |line: &str| crate::fixtures::check::check_text("f.toml", line, None).is_empty();
        // Any home, whatever comes before and after the name.
        for dir in [
            "-Users-someone-Library-run-1",
            "-home-someone-run-2",
            "-Users-someone",
            "-Users--someone-x",
            "-System-Volumes-Data-Users-someone-x",
        ] {
            let once = scrub_one(&text(dir));
            assert!(!once.contains("someone"), "{once}");
            assert!(once.contains("/projects/-HOME"), "{once}");
            assert_eq!(scrub_one(&once), once);
            assert!(!clean(&text(dir)), "{dir}");
            assert!(clean(&once), "{once}");
        }
        for around in [
            "(-Users-someone-x)",
            "[-Users-someone]",
            r#""a\n-Users-someone-x""#,
            "projects%2F-Users-someone-x",
            r#""projects\u002f-Users-someone-x""#,
            "-Users-someone",
        ] {
            assert!(!scrub_one(around).contains("someone"), "{around}");
            assert!(!clean(around), "{around}");
        }
        // This machine's home, exactly, however it is spelled: nothing of a name with a dot or a dash is left.
        for home in [
            "/Users/jo.van_der-x",
            "/Users/jo.van_der-x/",
            "/private/Users/jo.van_der-x",
        ] {
            let ctx = ScrubContext {
                homes: vec![home.to_owned()],
                ..ScrubContext::default()
            };
            for prefix in ["", "-System-Volumes-Data", "-private"] {
                let line = text(&format!("{prefix}-Users-jo-van-der-x-Library-run"));
                let once = scrub_with(&line, &ctx);
                assert_eq!(once, text("-HOME-Library-run"), "{home}");
                assert_eq!(scrub_with(&once, &ctx), once);
            }
        }
        // Text that only looks similar stays, and is no finding; also where the home has only one component.
        let root = ScrubContext {
            homes: vec!["/root".to_owned(), "/Users/jo".to_owned()],
            ..ScrubContext::default()
        };
        for same in [
            "see -Users for the flag",
            "a-home-run",
            "--home-dir x",
            "  -home-dir <path>",
            "x-Users-y",
            "non-root user",
            "--root /x",
            "  -root /x",
            "x-Users-jo-y",
        ] {
            assert_eq!(scrub_with(same, &root), same);
            assert!(clean(same), "{same}");
        }
    }

    /// Only the placeholder itself is protected, not a host name that looks like it.
    #[test]
    fn a_host_name_that_begins_like_the_home_placeholder_is_replaced() {
        for host in ["home-lab", "home"] {
            let ctx = ScrubContext {
                host_names: vec![host.to_owned()],
                ..ScrubContext::default()
            };
            let once = scrub_with(&format!("ssh-{host} x /y/-Users-someone-z"), &ctx);
            assert_eq!(once, "ssh-HOST-1 x /y/-HOME-z", "{host}");
            assert_eq!(scrub_with(&once, &ctx), once);
        }
    }

    #[test]
    fn scrubbing_twice_equals_scrubbing_once() {
        let once = scrub_one(RAW);
        assert_eq!(scrub_one(&once), once);
        let ctx = ScrubContext {
            host_names: vec!["devbox".to_string()],
            ..ScrubContext::default()
        };
        let raw =
            "host devbox.local and DEVBOX; 2026-11-29T10:00:00+09:00 and 2026-11-29T02:00:01Z\n";
        let once = scrub_with(raw, &ctx);
        assert_eq!(scrub_with(&once, &ctx), once);
    }

    #[test]
    fn uuid_mapping_is_consistent_across_files_of_one_fixture() {
        let id = "0190c3a1-2b3c-7d4e-8f50-123456789abc";
        let other = "0190c3a1-2b3c-7d4e-8f50-cccccccccccc";
        let files = vec![
            ("b.jsonl".to_string(), format!("{other} {id}")),
            ("a.jsonl".to_string(), id.to_string()),
        ];
        let out = scrub_fixture(&files, &ScrubContext::default()).unwrap();
        assert_eq!(out[0].0, "a.jsonl");
        assert_eq!(out[0].1, "00000000-0000-7000-8000-000000000001");
        assert_eq!(
            out[1].1,
            "00000000-0000-7000-8000-000000000002 00000000-0000-7000-8000-000000000001"
        );
    }

    #[test]
    fn counters_continue_after_existing_placeholders() {
        let text = "00000000-0000-7000-8000-000000000007 REDACTED-TOKEN-3 \
                    0190c3a1-2b3c-7d4e-8f50-123456789abc Bearer abcdefghijklmnopqrstu";
        let out = scrub_one(text);
        assert_eq!(
            out,
            "00000000-0000-7000-8000-000000000007 REDACTED-TOKEN-3 \
             00000000-0000-7000-8000-000000000008 Bearer REDACTED-TOKEN-4"
        );
    }

    #[test]
    fn mcp_bearer_rule() {
        let any_dmcp = "Bearer dmcp_shorttoken";
        assert_eq!(scrub_one(any_dmcp), format!("Bearer {MCP_PLACEHOLDER}"));
        assert_eq!(
            scrub_one(&format!("bearer {MCP_PLACEHOLDER}")),
            format!("bearer {MCP_PLACEHOLDER}")
        );
        assert_eq!(scrub_one("Bearer ghp_xyz"), "Bearer REDACTED-TOKEN-1");
        assert_eq!(MCP_PLACEHOLDER.len(), 48);
        // A bare MCP token in a config file, but not the `dmcp_***` Debug form.
        assert_eq!(
            scrub_one(r#"{"token":"dmcp_abc"} dmcp_***"#),
            format!(r#"{{"token":"{MCP_PLACEHOLDER}"}} dmcp_***"#)
        );
    }

    #[test]
    fn redacted_and_bearer_header_values_are_kept() {
        let text = r#"{"authorization":"REDACTED","Cookie":"a=b"}"#;
        assert_eq!(
            scrub_one(text),
            r#"{"authorization":"REDACTED","Cookie":"REDACTED-TOKEN-1"}"#
        );
    }

    #[test]
    fn words_containing_sk_and_base64_runs_are_not_tokens() {
        let text = "task-17 disk-free iVBORw0+eyJhbGciOi status";
        assert_eq!(scrub_one(text), text);
    }

    #[test]
    fn example_invalid_addresses_are_kept() {
        assert_eq!(
            scrub_one("a@example.invalid b@sub.example.invalid c@example.com"),
            "a@example.invalid b@sub.example.invalid user@example.invalid"
        );
        assert!(is_example_invalid("EXAMPLE.invalid"));
        assert!(!is_example_invalid("example.invalid.com"));
    }

    #[test]
    fn host_names_are_numbered_case_insensitively() {
        let ctx = ScrubContext {
            host_names: vec!["devbox".to_string(), "x".to_string(), "lab-mac".to_string()],
            ..ScrubContext::default()
        };
        assert_eq!(
            scrub_with("devbox.local DEVBOX lab-mac x", &ctx),
            "HOST-1.local HOST-1 HOST-2 x"
        );
        let full = ScrubContext {
            host_names: vec!["devbox.local".to_string(), "devbox".to_string()],
            ..ScrubContext::default()
        };
        assert_eq!(scrub_with("devbox.local DEVBOX", &full), "HOST-1 HOST-2");
    }

    #[test]
    fn host_rule_is_idempotent_for_overlapping_names() {
        let ctx = ScrubContext {
            host_names: vec!["host.local".to_string(), "host".to_string()],
            ..ScrubContext::default()
        };
        let once = scrub_with("machine host.local and HOST", &ctx);
        assert_eq!(once, "machine HOST-1 and HOST-2");
        assert_eq!(scrub_with(&once, &ctx), once);
        let up = scrub_with("machine host.local up", &ctx);
        assert_eq!(up, "machine HOST-1 up");
        assert_eq!(scrub_with(&up, &ctx), up);
    }

    /// A host name equal to a word of a placeholder must not rewrite that placeholder, and the
    /// result must be idempotent and pass `fixtures check`.
    fn assert_host_rule_keeps_placeholders(name: &str) {
        let raw = concat!(
            r#"{"email":"someone@corp.example.com","x-api-key":"k-123","account_id":"acct_9","#,
            r#""cwd":"/Users/someone/w","tmp":"/tmp/run-1","id":"0190c3a1-2b3c-7d4e-8f50-123456789abc","#,
            r#""dir":"/x/-Users-someone-w","result":"Fable limit · resets Dec 7 at 11am (Europe/Berlin)."}"#,
            "\n",
        );
        let ctx = ScrubContext {
            host_names: vec![name.to_string()],
            ..ScrubContext::default()
        };
        let once = scrub_with(raw, &ctx);
        for kept in [
            "user@example.invalid",
            "REDACTED-TOKEN-1",
            "ACCOUNT-1",
            "/HOME/",
            "/x/-HOME-w",
            "/TMP/",
            "00000000-0000-7000-8000-000000000001",
            "resets LOCAL-TIME (TIME-ZONE).",
        ] {
            assert!(once.contains(kept), "{name}: {kept} lost in {once}");
        }
        assert_eq!(scrub_with(&once, &ctx), once, "{name}");
        let findings = crate::fixtures::check::check_text("f.jsonl", &once, None);
        assert!(findings.is_empty(), "{name}: {findings:?}");
    }

    /// Fast tier: one name from each placeholder family (e-mail, token, UUID digits). The full
    /// matrix of every placeholder word is `slow::host_rule_leaves_every_placeholder_alone`.
    #[test]
    fn host_rule_leaves_placeholders_alone() {
        for name in ["user", "token", "7000"] {
            assert_host_rule_keeps_placeholders(name);
        }
    }

    /// Slow tier (spec 11 §5.2): the same check for every word that occurs in a placeholder.
    mod slow {
        #[test]
        fn host_rule_leaves_every_placeholder_alone() {
            for name in [
                "user", "invalid", "example", "redacted", "token", "account", "home", "tmp",
                "7000", "8000", "0000", "local", "time", "zone",
            ] {
                super::assert_host_rule_keeps_placeholders(name);
            }
        }
    }

    /// Rule 11: a limit notice keeps its words and its settings link (its only query, `from=cc_cli_limit_message`,
    /// holds no account data); the local reset time and the zone go, in every form, also escaped. A `resets` that does
    /// not follow the word `limit`, and the noun `reset`, are kept.
    #[test]
    fn limit_notice_reset_time_and_zone_are_replaced() {
        let link = "https://claude.ai/settings/usage?from=cc_cli_limit_message";
        let raw = format!(
            "{{\"type\":\"assistant\",\"message\":{{\"content\":[{{\"type\":\"text\",\"text\":\"You've hit \
             your Fable limit · resets Dec 7 at 11am (Europe/Berlin). Switch to another model, or manage usage \
             credits at {link}, to continue.\"}}]}},\"error\":\"rate_limit\"}}\n\
             {{\"result\":\"Fable limit \\u00b7 resets Wednesday, December 7 at 11.30 AM \
             (America/Argentina/Buenos_Aires). Switch\"}}\n\
             Claude usage limit reached. Your limit will reset at 3pm (GMT-05:00).\n\
             5-hour limit reached ∙ resets 3pm\n\
             The counter resets daily (UTC); a limit is kept.\n\
             The limit's reset window (seven_day) is kept too.\n"
        );
        let out = scrub_one(&raw);
        let expected = format!(
            "{{\"type\":\"assistant\",\"message\":{{\"content\":[{{\"type\":\"text\",\"text\":\"You've hit \
             your Fable limit · resets LOCAL-TIME (TIME-ZONE). Switch to another model, or manage usage \
             credits at {link}, to continue.\"}}]}},\"error\":\"rate_limit\"}}\n\
             {{\"result\":\"Fable limit \\u00b7 resets LOCAL-TIME (TIME-ZONE). Switch\"}}\n\
             Claude usage limit reached. Your limit will reset at LOCAL-TIME (TIME-ZONE).\n\
             5-hour limit reached ∙ resets LOCAL-TIME\n\
             The counter resets daily (UTC); a limit is kept.\n\
             The limit's reset window (seven_day) is kept too.\n"
        );
        assert_eq!(out, expected);
        assert_eq!(scrub_one(&out), out);
        assert!(crate::fixtures::check::check_text("f.jsonl", &out, None).is_empty());
        let lines: Vec<usize> = crate::fixtures::check::check_text("f.jsonl", &raw, None)
            .iter()
            .map(|f| f.line)
            .collect();
        assert_eq!(lines, [1, 2, 3, 4]);
    }

    #[test]
    fn timestamps_keep_offsets_precision_and_separator() {
        let text = "2026-11-29T10:00:00+09:00 2026-11-29 01:00:00.25Z 2026-02-30T00:00:00Z";
        // 10:00+09:00 = 01:00Z is the earliest; the invalid date is left alone.
        assert_eq!(
            scrub_one(text),
            "2026-01-01T00:00:00Z 2026-01-01 00:00:00.25Z 2026-02-30T00:00:00Z"
        );
    }

    #[test]
    fn epoch_milliseconds_keep_their_unit() {
        let text = r#"{"timestamp":1795946400000,"resetsAt":1795946460000,"count":1764410400}"#;
        assert_eq!(
            scrub_one(text),
            r#"{"timestamp":1767225600000,"resetsAt":1767225660000,"count":1764410400}"#
        );
    }

    #[test]
    fn calendar_round_trip() {
        for days in [-719_468, -1, 0, 1, 10_957, 20_454, 2_932_896] {
            let (y, m, d) = civil_from_days(days);
            assert_eq!(days_from_civil(y, m, d), days);
        }
        assert_eq!(days_from_civil(2026, 1, 1) * 86_400, REBASE_EPOCH_SECONDS);
        assert_eq!(
            format_rfc3339(
                i128::from(REBASE_EPOCH_SECONDS) * NANOS + 123_456_789,
                'T',
                3
            ),
            "2026-01-01T00:00:00.123Z"
        );
        assert_eq!(epoch_ns("12345"), None);
    }

    #[test]
    fn common_secret_keys_are_redacted() {
        let raw = concat!(
            r#"{"token":"t0ken-value","password":"hunter2","passwd":"pw2","secret":"s3cr3t","#,
            r#""private_key":"-----BEGIN KEY-----","clientId":"1234.apps.example","#,
            r#""client_secret":"cs-1","x-auth-token":"xa-1","code_verifier":"cv-1","#,
            r#""refreshToken":"rt-1","input_tokens":"kept"}"#,
            "\n",
            "X-Auth-Token: xa-2\n",
        );
        let out = scrub_one(raw);
        for leaked in [
            "t0ken-value",
            "hunter2",
            "pw2",
            "s3cr3t",
            "BEGIN KEY",
            "1234.apps",
            "cs-1",
            "xa-1",
            "xa-2",
            "cv-1",
            "rt-1",
        ] {
            assert!(!out.contains(leaked), "{leaked} survived:\n{out}");
        }
        assert!(out.contains(r#""password":"REDACTED-TOKEN-2""#), "{out}");
        assert!(out.contains("X-Auth-Token: REDACTED-TOKEN-"), "{out}");
        // Only whole keys match: a count field named like a secret is kept.
        assert!(out.contains(r#""input_tokens":"kept""#), "{out}");
        assert_eq!(scrub_one(&out), out);
    }

    #[test]
    fn google_and_github_token_shapes_are_redacted() {
        let api_key = format!("AIza{}", "B".repeat(35));
        let ghp = format!("ghp_{}", "a1".repeat(18));
        let gho = format!("gho_{}", "Z9".repeat(20));
        let raw = format!(
            "access ya29.a0AfH6SMB-xyz_0123 key {api_key}, refresh \"1//0gAbCdEfGhIjKlMnOpQr\"\n\
             github {ghp} {gho} github_pat_11ABCDEFG0123456789_abcdefXYZ\n"
        );
        let out = scrub_one(&raw);
        assert_eq!(
            out,
            "access REDACTED-TOKEN-1 key REDACTED-TOKEN-2, refresh \"REDACTED-TOKEN-3\"\n\
             github REDACTED-TOKEN-4 REDACTED-TOKEN-5 REDACTED-TOKEN-6\n"
        );
        assert_eq!(scrub_one(&out), out);
        // Look-alikes are kept: too short, or glued to a word.
        let kept = "ratio 1//0 ghp_short myya29.x";
        assert_eq!(scrub_one(kept), kept);
    }

    #[test]
    fn secrets_and_ids_inside_escaped_json_are_redacted() {
        let raw = r#"{"type":"tool_use","input":"{\"authorization\":\"Basic dXNlcjpwYXNz\",\"api_key\":\"abc\\/def\",\"account_id\":\"acct_9\",\"session_id\":\"sess-7\",\"token\":\"dmcp_x\"}"}"#;
        let out = scrub_one(raw);
        assert_eq!(
            out,
            format!(
                r#"{{"type":"tool_use","input":"{{\"authorization\":\"REDACTED-TOKEN-1\",\"api_key\":\"REDACTED-TOKEN-2\",\"account_id\":\"ACCOUNT-1\",\"session_id\":\"00000000-0000-7000-8000-000000000001\",\"token\":\"{MCP_PLACEHOLDER}\"}}"}}"#
            )
        );
        assert_eq!(scrub_one(&out), out);
    }

    #[test]
    fn text_without_findings_is_unchanged() {
        let text = "{\"type\":\"result\",\"usage\":{\"output_tokens\":5}}\n";
        assert_eq!(scrub_one(text), text);
    }

    #[test]
    fn a_probe_server_log_gets_the_placeholder_bearer_only_where_the_request_authenticated() {
        let line = |auth: &str, dir: &str| {
            format!(
                "{{\"dir\":\"{dir}\",\"seq\":0,\"t_ms\":1,\"headers\":{{\"authorization\":\"REDACTED\"}},\"auth\":\"{auth}\",\"body\":{{\"authorization\":\"REDACTED\"}}}}\n"
            )
        };
        let bearer = format!("{{\"authorization\":\"Bearer {MCP_PLACEHOLDER}\"}},\"auth\"");
        let valid = scrub_one(&line("valid", "c2s"));
        assert!(valid.contains(&bearer), "{valid}");
        assert!(
            valid.ends_with("\"body\":{\"authorization\":\"REDACTED\"}}\n"),
            "only the header: {valid}"
        );
        assert_eq!(scrub_one(&valid), valid, "idempotent");
        for (auth, dir) in [
            ("wrong", "c2s"),
            ("missing", "c2s"),
            ("malformed", "c2s"),
            ("valid", "s2c"),
        ] {
            let text = line(auth, dir);
            assert_eq!(scrub_one(&text), text, "{auth} {dir}");
        }
        // Not a log line: rule 0 does nothing.
        let other = "{\"authorization\":\"REDACTED\"}\n";
        assert_eq!(scrub_one(other), other);
    }

    #[test]
    fn the_runners_redacted_bearer_becomes_a_numbered_placeholder() {
        let text = r#"{"headers":{"Authorization":"Bearer REDACTED"}}"#;
        let out = scrub_one(text);
        assert_eq!(
            out,
            r#"{"headers":{"Authorization":"Bearer REDACTED-TOKEN-1"}}"#
        );
        assert_eq!(scrub_one(&out), out);
    }

    #[test]
    fn capture_timestamps_are_rebased_in_json_and_toml() {
        let out = scrub_one(
            "{\"t_ms\":1764460800000}\n{\"t_ms\":1764460802500,\"mtime_ms\":1764460801000}\n\
             spawned_at_ms = 1764460800010\nat_ms = 2100\n",
        );
        assert_eq!(
            out,
            "{\"t_ms\":1767225600000}\n{\"t_ms\":1767225602500,\"mtime_ms\":1767225601000}\n\
             spawned_at_ms = 1767225600010\nat_ms = 2100\n"
        );
        assert_eq!(scrub_one(&out), out);
    }
}
