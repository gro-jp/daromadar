//! PR-16-06: the probe server against itself over a real loopback socket (spec 16 §2.5 items
//! (a)–(e)), with raw HTTP/1.1 from `std::net::TcpStream` so no HTTP client crate is needed and
//! every byte the server sends is seen.
//!
//! The runner records; it does not judge. Each exchange becomes one `{"record":"exchange",…}`
//! stdout line of the capture (the shape is in [`super::capture`]'s module docs) and the server's
//! own log slice is attached, so `checks::mcp::pr_16_06` can compare status codes, content types,
//! echoed versions and error codes with spec 16 §3. The steps:
//!
//! | step | item | request |
//! |---|---|---|
//! | `legacy-initialize-2025-06-18` | (a), (c) | `initialize` 2025-06-18, no version header |
//! | `legacy-initialize-2025-11-25` | (c) | `initialize` 2025-11-25 |
//! | `legacy-initialize-unknown` | (c) | `initialize` 2099-01-01 (expect 2025-11-25 back) |
//! | `legacy-tools-list` | (a) | `tools/list`, header 2025-11-25 |
//! | `legacy-tools-call-echo` | (a) | `tools/call probe_echo`, header 2025-11-25 |
//! | `legacy-unsupported-header` | (c) | `ping` with header `2024-01-01` (expect 400 `-32600`) |
//! | `modern-discover` | (d) | `server/discover`, 2026-07-28 header, `_meta` and `Mcp-Method` |
//! | `modern-header-mismatch` | (d) | `server/discover` with `_meta` 2025-11-25 under a 2026-07-28 header (expect `-32020`) |
//! | `modern-method-mismatch` | (d) | `tools/list` body with `Mcp-Method: server/discover` (expect `-32020`) |
//! | `modern-name-mismatch` | (d) | `tools/call probe_echo` with `Mcp-Name: probe_big` (expect `-32020`) |
//! | `modern-unsupported-version` | (d) | `server/discover` with `_meta` and header 2099-12-31 (expect `-32022`) |
//! | `modern-tools-list` | (d) | `tools/list` (expect `resultType`, `ttlMs`, `cacheScope`) |
//! | `sse-forced-sleep` | (b) | a legacy `tools/call probe_sleep {seconds: 2}` without a `progressToken`, with the server told to answer `probe_sleep` over SSE |
//! | `sse-forced-modern` | (b) | the same as a 2026-07-28 request |
//! | `sse-closed-early` | (e) | `tools/call probe_sleep {seconds: 3}` with a `progressToken` (so the stream opens at once), connection closed after 500 ms; the server log shows what the handler saw |
//!
//! For (b) the server tries one mechanism per kind of request and logs which one
//! ([`SseMechanism`](crate::probes::server::log::SseMechanism)); the record's `head_ms` (time to the
//! first response byte) shows whether the stream was open before the two-second sleep had ended.
//!
//! Item (e) cannot be observed from the client side alone: whether the handler's cancellation token
//! fired is visible only if the server logs it, so the evaluator reads the server log slice.

use std::collections::BTreeMap;
use std::io::{Read as _, Write as _};
use std::net::TcpStream;
use std::time::{Duration, Instant};

use anyhow::{Context as _, bail};
use serde_json::{Value, json};

use super::capture::Capture;
use super::{ProbeServerPort, VariantOutcome};
use crate::probes::canary::CanaryReport;
use crate::probes::server::ServerControls;
use crate::probes::server::tools::PROBE_SLEEP;

/// The `_meta` key carrying the protocol version in modern requests (spec 16 §3.1).
pub const META_VERSION_KEY: &str = "io.modelcontextprotocol/protocolVersion";

/// The `_meta` key carrying client capabilities in modern requests (spec 16 §3.3).
pub const META_CAPABILITIES_KEY: &str = "io.modelcontextprotocol/clientCapabilities";

/// `probe_sleep.seconds` of the item (b) steps.
pub const SSE_SLEEP_SECONDS: u64 = 2;

/// Read timeout of one exchange.
const EXCHANGE_TIMEOUT: Duration = Duration::from_secs(30);

