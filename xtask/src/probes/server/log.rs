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
//! request body. [`Redactor`] therefore replaces, in the method, in every header value, in the path and query
//! and anywhere in the body, the server's token, every `dmcp_…` value, every credential shape of spec 11 §9
//! and the value of every secret-like header, query parameter, form field and JSON key.
//!
//! The runner reads the log while the server appends to it ([`RequestLog::since`]): under the append lock,
//! and up to the last newline. A line is an entry once its newline is there; a complete line that does not
//! parse is an error. Once a client is gone, its part of the log must be whole ([`RequestLog::finished_since`]).
//!
//! This file's schema is the interface to `probes/checks*` and `probes/run*`: fields may be added,
//! never renamed or removed, without telling both.

use std::collections::{BTreeMap, BTreeSet};
use std::fs::TryLockError;
use std::io::{Read as _, Write as _};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{LazyLock, Mutex, MutexGuard};

use anyhow::Context as _;
use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::ProbeToken;
use crate::fixtures::scrub::{SECRET_KEYS, VENDOR_TOKEN_PATTERN};
use crate::probes::guard::{self, Access};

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
    /// `s2c` only: nothing was answered; at this time the server closed the connection of the request while its
    /// call ran ([`super::ServerControls::drop_call`]). Such an entry has no `status` and no body.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub dropped: bool,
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
    /// existing file. The file is locked until the log is dropped: two servers that append to one log would read
    /// each other's requests as their own.
    ///
    /// # Errors
    ///
    /// Fails when another server has the log, when an existing file is none (it is not called `*.jsonl` and
    /// does not begin like an entry; nothing else of it is read then), when `path` is a symlink or anything
    /// else than a regular file with one name ([`guard::open_own`]), when it cannot be opened, or when an
    /// existing file does not parse or ends in the middle of a line.
    pub fn open(path: &Path, clock: fn() -> i64) -> anyhow::Result<Self> {
        if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
            guard::create_dirs(parent)?;
        }
        refuse_other_file(path)?;
        let file = guard::open_own(path, Access::Append)
            .with_context(|| format!("cannot open request log {}", path.display()))?;
        match file.try_lock() {
            Ok(()) => {}
            Err(TryLockError::WouldBlock) => anyhow::bail!(
                "another probe server writes to the request log {}",
                path.display()
            ),
            Err(TryLockError::Error(err)) => {
                return Err(err).with_context(|| format!("locking {}", path.display()));
            }
        }
        let bytes = read_bytes(path)?;
        let next_seq = parse_log(path, &bytes)?
            .iter()
            .map(|e| e.seq + 1)
            .max()
            .unwrap_or(0);
        if bytes.len() != written(&bytes).len() {
            anyhow::bail!(
                "request log {} ends in the middle of a line; move it away",
                path.display()
            );
        }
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
        let mut file = self.lock()?;
        self.write(&mut file, entry)
    }

    /// Appends the entry that `build` makes of the next sequence number, which it also returns. The number is
    /// taken under the append lock, so a reader never sees a number whose line is still to come.
    ///
    /// # Errors
    ///
    /// The second value: the write failed, and the number is a hole in the log.
    pub fn append_next(&self, build: impl FnOnce(u64) -> LogEntry) -> (u64, anyhow::Result<()>) {
        match self.lock() {
            Ok(mut file) => {
                let seq = self.next_seq();
                (seq, self.write(&mut file, &build(seq)))
            }
            Err(err) => (self.next_seq(), Err(err)),
        }
    }

    fn write(&self, file: &mut std::fs::File, entry: &LogEntry) -> anyhow::Result<()> {
        let mut line = serde_json::to_string(entry).context("cannot encode a request log entry")?;
        line.push('\n');
        file.write_all(line.as_bytes())
            .and_then(|()| file.flush())
            .with_context(|| format!("cannot append to {}", self.path.display()))
    }

    /// Every append fails from now on.
    #[cfg(test)]
    pub(crate) fn break_for_test(&self) {
        *self.file.lock().unwrap() = std::fs::File::open(&self.path).unwrap();
    }

    fn lock(&self) -> anyhow::Result<MutexGuard<'_, std::fs::File>> {
        self.file
            .lock()
            .map_err(|_| anyhow::anyhow!("request log lock poisoned"))
    }

    /// The entries with `seq >= from`, while the server runs. The file is read under the append lock, so
    /// a line that is being written is waited for. A last line without a newline is not an entry yet: it
    /// can only be what is left of an append that failed, which [`super::ServerHandle::log_since`] reports.
    ///
    /// # Errors
    ///
    /// Fails when the file cannot be read or a complete line is not a [`LogEntry`].
    pub fn since(&self, from: u64) -> anyhow::Result<Vec<LogEntry>> {
        let bytes = {
            let _appends_wait = self.lock()?;
            read_bytes(&self.path)?
        };
        let entries = parse_log(&self.path, written(&bytes))?;
        Ok(slice(&entries, from, u64::MAX))
    }

    /// The entries of a client that is gone and that sent its first request at `from` or later: the requests from
    /// there on and the answers to them. An answer to an earlier request that comes late belongs to the client
    /// before it.
    ///
    /// # Errors
    ///
    /// As [`RequestLog::since`]; also when the file ends in the middle of a line or an entry from `from` on is not
    /// there: a part of the record is missing.
    pub fn finished_since(&self, from: u64) -> anyhow::Result<Vec<LogEntry>> {
        let (bytes, next) = {
            let _appends_wait = self.lock()?;
            (read_bytes(&self.path)?, self.peek_next_seq())
        };
        if written(&bytes).len() != bytes.len() {
            anyhow::bail!(
                "request log {} ends in the middle of a line",
                self.path.display()
            );
        }
        let entries = slice(&parse_log(&self.path, &bytes)?, from, u64::MAX);
        let there: BTreeSet<u64> = entries.iter().map(|e| e.seq).collect();
        if let Some(hole) = (from..next).find(|seq| !there.contains(seq)) {
            anyhow::bail!(
                "entry {hole} of request log {} is missing",
                self.path.display()
            );
        }
        let of_client = |e: &LogEntry| e.request_seq.is_none_or(|request| request >= from);
        Ok(entries.into_iter().filter(of_client).collect())
    }
}

