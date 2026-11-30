//! The probe server's JSONL request log (spec 11 §3.2: "logs every HTTP request (method, path,
//! headers with `Authorization` replaced by `REDACTED`, body) as JSONL").
//!
//! One line per HTTP message, in arrival order. The line shape follows spec 16 §13's fixture format
//! (`{"dir":"c2s"|"s2c","t_ms":…,"method":"POST","path":"/mcp","headers":{…},"body":…}`), so
//! `cargo xtask fixtures scrub` can turn a log slice into a `crates/daromadar-mcp/testdata/probes/`
//! fixture. Fields beyond that format (`seq`, `request_seq`, `status`, `auth`, `stream`) are what the
//! checks need and are kept by the scrubber.
//!
//! Nothing secret reaches the file. `Authorization` is not the only place a credential can show up: a
//! client under test may retry a 401 with the token in the query, in another header or in an OAuth
//! request body. [`Redactor`] therefore replaces, in every header value, in the path and query and
//! anywhere in the body, the server's token, every `dmcp_…` value, every credential shape of spec 11 §9
//! and the value of every secret-like header, query parameter, form field and JSON key.
//!
//! This file's schema is the interface to `probes/checks*` and `probes/run*`: fields may be added,
//! never renamed or removed, without telling both.

use std::collections::BTreeMap;
use std::io::Write as _;
use std::os::unix::fs::OpenOptionsExt as _;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{LazyLock, Mutex};

use anyhow::Context as _;
use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::ProbeToken;
use crate::fixtures::scrub::{SECRET_KEYS, VENDOR_TOKEN_PATTERN};

/// The value that replaces every `Authorization` header value in the log.
pub const REDACTED: &str = "REDACTED";

/// Which way a logged message went.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Direction {
    /// Client to server: an HTTP request.
    C2s,
    /// Server to client: the HTTP response to `request_seq`.
    S2c,
}

/// What the perimeter saw in the `Authorization` header (never the value itself).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AuthSeen {
    /// No `Authorization` header.
    Missing,
    /// A header that is not `Bearer <token>` with exactly one space (spec 16 §2.3 check 5).
    Malformed,
    /// A well-formed bearer that is not the server's token (PM-2's wrong-token run).
    Wrong,
    /// The server's token.
    Valid,
}

/// How the server makes rmcp answer a `tools/call` with `text/event-stream` before the tool has
/// anything to send (PR-16-06 (b), PR-16-06b). Which of them works is what the probe records.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SseMechanism {
    /// The request has a `_meta.progressToken`: the handler sends `notifications/progress` at once
    /// (spec 16 §3.5). With `json_response`, rmcp opens a stream for a non-terminal first message.
    Progress,
    /// No token, a legacy request: forwarded to an rmcp service configured with
    /// `json_response = false`, which opens the stream without waiting for the handler.
    ServiceMode,
    /// No token, a modern (2026-07-28) request, for which rmcp waits for the first message in either
    /// mode: the handler sends the notification [`super::tools::OPEN_NOTIFICATION`], which needs no
    /// token. No client knows it, so a client's error may be about the notification itself.
    Notification,
}

/// One JSONL line.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LogEntry {
    /// Request or response.
    pub dir: Direction,
    /// Monotonic per-server sequence number, from 0; responses get their own number.
    pub seq: u64,
    /// For `s2c`: the `seq` of the request it answers. `None` for `c2s`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub request_seq: Option<u64>,
    /// Wall-clock time in epoch milliseconds when the message was logged.
    pub t_ms: i64,
    /// HTTP method (`c2s` only).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub method: Option<String>,
    /// Request path including the query string (`c2s` only).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    /// HTTP status (`s2c` only).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<u16>,
    /// Header names lowercased; repeated headers joined with `", "`; `authorization` is
    /// [`REDACTED`].
    pub headers: BTreeMap<String, String>,
    /// `c2s` only: the `Authorization` classification.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auth: Option<AuthSeen>,
    /// The body: the parsed JSON value when it is JSON; for an SSE response, a JSON array of the
    /// parsed `data:` payloads of each event (comments and keep-alives dropped); otherwise a JSON
    /// string of the lossy UTF-8 text; `null` for an empty body.
    pub body: serde_json::Value,
    /// `s2c` only: true when the response was `text/event-stream`. The `body` of such an entry is
    /// built from the JSON-RPC messages the probe handler put on the stream (its notifications and
    /// its final response, in order), and the entry is written when the handler finishes; an SSE
    /// response no probe tool handler produced has `body: null`. (The stream itself is passed to
    /// the client untouched; xtask has no stream combinator to tee it.)
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub stream: bool,
    /// `s2c` of a tool the variant wants answered over SSE: how the server tried to open the stream
    /// before the tool has a result ([`SseMechanism`]). Absent for every other response.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sse: Option<SseMechanism>,
    /// `s2c` only, with `sse`: milliseconds from the logged request to the response head. A small
    /// value next to a long call shows that the stream was open while the tool still ran.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub head_ms: Option<u64>,
    /// `c2s` only: true when the body exceeded [`super::MAX_REQUEST_BYTES`] and was not kept
    /// (`body` is then `null`; the perimeter answered 413 unless an earlier check failed).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub oversize: bool,
}