/// One scripted request.
#[derive(Debug, Clone, PartialEq)]
pub struct Step {
    /// Name of the step (the `step` field of the record).
    pub name: &'static str,
    /// Extra request headers (name, value); `Host`, `Content-Type`, `Accept`, `Content-Length`,
    /// `Connection` and `Authorization` are always sent.
    pub headers: Vec<(&'static str, String)>,
    /// The JSON-RPC body.
    pub body: Value,
    /// Answer tools over SSE during this step.
    pub sse_tools: Vec<String>,
    /// Close the connection this long after sending, instead of reading the whole response.
    pub close_after: Option<Duration>,
}

fn legacy(id: u64, method: &str, params: Value) -> Value {
    json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params})
}

fn modern_params(version: &str, mut params: Value) -> Value {
    if let Some(map) = params.as_object_mut() {
        map.insert(
            "_meta".to_owned(),
            json!({ META_VERSION_KEY: version, META_CAPABILITIES_KEY: {} }),
        );
    }
    params
}

fn init_params(version: &str) -> Value {
    json!({
        "protocolVersion": version,
        "capabilities": {},
        "clientInfo": {"name": "xtask-probe-self-test", "version": "0.0.0"},
    })
}

/// The scripted exchanges (module table).
pub fn steps() -> Vec<Step> {
    let step = |name, headers: Vec<(&'static str, String)>, body| Step {
        name,
        headers,
        body,
        sse_tools: Vec::new(),
        close_after: None,
    };
    let v = |s: &str| s.to_owned();
    let modern = "2026-07-28";
    vec![
        step(
            "legacy-initialize-2025-06-18",
            vec![],
            legacy(1, "initialize", init_params("2025-06-18")),
        ),
        step(
            "legacy-initialize-2025-11-25",
            vec![],
            legacy(2, "initialize", init_params("2025-11-25")),
        ),
        step(
            "legacy-initialize-unknown",
            vec![],
            legacy(3, "initialize", init_params("2099-01-01")),
        ),
        step(
            "legacy-tools-list",
            vec![("MCP-Protocol-Version", v("2025-11-25"))],
            legacy(4, "tools/list", json!({})),
        ),
        step(
            "legacy-tools-call-echo",
            vec![("MCP-Protocol-Version", v("2025-11-25"))],
            legacy(
                5,
                "tools/call",
                json!({"name": "probe_echo", "arguments": {"text": "self-test"}}),
            ),
        ),
        step(
            "legacy-unsupported-header",
            vec![("MCP-Protocol-Version", v("2024-01-01"))],
            legacy(6, "ping", json!({})),
        ),
        step(
            "modern-discover",
            vec![
                ("MCP-Protocol-Version", v(modern)),
                ("Mcp-Method", v("server/discover")),
            ],
            legacy(7, "server/discover", modern_params(modern, json!({}))),
        ),
        step(
            "modern-header-mismatch",
            vec![
                ("MCP-Protocol-Version", v(modern)),
                ("Mcp-Method", v("server/discover")),
            ],
            legacy(8, "server/discover", modern_params("2025-11-25", json!({}))),
        ),
        step(
            "modern-method-mismatch",
            vec![
                ("MCP-Protocol-Version", v(modern)),
                ("Mcp-Method", v("server/discover")),
            ],
            legacy(9, "tools/list", modern_params(modern, json!({}))),
        ),
        step(
            "modern-name-mismatch",
            vec![
                ("MCP-Protocol-Version", v(modern)),
                ("Mcp-Method", v("tools/call")),
                ("Mcp-Name", v("probe_big")),
            ],
            legacy(
                10,
                "tools/call",
                modern_params(
                    modern,
                    json!({"name": "probe_echo", "arguments": {"text": "x"}}),
                ),
            ),
        ),
        step(
            "modern-unsupported-version",
            vec![
                ("MCP-Protocol-Version", v("2099-12-31")),
                ("Mcp-Method", v("server/discover")),
            ],
            legacy(
                11,
                "server/discover",
                modern_params("2099-12-31", json!({})),
            ),
        ),
        step(
            "modern-tools-list",
            vec![
                ("MCP-Protocol-Version", v(modern)),
                ("Mcp-Method", v("tools/list")),
            ],
            legacy(12, "tools/list", modern_params(modern, json!({}))),
        ),
        Step {
            sse_tools: vec![PROBE_SLEEP.to_owned()],
            ..step(
                "sse-forced-sleep",
                vec![("MCP-Protocol-Version", v("2025-11-25"))],
                legacy(
                    13,
                    "tools/call",
                    json!({"name": PROBE_SLEEP, "arguments": {"seconds": SSE_SLEEP_SECONDS}}),
                ),
            )
        },
        Step {
            sse_tools: vec![PROBE_SLEEP.to_owned()],
            ..step(
                "sse-forced-modern",
                vec![
                    ("MCP-Protocol-Version", v(modern)),
                    ("Mcp-Method", v("tools/call")),
                    ("Mcp-Name", v(PROBE_SLEEP)),
                ],
                legacy(
                    15,
                    "tools/call",
                    modern_params(
                        modern,
                        json!({"name": PROBE_SLEEP, "arguments": {"seconds": SSE_SLEEP_SECONDS}}),
                    ),
                ),
            )
        },
        Step {
            sse_tools: vec![PROBE_SLEEP.to_owned()],
            close_after: Some(Duration::from_millis(500)),
            ..step(
                "sse-closed-early",
                vec![("MCP-Protocol-Version", v("2025-11-25"))],
                legacy(
                    14,
                    "tools/call",
                    json!({
                        "name": PROBE_SLEEP,
                        "arguments": {"seconds": 3},
                        "_meta": {"progressToken": "self-test-e"},
                    }),
                ),
            )
        },
    ]
}