/// Refuses an existing file that is no request log: one that is not called `*.jsonl` must begin like an entry.
/// Nothing but its first bytes is read for that, and it is not opened for writing.
fn refuse_other_file(path: &Path) -> anyhow::Result<()> {
    const BEGINS: &[u8] = b"{\"dir\":";
    let named = path.extension().is_some_and(|e| e == "jsonl");
    if named || std::fs::symlink_metadata(path).is_err() {
        return Ok(());
    }
    let mut first = Vec::new();
    guard::open_own(path, Access::Read)
        .and_then(|file| file.take(BEGINS.len() as u64).read_to_end(&mut first))
        .with_context(|| format!("cannot open request log {}", path.display()))?;
    if first != BEGINS {
        anyhow::bail!("{} exists and is not a request log", path.display());
    }
    Ok(())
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
            method: entry.method.as_deref().map(|m| self.text(m)),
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

/// The bytes of a log file, never read through a symlink.
fn read_bytes(path: &Path) -> anyhow::Result<Vec<u8>> {
    let mut bytes = Vec::new();
    guard::open_own(path, Access::Read)
        .and_then(|mut file| file.read_to_end(&mut bytes))
        .with_context(|| format!("cannot read request log {}", path.display()))?;
    Ok(bytes)
}

/// The complete lines of a log: everything up to the last newline.
fn written(bytes: &[u8]) -> &[u8] {
    let end = bytes.iter().rposition(|b| *b == b'\n').map_or(0, |n| n + 1);
    &bytes[..end]
}

/// The entries of a log's bytes, one per non-empty line.
fn parse_log(path: &Path, bytes: &[u8]) -> anyhow::Result<Vec<LogEntry>> {
    bytes
        .split(|b| *b == b'\n')
        .enumerate()
        .filter(|(_, line)| !line.trim_ascii().is_empty())
        .map(|(n, line)| {
            serde_json::from_slice(line)
                .with_context(|| format!("{}:{}: not a request log entry", path.display(), n + 1))
        })
        .collect()
}

/// Reads the whole log file of a server that no longer runs ([`RequestLog::since`] is for one that does).
///
/// # Errors
///
/// Fails when the file cannot be read or a line is not a [`LogEntry`].
pub fn read_log(path: &Path) -> anyhow::Result<Vec<LogEntry>> {
    parse_log(path, &read_bytes(path)?)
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
            dropped: false,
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
            dropped: false,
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

    #[test]
    fn open_never_follows_a_symlink_and_takes_only_a_regular_file() {
        use std::os::unix::fs::symlink;
        let dir = crate::verify::exec::scratch_dir("probe-log-link");
        let target = dir.join("target.jsonl");
        std::fs::write(&target, "").unwrap();
        symlink(&target, dir.join("link.jsonl")).unwrap();
        symlink(dir.join("nowhere.jsonl"), dir.join("dangling.jsonl")).unwrap();
        std::fs::hard_link(&target, dir.join("hard.jsonl")).unwrap();
        std::fs::create_dir(dir.join("dir.jsonl")).unwrap();
        for bad in ["link.jsonl", "dangling.jsonl", "hard.jsonl", "dir.jsonl"] {
            let opened = RequestLog::open(&dir.join(bad), || 0);
            assert!(opened.is_err(), "{bad}");
        }
        assert!(!dir.join("nowhere.jsonl").exists());
        assert_eq!(std::fs::read(&target).unwrap(), b"");
        // An existing regular file is appended to.
        std::fs::remove_file(dir.join("hard.jsonl")).unwrap();
        let log = RequestLog::open(&target, || 0).unwrap();
        log.append(&entry(0)).unwrap();
        assert_eq!(read_log(&target).unwrap().len(), 1);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn since_waits_for_the_line_that_is_being_appended() {
        let dir = crate::verify::exec::scratch_dir("probe-log-lock");
        let log = RequestLog::open(&dir.join("server.jsonl"), || 0).unwrap();
        log.append(&entry(0)).unwrap();
        let line = format!("{}\n", serde_json::to_string(&entry(1)).unwrap());
        let (head, tail) = line.split_at(20);
        std::thread::scope(|scope| {
            let (started, reader_started) = std::sync::mpsc::channel();
            let mut file = log.file.lock().unwrap();
            file.write_all(head.as_bytes()).unwrap();
            let log = &log;
            let reader = scope.spawn(move || {
                started.send(()).unwrap();
                log.since(0)
            });
            reader_started.recv().unwrap();
            // Whatever the reader does meanwhile, it must not get a half line. Passing needs no luck;
            // the yields only give a reader without the lock the time to fail. (On a busy machine one yield can
            // take as long as all of them do on an idle one.)
            let enough = std::time::Instant::now() + std::time::Duration::from_millis(20);
            for _ in 0..1_000 {
                std::thread::yield_now();
                if std::time::Instant::now() >= enough {
                    break;
                }
            }
            file.write_all(tail.as_bytes()).unwrap();
            drop(file);
            let entries = reader.join().unwrap().unwrap();
            assert_eq!(entries, [entry(0), entry(1)]);
        });
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_last_line_without_a_newline_is_not_yet_written() {
        let dir = crate::verify::exec::scratch_dir("probe-log-partial");
        let path = dir.join("server.jsonl");
        let log = RequestLog::open(&path, || 0).unwrap();
        let append = |text: &str| log.file.lock().unwrap().write_all(text.as_bytes()).unwrap();
        append("{\"dir\":");
        assert_eq!(log.since(0).unwrap(), []);
        append("\"c2s\"");
        assert_eq!(log.since(0).unwrap(), []);
        // Complete now, and not an entry.
        append("}\n");
        let err = log.since(0).unwrap_err().to_string();
        assert!(err.ends_with(":1: not a request log entry"), "{err}");
        // A whole file that ends in the middle of a line is an error: nobody is writing it any more.
        std::fs::write(&path, "{\"dir\":").unwrap();
        assert!(read_log(&path).is_err());
        assert!(RequestLog::open(&path, || 0).is_err());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn two_servers_never_write_to_one_log() {
        let dir = crate::verify::exec::scratch_dir("probe-log-held");
        let path = dir.join("server.jsonl");
        let held = RequestLog::open(&path, || 0).unwrap();
        held.append(&entry(0)).unwrap();
        let err = format!("{:#}", RequestLog::open(&path, || 0).unwrap_err());
        assert!(err.contains("another probe server"), "{err}");
        drop(held);
        assert_eq!(RequestLog::open(&path, || 0).unwrap().peek_next_seq(), 1);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_method_is_redacted_like_every_other_part_of_a_request() {
        let token = ProbeToken::from_bytes(&[9; 32]);
        let dirty = LogEntry {
            method: Some(token.expose().to_owned()),
            ..entry(0)
        };
        let clean = Redactor::new(token).entry(&dirty);
        assert_eq!(clean.method.as_deref(), Some(REDACTED));
        let post = LogEntry {
            method: Some("POST".into()),
            ..entry(0)
        };
        assert_eq!(
            Redactor::new(ProbeToken::from_bytes(&[9; 32])).entry(&post),
            post
        );
    }

    #[test]
    fn a_file_that_is_no_log_is_not_read_and_not_appended_to() {
        use std::os::unix::fs::PermissionsExt as _;
        let dir = crate::verify::exec::scratch_dir("probe-log-other");
        for (name, text) in [
            ("state", ""),
            ("notes.txt", "{\"a\":1}\n"),
            ("state.json", "{}"),
        ] {
            let path = dir.join(name);
            std::fs::write(&path, text).unwrap();
            let err = format!("{:#}", RequestLog::open(&path, || 0).unwrap_err());
            assert!(err.contains("is not a request log"), "{name}: {err}");
            assert_eq!(std::fs::read_to_string(&path).unwrap(), text);
        }
        // A log under another name, and a new file under any name.
        let path = dir.join("calls.log");
        let log = RequestLog::open(&path, || 0).unwrap();
        log.append(&entry(0)).unwrap();
        drop(log);
        assert_eq!(RequestLog::open(&path, || 0).unwrap().peek_next_seq(), 1);
        let mode = std::fs::metadata(&path).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
        std::fs::remove_dir_all(dir).unwrap();
    }
}