/// The append-only log file shared by the server's request handlers.
#[derive(Debug)]
pub struct RequestLog {
    /// The log file path.
    pub path: PathBuf,
    /// The open file (append mode), one line written per [`RequestLog::append`] under the lock.
    file: Mutex<std::fs::File>,
    /// The next `seq`.
    next_seq: AtomicU64,
    /// Clock for `t_ms` (epoch milliseconds); injected so tests are deterministic.
    clock: fn() -> i64,
}

impl RequestLog {
    /// Opens (creating, 0600) or appends to `path`; `next_seq` continues after the last entry in an
    /// existing file.
    ///
    /// # Errors
    ///
    /// Fails when the file cannot be opened or an existing file does not parse.
    pub fn open(path: &Path, clock: fn() -> i64) -> anyhow::Result<Self> {
        if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
            std::fs::create_dir_all(parent)
                .with_context(|| format!("cannot create {}", parent.display()))?;
        }
        let next_seq = if path.exists() {
            read_log(path)?.iter().map(|e| e.seq + 1).max().unwrap_or(0)
        } else {
            0
        };
        let file = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .mode(0o600)
            .open(path)
            .with_context(|| format!("cannot open request log {}", path.display()))?;
        Ok(Self {
            path: path.to_path_buf(),
            file: Mutex::new(file),
            next_seq: AtomicU64::new(next_seq),
            clock,
        })
    }

    /// Reserves the next sequence number.
    pub fn next_seq(&self) -> u64 {
        self.next_seq.fetch_add(1, Ordering::SeqCst)
    }

    /// The sequence number the next [`RequestLog::next_seq`] call returns (a log mark).
    pub fn peek_next_seq(&self) -> u64 {
        self.next_seq.load(Ordering::SeqCst)
    }

    /// The injected clock's current time in epoch milliseconds.
    pub fn now_ms(&self) -> i64 {
        (self.clock)()
    }

    /// Appends one entry as one JSON line and flushes.
    ///
    /// # Errors
    ///
    /// Fails when the write fails.
    pub fn append(&self, entry: &LogEntry) -> anyhow::Result<()> {
        let mut line = serde_json::to_string(entry).context("cannot encode a request log entry")?;
        line.push('\n');
        let mut file = self
            .file
            .lock()
            .map_err(|_| anyhow::anyhow!("request log lock poisoned"))?;
        file.write_all(line.as_bytes())
            .and_then(|()| file.flush())
            .with_context(|| format!("cannot append to {}", self.path.display()))
    }
}

/// Further parameter and field names of OAuth requests whose values are secrets. (`code` is redacted
/// only as text: a JSON-RPC `error.code` is a number.)
const OAUTH_KEYS: &str = "code|assertion|client_assertion|device_code|state|nonce";

fn regex(pattern: &str) -> Option<Regex> {
    Regex::new(pattern).ok()
}

/// A secret-like name, whole and case-insensitive.
static SECRET_NAME: LazyLock<Option<Regex>> =
    LazyLock::new(|| regex(&format!("^(?i:{SECRET_KEYS}|{OAUTH_KEYS})$")));

/// `name=value` pairs of a query or a form body (or inside any other text) with a secret-like name.
static SECRET_PAIR: LazyLock<Option<Regex>> = LazyLock::new(|| {
    regex(&format!(
        r"((?:^|[?&;\s])(?i:{SECRET_KEYS}|{OAUTH_KEYS})=)([^&;\s#]+)"
    ))
});

/// `"name": "value"` pairs with a secret-like name in a text that is not JSON as a whole.
static SECRET_JSON_PAIR: LazyLock<Option<Regex>> = LazyLock::new(|| {
    regex(&format!(
        r#"("(?i:{SECRET_KEYS}|{OAUTH_KEYS})"\s*:\s*")(?:[^"\\]|\\.)*"#
    ))
});