/// The request bytes of one step (the token appears only here, on the loopback socket).
pub fn request_bytes(port: u16, token: &str, step: &Step) -> String {
    let body = step.body.to_string();
    let mut head = format!(
        "POST /mcp HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nContent-Type: application/json\r\n\
         Accept: application/json, text/event-stream\r\nAuthorization: Bearer {token}\r\n\
         Content-Length: {}\r\nConnection: close\r\n",
        body.len()
    );
    for (name, value) in &step.headers {
        head.push_str(name);
        head.push_str(": ");
        head.push_str(value);
        head.push_str("\r\n");
    }
    head.push_str("\r\n");
    head.push_str(&body);
    head
}

/// A parsed HTTP response.
#[derive(Debug, Clone, PartialEq)]
pub struct HttpResponse {
    /// Status code.
    pub status: u16,
    /// Header names lowercased; repeated values joined with `", "`.
    pub headers: BTreeMap<String, String>,
    /// True for `text/event-stream`.
    pub stream: bool,
    /// The JSON body, the array of SSE `data:` payloads, the text, or `null` when empty.
    pub body: Value,
}

/// Decodes a `Transfer-Encoding: chunked` body (a truncated body keeps what arrived).
fn dechunk(mut bytes: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    loop {
        let Some(line_end) = bytes.windows(2).position(|w| w == b"\r\n") else {
            return out;
        };
        let size_text = String::from_utf8_lossy(&bytes[..line_end]);
        let size_text = size_text.split(';').next().unwrap_or("").trim();
        let Ok(size) = usize::from_str_radix(size_text, 16) else {
            return out;
        };
        bytes = &bytes[line_end + 2..];
        if size == 0 {
            return out;
        }
        let take = size.min(bytes.len());
        out.extend_from_slice(&bytes[..take]);
        bytes = &bytes[take..];
        if bytes.starts_with(b"\r\n") {
            bytes = &bytes[2..];
        }
    }
}

/// The parsed `data:` payloads of an SSE body, in order (comments and keep-alives dropped; a
/// payload that is not JSON is kept as a string).
pub fn sse_payloads(text: &str) -> Vec<Value> {
    let mut out = Vec::new();
    let normalized = text.replace("\r\n", "\n");
    for event in normalized.split("\n\n") {
        let data: Vec<&str> = event
            .lines()
            .filter_map(|l| l.strip_prefix("data:"))
            .map(|d| d.strip_prefix(' ').unwrap_or(d))
            .collect();
        if data.is_empty() {
            continue;
        }
        let joined = data.join("\n");
        out.push(serde_json::from_str(&joined).unwrap_or(Value::String(joined)));
    }
    out
}

/// Parses raw response bytes (status line, headers, body; chunked bodies decoded).
///
/// # Errors
///
/// Fails when there is no complete status line and header block.
pub fn parse_response(raw: &[u8]) -> anyhow::Result<HttpResponse> {
    let Some(split) = raw.windows(4).position(|w| w == b"\r\n\r\n") else {
        bail!(
            "no complete HTTP header block ({} bytes received)",
            raw.len()
        );
    };
    let head = String::from_utf8_lossy(&raw[..split]);
    let mut lines = head.split("\r\n");
    let status_line = lines.next().unwrap_or("");
    let status: u16 = status_line
        .split_whitespace()
        .nth(1)
        .and_then(|s| s.parse().ok())
        .with_context(|| format!("bad status line {status_line:?}"))?;
    let mut headers: BTreeMap<String, String> = BTreeMap::new();
    for line in lines {
        if let Some((name, value)) = line.split_once(':') {
            let name = name.trim().to_ascii_lowercase();
            let value = value.trim().to_owned();
            headers
                .entry(name)
                .and_modify(|v| {
                    v.push_str(", ");
                    v.push_str(&value);
                })
                .or_insert(value);
        }
    }
    let mut body = raw[split + 4..].to_vec();
    if headers
        .get("transfer-encoding")
        .is_some_and(|v| v.to_ascii_lowercase().contains("chunked"))
    {
        body = dechunk(&body);
    }
    let stream = headers
        .get("content-type")
        .is_some_and(|v| v.starts_with("text/event-stream"));
    let text = String::from_utf8_lossy(&body).into_owned();
    let body = if stream {
        Value::Array(sse_payloads(&text))
    } else if body.is_empty() {
        Value::Null
    } else {
        serde_json::from_slice(&body).unwrap_or(Value::String(text))
    };
    Ok(HttpResponse {
        status,
        headers,
        stream,
        body,
    })
}

/// Sends one step and reads the response (or closes early). Returns it with the time to its first byte.
fn exchange(
    port: u16,
    token: &str,
    step: &Step,
) -> anyhow::Result<(HttpResponse, Option<Duration>)> {
    let mut stream = TcpStream::connect(("127.0.0.1", port))
        .with_context(|| format!("connecting to 127.0.0.1:{port}"))?;
    stream
        .set_read_timeout(Some(EXCHANGE_TIMEOUT))
        .context("setting the read timeout")?;
    stream
        .write_all(request_bytes(port, token, step).as_bytes())
        .context("sending the request")?;
    let sent = Instant::now();
    let mut head = None;
    let mut raw = Vec::new();
    if let Some(after) = step.close_after {
        stream
            .set_read_timeout(Some(after))
            .context("setting the read timeout")?;
        let deadline = Instant::now() + after;
        let mut buf = [0u8; 4096];
        while Instant::now() < deadline {
            match stream.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => {
                    head.get_or_insert_with(|| sent.elapsed());
                    raw.extend_from_slice(&buf[..n]);
                }
                Err(err)
                    if matches!(
                        err.kind(),
                        std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                    ) =>
                {
                    break;
                }
                Err(err) => return Err(err).context("reading the response"),
            }
        }
        drop(stream);
    } else {
        let mut first = [0u8; 4096];
        let n = stream.read(&mut first).context("reading the response")?;
        head = (n > 0).then(|| sent.elapsed());
        raw.extend_from_slice(&first[..n]);
        stream
            .read_to_end(&mut raw)
            .context("reading the response")?;
    }
    Ok((parse_response(&raw)?, head))
}