/// Credential shapes anywhere in a text.
static SHAPES: LazyLock<Vec<(Regex, &'static str)>> = LazyLock::new(|| {
    [
        (r"dmcp_[A-Za-z0-9_-]+", REDACTED),
        (
            r"(?i)\b((?:bearer|basic)\s+)[A-Za-z0-9._~+/=-]{8,}",
            "${1}REDACTED",
        ),
        (r"\bsk-[A-Za-z0-9_-]{6,}", REDACTED),
        (r"\beyJ[A-Za-z0-9_-]{6,}(?:\.[A-Za-z0-9_-]+)*", REDACTED),
        (VENDOR_TOKEN_PATTERN, "${1}REDACTED"),
    ]
    .into_iter()
    .filter_map(|(pattern, with)| regex(pattern).map(|re| (re, with)))
    .collect()
});

/// Whether a header, parameter or field name carries a secret.
fn secret_name(name: &str) -> bool {
    SECRET_NAME.as_ref().is_none_or(|re| re.is_match(name))
}

/// Decodes `%XX`, so a percent-encoded token is found too.
fn percent_decoded(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        let hex = bytes
            .get(i + 1..i + 3)
            .filter(|_| bytes[i] == b'%')
            .and_then(|h| std::str::from_utf8(h).ok())
            .and_then(|h| u8::from_str_radix(h, 16).ok());
        match hex {
            Some(byte) => {
                out.push(byte);
                i += 3;
            }
            None => {
                out.push(bytes[i]);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Replaces everything secret in a log entry (module docs).
#[derive(Debug, Clone)]
pub struct Redactor {
    token: ProbeToken,
}

impl Redactor {
    /// A redactor that knows the server's token.
    pub fn new(token: ProbeToken) -> Self {
        Self { token }
    }

    /// A text without the token, credential shapes and secret-like `name=value` pairs.
    pub fn text(&self, text: &str) -> String {
        let mut out = text.replace(self.token.expose(), REDACTED);
        for (re, with) in SHAPES.iter() {
            out = re.replace_all(&out, *with).into_owned();
        }
        if let Some(re) = SECRET_PAIR.as_ref() {
            out = re.replace_all(&out, "${1}REDACTED").into_owned();
        }
        if let Some(re) = SECRET_JSON_PAIR.as_ref() {
            out = re.replace_all(&out, "${1}REDACTED").into_owned();
        }
        // The token written with escapes (`%64mcp_…`): nothing of such a text is worth keeping.
        if out.contains('%') {
            let decoded = percent_decoded(&out);
            if decoded.contains(ProbeToken::PREFIX) || decoded.contains(self.token.expose()) {
                return REDACTED.to_owned();
            }
        }
        out
    }

    /// A JSON value: every string and key through [`Redactor::text`]; a string, array or object under
    /// a secret-like key becomes [`REDACTED`].
    pub fn value(&self, value: &Value) -> Value {
        match value {
            Value::String(text) => Value::String(self.text(text)),
            Value::Array(items) => Value::Array(items.iter().map(|v| self.value(v)).collect()),
            Value::Object(map) => Value::Object(
                map.iter()
                    .map(|(key, v)| {
                        let clean = match v {
                            Value::Null | Value::Bool(_) | Value::Number(_) => v.clone(),
                            _ if secret_name(key) => Value::String(REDACTED.to_owned()),
                            _ => self.value(v),
                        };
                        (self.text(key), clean)
                    })
                    .collect(),
            ),
            Value::Null | Value::Bool(_) | Value::Number(_) => value.clone(),
        }
    }

    /// A whole entry.
    pub fn entry(&self, entry: &LogEntry) -> LogEntry {
        LogEntry {
            path: entry.path.as_deref().map(|p| self.text(p)),
            headers: entry
                .headers
                .iter()
                .map(|(name, value)| {
                    let clean = if secret_name(name) {
                        REDACTED.to_owned()
                    } else {
                        self.text(value)
                    };
                    (self.text(name), clean)
                })
                .collect(),
            body: self.value(&entry.body),
            ..entry.clone()
        }
    }
}

/// Lowercases header names, joins repeated values with `", "` and replaces the value of every
/// secret-like header (`authorization`, `proxy-authorization`, `cookie`, `x-api-key`, …) with
/// [`REDACTED`]. Non-UTF-8 values are kept lossily.
pub fn redact_headers(headers: &axum::http::HeaderMap) -> BTreeMap<String, String> {
    let mut out: BTreeMap<String, String> = BTreeMap::new();
    for (name, value) in headers {
        let key = name.as_str().to_ascii_lowercase();
        if secret_name(&key) {
            out.insert(key, REDACTED.to_owned());
            continue;
        }
        let text = String::from_utf8_lossy(value.as_bytes()).into_owned();
        out.entry(key)
            .and_modify(|existing| {
                existing.push_str(", ");
                existing.push_str(&text);
            })
            .or_insert(text);
    }
    out
}

/// The `body` value for raw bytes: JSON when it parses, else the lossy text, `null` when empty.
pub fn body_value(bytes: &[u8]) -> serde_json::Value {
    if bytes.is_empty() {
        return serde_json::Value::Null;
    }
    serde_json::from_slice(bytes)
        .unwrap_or_else(|_| serde_json::Value::String(String::from_utf8_lossy(bytes).into_owned()))
}

/// Reads a whole log file.
///
/// # Errors
///
/// Fails when the file cannot be read or a line is not a [`LogEntry`].
pub fn read_log(path: &Path) -> anyhow::Result<Vec<LogEntry>> {
    let text = std::fs::read_to_string(path)
        .with_context(|| format!("cannot read request log {}", path.display()))?;
    text.lines()
        .enumerate()
        .filter(|(_, line)| !line.trim().is_empty())
        .map(|(n, line)| {
            serde_json::from_str(line)
                .with_context(|| format!("{}:{}: not a request log entry", path.display(), n + 1))
        })
        .collect()
}

/// The entries with `seq` in `[from, to)`: one probe variant's slice of a shared log.
pub fn slice(entries: &[LogEntry], from: u64, to: u64) -> Vec<LogEntry> {
    entries
        .iter()
        .filter(|e| e.seq >= from && e.seq < to)
        .cloned()
        .collect()
}

#[cfg(test)]
mod tests {
    use axum::http::{HeaderMap, HeaderValue, header};

    use super::*;

    #[test]
    fn authorization_is_redacted_and_names_lowercased() {
        let mut headers = HeaderMap::new();
        headers.insert(
            header::AUTHORIZATION,
            HeaderValue::from_static("Bearer dmcp_secret"),
        );
        headers.insert(
            "MCP-Protocol-Version",
            HeaderValue::from_static("2025-11-25"),
        );
        let out = redact_headers(&headers);
        assert_eq!(out["authorization"], REDACTED);
        assert_eq!(out["mcp-protocol-version"], "2025-11-25");
        assert!(!format!("{out:?}").contains("secret"));
    }

    #[test]
    fn body_value_keeps_json_and_text() {
        assert_eq!(body_value(b""), serde_json::Value::Null);
        assert_eq!(body_value(br#"{"a":1}"#), serde_json::json!({"a": 1}));
        assert_eq!(body_value(b"not json"), serde_json::json!("not json"));
    }

    #[test]
    fn entry_round_trips_in_the_spec_16_shape() {
        let entry = LogEntry {
            dir: Direction::C2s,
            seq: 0,
            request_seq: None,
            t_ms: 1,
            method: Some("POST".into()),
            path: Some("/mcp".into()),
            status: None,
            headers: BTreeMap::new(),
            auth: Some(AuthSeen::Valid),
            body: serde_json::json!({"jsonrpc": "2.0"}),
            stream: false,
            sse: None,
            head_ms: None,
            oversize: false,
        };
        let line = serde_json::to_string(&entry).unwrap();
        assert!(
            line.starts_with(r#"{"dir":"c2s","seq":0,"t_ms":1,"method":"POST""#),
            "{line}"
        );
        assert_eq!(serde_json::from_str::<LogEntry>(&line).unwrap(), entry);
    }

    fn entry(seq: u64) -> LogEntry {
        LogEntry {
            dir: Direction::S2c,
            seq,
            request_seq: Some(seq.saturating_sub(1)),
            t_ms: 7,
            method: None,
            path: None,
            status: Some(200),
            headers: BTreeMap::new(),
            auth: None,
            body: serde_json::Value::Null,
            stream: false,
            sse: None,
            head_ms: None,
            oversize: false,
        }
    }

    #[test]
    fn every_secret_place_of_an_entry_is_redacted() {
        let token = ProbeToken::from_bytes(&[9; 32]);
        let redactor = Redactor::new(token.clone());
        let t = token.expose();
        let encoded = format!("%64{}", &t[1..]);
        let dirty = LogEntry {
            path: Some(format!(
                "/authorize?access_token=abc123&Code=xyz&client_secret=s&state=keepme&x=1&t={t}"
            )),
            headers: BTreeMap::from(
                [
                    ("authorization", "Basic dXNlcjpwYXNz"),
                    ("proxy-authorization", "plain-secret-1"),
                    ("cookie", "plain-secret-2"),
                    ("x-api-key", "plain-secret-3"),
                    ("api-key", "plain-secret-4"),
                    ("x-auth-token", "plain-secret-5"),
                    ("x-goog-api-key", "plain-secret-6"),
                    ("x-custom", t),
                    ("referer", "http://127.0.0.1/?refresh_token=plain-secret-7"),
                    ("mcp-protocol-version", "2025-11-25"),
                ]
                .map(|(k, v)| (k.to_owned(), v.to_owned())),
            ),
            body: serde_json::json!({
                "jsonrpc": "2.0",
                "params": {
                    "client_secret": "plain-secret-8",
                    "refresh_token": ["plain-secret-9"],
                    "deep": [{"text": format!("see {t} and dmcp_other")}],
                    (t): 1,
                    "_meta": {"progressToken": "p-1"},
                },
                "error": {"code": -32600, "message": "kept"},
            }),
            ..entry(0)
        };
        let clean = redactor.entry(&dirty);
        let text = serde_json::to_string(&clean).unwrap();
        for leaked in [
            t,
            "abc123",
            "xyz",
            "keepme",
            "plain-secret",
            "dXNlcjpwYXNz",
            "dmcp_",
        ] {
            assert!(!text.contains(leaked), "{leaked}: {text}");
        }
        assert_eq!(clean.headers["mcp-protocol-version"], "2025-11-25");
        assert_eq!(clean.body["error"]["code"], -32600);
        assert_eq!(clean.body["params"]["_meta"]["progressToken"], "p-1");
        assert!(text.contains("x=1"), "{text}");

        // A form body, a percent-encoded token, a server response.
        let form = redactor.text("grant_type=x&code=plain-a&refresh_token=plain-b&scope=s");
        assert_eq!(
            form,
            "grant_type=x&code=REDACTED&refresh_token=REDACTED&scope=s"
        );
        assert_eq!(
            redactor.text(r#"broken {"refresh_token": "plain-\"c", "text": "kept"#),
            r#"broken {"refresh_token": "REDACTED", "text": "kept"#
        );
        assert_eq!(redactor.text(&format!("/mcp?q={encoded}")), REDACTED);
        assert_eq!(redactor.text("/mcp?q=100%25"), "/mcp?q=100%25");
        // Already clean entries do not change.
        assert_eq!(redactor.entry(&clean), clean);
    }

    #[test]
    fn open_appends_0600_and_continues_the_sequence() {
        use std::os::unix::fs::PermissionsExt as _;
        let dir = crate::verify::exec::scratch_dir("probe-log");
        let path = dir.join("nested/server.jsonl");
        let log = RequestLog::open(&path, || 7).unwrap();
        assert_eq!(log.now_ms(), 7);
        assert_eq!(log.next_seq(), 0);
        assert_eq!(log.next_seq(), 1);
        log.append(&entry(0)).unwrap();
        log.append(&entry(1)).unwrap();
        drop(log);
        let mode = std::fs::metadata(&path).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
        let reopened = RequestLog::open(&path, || 7).unwrap();
        assert_eq!(reopened.peek_next_seq(), 2);
        reopened.append(&entry(2)).unwrap();
        let entries = read_log(&path).unwrap();
        assert_eq!(entries.iter().map(|e| e.seq).collect::<Vec<_>>(), [0, 1, 2]);
        assert_eq!(slice(&entries, 1, 2), vec![entry(1)]);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn read_log_names_the_bad_line() {
        let dir = crate::verify::exec::scratch_dir("probe-log-bad");
        let path = dir.join("server.jsonl");
        std::fs::write(&path, "\n{\"dir\":\"c2s\"}\n").unwrap();
        let err = read_log(&path).unwrap_err().to_string();
        assert!(err.ends_with(":2: not a request log entry"), "{err}");
        assert!(RequestLog::open(&path, || 0).is_err());
        std::fs::remove_dir_all(dir).unwrap();
    }
}