/// Runs every step against the server and returns the capture.
///
/// # Errors
///
/// Fails only when the server log cannot be read or the controls cannot be set; a failed exchange
/// is a record, not an error.
pub fn run(
    probe: &str,
    variant: &str,
    server: &dyn ProbeServerPort,
    cli_version: &str,
    interrupt: &super::interrupt::Interrupt,
) -> anyhow::Result<VariantOutcome> {
    let mark = server.log_mark()?;
    let t0 = Instant::now();
    let mut stdout = Vec::new();
    let mut notes = Vec::new();
    let token = server.token().expose().to_owned();
    for step in steps() {
        interrupt.check()?;
        server.set_controls(ServerControls {
            sse_tools: step.sse_tools.clone(),
            ..ServerControls::default()
        })?;
        let started = Instant::now();
        let request_headers: BTreeMap<&str, &str> =
            step.headers.iter().map(|(k, v)| (*k, v.as_str())).collect();
        let record = match exchange(server.port(), &token, &step) {
            Ok((response, head)) => json!({
                "record": "exchange",
                "step": step.name,
                "request": {"headers": request_headers, "body": step.body},
                "status": response.status,
                "headers": response.headers,
                "stream": response.stream,
                "body": response.body,
                "head_ms": head.map(super::millis),
                "elapsed_ms": u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX),
            }),
            Err(err) => json!({
                "record": "exchange",
                "step": step.name,
                "request": {"headers": request_headers, "body": step.body},
                "error": format!("{err:#}"),
            }),
        };
        stdout.push(
            record
                .to_string()
                .replace(&token, crate::probes::server::log::REDACTED),
        );
    }
    server.set_controls(ServerControls::default())?;
    // Give the early-closed SSE handler time to finish so its log entry is in the slice.
    std::thread::sleep(Duration::from_secs(4));
    notes.push(
        "item (e) is read from the server log: the client only sees the connection it closed"
            .to_owned(),
    );
    let server_log = server.finish_log(mark)?;
    let total = u64::try_from(t0.elapsed().as_millis()).unwrap_or(u64::MAX);
    let capture = Capture {
        probe: probe.to_owned(),
        variant: variant.to_owned(),
        recipe: "server_self_test".to_owned(),
        cli_version: cli_version.to_owned(),
        argv: Vec::new(),
        turn_dir: std::path::PathBuf::new(),
        stdin: Vec::new(),
        stdout,
        stderr: String::new(),
        exit: None,
        signals: Vec::new(),
        timed_out: false,
        timings: super::capture::Timings {
            exited_ms: Some(total),
            ..super::capture::Timings::default()
        },
        spawned_at_ms: None,
        server_log,
        canaries: CanaryReport::default(),
        incomplete: Vec::new(),
        source: None,
    };
    Ok(VariantOutcome {
        capture,
        extra: super::capture::VariantExtra {
            cli: "probe-server".to_owned(),
            notes,
            ..super::capture::VariantExtra::default()
        },
        problems: Vec::new(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_step_is_a_post_with_the_required_headers() {
        let steps = steps();
        assert_eq!(steps.len(), 15);
        let names: std::collections::BTreeSet<_> = steps.iter().map(|s| s.name).collect();
        assert_eq!(names.len(), steps.len(), "step names are unique");
        let request = request_bytes(4123, "dmcp_T", &steps[6]);
        assert!(request.starts_with("POST /mcp HTTP/1.1\r\nHost: 127.0.0.1:4123\r\n"));
        assert!(request.contains("Authorization: Bearer dmcp_T\r\n"));
        assert!(request.contains("MCP-Protocol-Version: 2026-07-28\r\n"));
        assert!(request.contains("Mcp-Method: server/discover\r\n"));
        let body = &request[request.find("\r\n\r\n").unwrap() + 4..];
        let value: Value = serde_json::from_str(body).unwrap();
        assert_eq!(value["params"]["_meta"][META_VERSION_KEY], "2026-07-28");
        assert!(request.contains(&format!("Content-Length: {}\r\n", body.len())));
    }

    #[test]
    fn json_chunked_and_sse_responses_parse() {
        let json_resp = b"HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: 8\r\n\r\n{\"a\":1}\n";
        let r = parse_response(json_resp).unwrap();
        assert_eq!((r.status, r.stream), (200, false));
        assert_eq!(r.body, json!({"a": 1}));

        let chunked = b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nTransfer-Encoding: chunked\r\n\r\n6\r\n: ping\r\n1e\r\n\n\ndata: {\"id\":1,\"result\":{}}\n\n\r\n0\r\n\r\n";
        let r = parse_response(chunked).unwrap();
        assert!(r.stream);
        assert_eq!(r.body, json!([{"id": 1, "result": {}}]));
        assert_eq!(r.headers["transfer-encoding"], "chunked");

        let empty = b"HTTP/1.1 401 Unauthorized\r\nWWW-Authenticate: Bearer error=\"invalid_token\"\r\n\r\n";
        let r = parse_response(empty).unwrap();
        assert_eq!((r.status, r.body.clone()), (401, Value::Null));
        assert!(r.headers["www-authenticate"].contains("invalid_token"));

        assert!(parse_response(b"HTTP/1.1 200").is_err());
    }

    #[test]
    fn sse_payloads_join_multi_line_data_and_drop_comments() {
        let text = ": keep-alive\n\nevent: message\ndata: {\"a\":\ndata: 1}\n\ndata: plain\n\n";
        assert_eq!(sse_payloads(text), [json!({"a": 1}), json!("plain")]);
    }
}
