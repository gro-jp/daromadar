//! In-process conformance tests of the probe server (spec 11 Tests: `probes server` conformance):
//! every exchange goes through [`super::pipeline::serve`] with an `http::Request`, no socket, an
//! injected clock and a fake sleeper (no real sleeps). The `slow` module repeats the core over a
//! real loopback socket.

use std::future::Future;
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::body::Body;
use axum::http::{HeaderMap, Request, StatusCode};
use serde_json::{Value, json};

use super::log::{AuthSeen, Direction, LogEntry, REDACTED, RequestLog, SseMechanism, read_log};
use super::perimeter::Rejection;
use super::pipeline::{Shared, read_body, serve};
use super::tools::{
    OPEN_NOTIFICATION, PROBE_BIG, PROBE_ECHO, PROBE_EFFECT, PROBE_SLEEP, PROBE_SLOW_EFFECT,
    Sleeper, TOOLS, probe_big_tail, sleep_or_cancel,
};
use super::{
    DISCOVER_TTL_MS, Deps, DropCall, PROTOCOL_VERSIONS, ProbeToken, ServerConfig, ServerControls,
    build,
};

/// The port the perimeter is told it is bound to (no socket is opened).
const PORT: u16 = 4123;
const HOST: &str = "127.0.0.1:4123";
const ACCEPT: &str = "application/json, text/event-stream";
const MODERN: &str = "2026-07-28";

/// A sleeper that returns at once and records what it was asked for.
#[derive(Debug, Default)]
struct RecordingSleeper {
    calls: Mutex<Vec<Duration>>,
}

impl Sleeper for RecordingSleeper {
    fn sleep(&self, duration: Duration) -> Pin<Box<dyn Future<Output = ()> + Send + 'static>> {
        self.calls.lock().unwrap().push(duration);
        Box::pin(std::future::ready(()))
    }
}

/// A sleeper that never returns (cancellation tests).
#[derive(Debug, Default)]
struct NeverSleeper;

impl Sleeper for NeverSleeper {
    fn sleep(&self, _duration: Duration) -> Pin<Box<dyn Future<Output = ()> + Send + 'static>> {
        Box::pin(std::future::pending())
    }
}

struct Fixture {
    shared: Arc<Shared>,
    dir: PathBuf,
    token: ProbeToken,
    sleeper: Arc<RecordingSleeper>,
    runtime: tokio::runtime::Runtime,
}

struct Reply {
    status: StatusCode,
    headers: HeaderMap,
    body: Vec<u8>,
}

impl Reply {
    fn json(&self) -> Value {
        serde_json::from_slice(&self.body)
            .unwrap_or_else(|e| panic!("not JSON ({e}): {}", String::from_utf8_lossy(&self.body)))
    }

    /// The parsed `data:` payloads of an SSE body.
    fn events(&self) -> Vec<Value> {
        String::from_utf8_lossy(&self.body)
            .lines()
            .filter_map(|line| line.strip_prefix("data:"))
            .map(|data| serde_json::from_str(data.trim()).unwrap())
            .collect()
    }
}

fn fixture_with(allowed_origins: Vec<String>, sleeper: Option<Arc<dyn Sleeper>>) -> Fixture {
    let dir = crate::verify::exec::scratch_dir("probe-server");
    let token = ProbeToken::from_bytes(&[42; 32]);
    let config = ServerConfig {
        port: 0,
        token: token.clone(),
        allowed_origins,
        log_path: dir.join("server.jsonl"),
        effect_path: dir.join("server.effects"),
        controls: ServerControls::default(),
    };
    let recording = Arc::new(RecordingSleeper::default());
    let deps = Deps {
        sleeper: sleeper.unwrap_or_else(|| recording.clone()),
        clock: || 1_000,
    };
    let log = Arc::new(RequestLog::open(&config.log_path, deps.clock).unwrap());
    let shared = Arc::new(build(&config, PORT, log, &deps).unwrap());
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    Fixture {
        shared,
        dir,
        token,
        sleeper: recording,
        runtime,
    }
}

fn fixture() -> Fixture {
    fixture_with(Vec::new(), None)
}

impl Fixture {
    fn bearer(&self) -> String {
        format!("Bearer {}", self.token.expose())
    }

    /// Sends one request through the pipeline and reads the whole response.
    fn send(&self, request: Request<Body>) -> Reply {
        let shared = Arc::clone(&self.shared);
        self.runtime.block_on(async move {
            let response = serve(shared, request).await;
            let (head, body) = response.into_parts();
            let body = read_body(body, usize::MAX).await.unwrap();
            // Let a deferred SSE log writer run.
            for _ in 0..8 {
                tokio::task::yield_now().await;
            }
            Reply {
                status: head.status,
                headers: head.headers,
                body,
            }
        })
    }

    /// A valid POST /mcp with extra headers.
    fn post_with(&self, extra: &[(&str, &str)], body: &Value) -> Reply {
        let mut builder = Request::builder()
            .method("POST")
            .uri("/mcp")
            .header("host", HOST)
            .header("authorization", self.bearer())
            .header("content-type", "application/json")
            .header("accept", ACCEPT);
        for (name, value) in extra {
            builder = builder.header(*name, *value);
        }
        self.send(builder.body(Body::from(body.to_string())).unwrap())
    }

    fn post(&self, body: &Value) -> Reply {
        self.post_with(&[], body)
    }

    /// A legacy `tools/call` (no protocol header, as after a 2025-11-25 initialize).
    fn call(&self, name: &str, arguments: &Value) -> Value {
        let reply = self.post(&json!({
            "jsonrpc": "2.0", "id": 7, "method": "tools/call",
            "params": {"name": name, "arguments": arguments},
        }));
        assert_eq!(
            reply.status,
            200,
            "{}",
            String::from_utf8_lossy(&reply.body)
        );
        reply.json()
    }

    fn log(&self) -> Vec<LogEntry> {
        read_log(&self.shared.log.path).unwrap()
    }

    fn log_text(&self) -> String {
        std::fs::read_to_string(&self.shared.log.path).unwrap()
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

fn initialize(version: &str) -> Value {
    json!({
        "jsonrpc": "2.0", "id": 1, "method": "initialize",
        "params": {
            "protocolVersion": version,
            "capabilities": {},
            "clientInfo": {"name": "conformance", "version": "0"},
        },
    })
}

fn modern_meta() -> Value {
    json!({
        "io.modelcontextprotocol/protocolVersion": MODERN,
        "io.modelcontextprotocol/clientCapabilities": {},
        "io.modelcontextprotocol/clientInfo": {"name": "conformance", "version": "0"},
    })
}

#[test]
fn legacy_initialize_answers_a_served_version_without_a_session() {
    let fx = fixture();
    for (asked, answered) in [
        ("2025-11-25", "2025-11-25"),
        ("2025-06-18", "2025-06-18"),
        ("2024-01-01", super::LATEST_LEGACY_VERSION),
    ] {
        let reply = fx.post(&initialize(asked));
        assert_eq!(reply.status, 200);
        assert_eq!(reply.headers["content-type"], "application/json");
        assert_eq!(reply.headers["cache-control"], "no-store");
        assert!(!reply.headers.contains_key("mcp-session-id"));
        let result = &reply.json()["result"];
        assert_eq!(result["protocolVersion"], answered, "asked {asked}");
        assert_eq!(
            result["capabilities"],
            json!({"tools": {"listChanged": false}})
        );
        assert_eq!(result["serverInfo"]["name"], "daromadar");
    }
}

#[test]
fn modern_discover_lists_the_served_revisions_with_cache_hints() {
    let fx = fixture();
    let reply = fx.post_with(
        &[
            ("mcp-protocol-version", MODERN),
            ("mcp-method", "server/discover"),
        ],
        &json!({
            "jsonrpc": "2.0", "id": 2, "method": "server/discover",
            "params": {"_meta": modern_meta()},
        }),
    );
    assert_eq!(
        reply.status,
        200,
        "{}",
        String::from_utf8_lossy(&reply.body)
    );
    let result = &reply.json()["result"];
    assert_eq!(result["supportedVersions"], json!(PROTOCOL_VERSIONS));
    assert_eq!(result["ttlMs"], DISCOVER_TTL_MS);
    assert_eq!(result["cacheScope"], "private");
    assert_eq!(result["resultType"], "complete");
    assert_eq!(
        result["capabilities"],
        json!({"tools": {"listChanged": false}})
    );
}

#[test]
fn tools_list_has_every_tool_with_all_four_annotations() {
    let fx = fixture();
    let legacy = fx.post(&json!({"jsonrpc": "2.0", "id": 3, "method": "tools/list"}));
    assert_eq!(legacy.status, 200);
    let result = &legacy.json()["result"];
    assert!(result.get("nextCursor").is_none());
    assert!(result.get("ttlMs").is_none() && result.get("resultType").is_none());
    let tools = result["tools"].as_array().unwrap();
    assert_eq!(tools.len(), TOOLS.len());
    for (tool, def) in tools.iter().zip(TOOLS) {
        assert_eq!(tool["name"], def.name);
        assert_eq!(tool["title"], def.title);
        assert_eq!(tool["description"], def.description);
        let schema: Value = serde_json::from_str(def.input_schema).unwrap();
        assert_eq!(tool["inputSchema"], schema);
        assert_eq!(
            tool["annotations"],
            json!({
                "readOnlyHint": def.annotations.read_only,
                "destructiveHint": def.annotations.destructive,
                "idempotentHint": def.annotations.idempotent,
                "openWorldHint": def.annotations.open_world,
            }),
            "{}",
            def.name
        );
        assert!(tool.get("outputSchema").is_none() && tool.get("_meta").is_none());
    }

    let modern = fx.post_with(
        &[
            ("mcp-protocol-version", MODERN),
            ("mcp-method", "tools/list"),
        ],
        &json!({
            "jsonrpc": "2.0", "id": 4, "method": "tools/list",
            "params": {"_meta": modern_meta()},
        }),
    );
    assert_eq!(
        modern.status,
        200,
        "{}",
        String::from_utf8_lossy(&modern.body)
    );
    let result = &modern.json()["result"];
    assert_eq!(result["resultType"], "complete");
    assert_eq!(result["ttlMs"], DISCOVER_TTL_MS);
    assert_eq!(result["tools"].as_array().unwrap().len(), TOOLS.len());
}

#[test]
fn tools_call_runs_each_probe_tool() {
    let fx = fixture();
    let echo = &fx.call(PROBE_ECHO, &json!({"text": "PC-1"}))["result"];
    assert_eq!(
        echo["content"],
        json!([{"type": "text", "text": "text-view: PC-1"}])
    );
    assert_eq!(
        echo["structuredContent"],
        json!({"view": "structured", "text": "PC-1"})
    );
    assert_eq!(echo["isError"], false);
    assert!(echo.get("resultType").is_none(), "legacy result");

    let sleep = &fx.call(PROBE_SLEEP, &json!({"seconds": 25}))["result"];
    assert_eq!(sleep["content"][0]["text"], "slept 25 s");
    assert_eq!(sleep["structuredContent"], json!({"slept_seconds": 25}));
    assert_eq!(*fx.sleeper.calls.lock().unwrap(), [Duration::from_secs(25)]);

    let big = &fx.call(PROBE_BIG, &json!({"chars": 49_000}))["result"];
    let text = big["content"][0]["text"].as_str().unwrap();
    assert_eq!(text.chars().count(), 49_000);
    assert!(text.ends_with(&probe_big_tail(49_000)) && text.ends_with("Z0049000"));
    assert!(big.get("structuredContent").is_none());

    for line in ["first", "first"] {
        let effect = &fx.call(PROBE_EFFECT, &json!({"line": line}))["result"];
        assert_eq!(effect["content"][0]["text"], "appended");
        assert_eq!(effect["isError"], false);
    }
    let written = std::fs::read_to_string(fx.dir.join("server.effects")).unwrap();
    assert_eq!(
        written, "first\nfirst\n",
        "not idempotent: every call appends"
    );

    let unknown = fx.call("probe_nope", &json!({}));
    assert_eq!(unknown["error"]["code"], -32602);
    assert_eq!(unknown["error"]["message"], "unknown tool: probe_nope");

    for (name, arguments) in [
        (PROBE_ECHO, json!({})),
        (PROBE_ECHO, json!({"text": "x", "extra": 1})),
        (PROBE_SLEEP, json!({"seconds": 601})),
        (PROBE_BIG, json!({"chars": 0})),
        (PROBE_EFFECT, json!({"line": "two\nlines"})),
    ] {
        let bad = &fx.call(name, &arguments)["result"];
        assert_eq!(bad["isError"], true, "{name} {arguments}");
        assert_eq!(bad["structuredContent"]["status"], "invalid_arguments");
    }
}

#[test]
fn modern_tools_call_carries_result_type() {
    let fx = fixture();
    let reply = fx.post_with(
        &[
            ("mcp-protocol-version", MODERN),
            ("mcp-method", "tools/call"),
            ("mcp-name", PROBE_ECHO),
        ],
        &json!({
            "jsonrpc": "2.0", "id": 5, "method": "tools/call",
            "params": {"name": PROBE_ECHO, "arguments": {"text": "m"}, "_meta": modern_meta()},
        }),
    );
    assert_eq!(
        reply.status,
        200,
        "{}",
        String::from_utf8_lossy(&reply.body)
    );
    let result = &reply.json()["result"];
    assert_eq!(result["resultType"], "complete");
    assert_eq!(result["structuredContent"]["text"], "m");
}

#[test]
fn bad_bearers_get_401_and_the_log_never_holds_a_token() {
    let fx = fixture();
    let wrong = format!("Bearer {}", ProbeToken::from_bytes(&[1; 32]).expose());
    let cases: [(Option<&str>, AuthSeen); 3] = [
        (None, AuthSeen::Missing),
        (Some(wrong.as_str()), AuthSeen::Wrong),
        (Some("Bearer  two-spaces"), AuthSeen::Malformed),
    ];
    for (authorization, _) in &cases {
        let mut builder = Request::builder()
            .method("POST")
            .uri("/mcp")
            .header("host", HOST)
            .header("content-type", "application/json")
            .header("accept", ACCEPT);
        if let Some(value) = authorization {
            builder = builder.header("authorization", *value);
        }
        let reply = fx.send(
            builder
                .body(Body::from(initialize("2025-11-25").to_string()))
                .unwrap(),
        );
        assert_eq!(reply.status, 401);
        assert_eq!(
            reply.headers["www-authenticate"],
            "Bearer error=\"invalid_token\""
        );
        assert!(reply.body.is_empty());
    }
    let ok = fx.post(&initialize("2025-11-25"));
    assert_eq!(ok.status, 200);

    let log = fx.log();
    let requests: Vec<&LogEntry> = log.iter().filter(|e| e.dir == Direction::C2s).collect();
    let seen: Vec<AuthSeen> = requests.iter().map(|e| e.auth.unwrap()).collect();
    let mut expected: Vec<AuthSeen> = cases.iter().map(|(_, a)| *a).collect();
    expected.push(AuthSeen::Valid);
    assert_eq!(seen, expected);
    assert_eq!(requests[3].headers["authorization"], REDACTED);
    assert_eq!(
        requests[3].body["method"], "initialize",
        "rejected bodies are logged too"
    );
    let statuses: Vec<u16> = log
        .iter()
        .filter(|e| e.dir == Direction::S2c)
        .map(|e| e.status.unwrap())
        .collect();
    assert_eq!(statuses, [401, 401, 401, 200]);
    let text = fx.log_text();
    assert!(!text.contains(fx.token.expose()));
    assert!(!text.contains(&wrong[7..]));
    assert!(!text.contains("two-spaces"));
}

#[test]
fn foreign_host_and_origin_get_403() {
    let fx = fixture_with(vec!["http://127.0.0.1:3939".to_owned()], None);
    for (host, origin, message) in [
        ("127.0.0.1:4124", None, Some("forbidden host")),
        ("evil.example:4123", None, Some("forbidden host")),
        (HOST, Some("http://evil.example"), Some("forbidden origin")),
        (
            HOST,
            Some("http://127.0.0.1:3939/"),
            Some("forbidden origin"),
        ),
        ("LOCALHOST:4123", Some("http://127.0.0.1:3939"), None),
    ] {
        let mut builder = Request::builder()
            .method("POST")
            .uri("/mcp")
            .header("host", host)
            .header("authorization", fx.bearer())
            .header("content-type", "application/json")
            .header("accept", ACCEPT);
        if let Some(origin) = origin {
            builder = builder.header("origin", origin);
        }
        let reply = fx.send(
            builder
                .body(Body::from(initialize("2025-11-25").to_string()))
                .unwrap(),
        );
        match message {
            Some(message) => {
                assert_eq!(reply.status, 403, "{host} {origin:?}");
                assert_eq!(
                    reply.json(),
                    json!({"jsonrpc": "2.0", "error": {"code": -32600, "message": message}})
                );
            }
            None => assert_eq!(
                reply.status,
                200,
                "{}",
                String::from_utf8_lossy(&reply.body)
            ),
        }
    }
}

#[test]
fn the_other_perimeter_checks_answer_in_spec_order_and_are_logged() {
    let fx = fixture();
    let get = |path: &str| {
        fx.send(
            Request::builder()
                .method("GET")
                .uri(path)
                .header("host", HOST)
                .body(Body::empty())
                .unwrap(),
        )
    };
    let well_known = get("/.well-known/oauth-protected-resource");
    assert_eq!(well_known.status, 404);
    assert!(well_known.body.is_empty());
    let method = get("/mcp");
    assert_eq!(method.status, 405);
    assert_eq!(method.headers["allow"], "POST");

    let text = fx.post_with(&[("content-type", "text/plain")], &json!({}));
    assert_eq!(text.status, 415);
    let huge = fx.send(
        Request::builder()
            .method("POST")
            .uri("/mcp")
            .header("host", HOST)
            .header("authorization", fx.bearer())
            .header("content-type", "application/json")
            .body(Body::from(vec![b' '; super::MAX_REQUEST_BYTES + 1]))
            .unwrap(),
    );
    assert_eq!(huge.status, 413);
    let batch = fx.post(&json!([{"jsonrpc": "2.0", "id": 1, "method": "ping"}]));
    assert_eq!(batch.status, 400);
    assert_eq!(
        batch.json()["error"]["message"],
        "batching is not supported"
    );
    let parse = fx.send(
        Request::builder()
            .method("POST")
            .uri("/mcp")
            .header("host", HOST)
            .header("authorization", fx.bearer())
            .header("content-type", "application/json")
            .body(Body::from("{not json"))
            .unwrap(),
    );
    assert_eq!(parse.status, 400);
    assert_eq!(parse.json()["error"]["code"], -32700);
    let cancelled = fx.post(&json!({
        "jsonrpc": "2.0", "method": "notifications/cancelled",
        "params": {"requestId": 7, "reason": "interrupted"},
    }));
    assert_eq!(cancelled.status, 202);
    assert!(cancelled.body.is_empty());

    let log = fx.log();
    let statuses: Vec<u16> = log.iter().filter_map(|e| e.status).collect();
    assert_eq!(statuses, [404, 405, 415, 413, 400, 400, 202]);
    let paths: Vec<&str> = log.iter().filter_map(|e| e.path.as_deref()).collect();
    assert_eq!(paths[0], "/.well-known/oauth-protected-resource");
    let oversize = log.iter().find(|e| e.oversize).unwrap();
    assert_eq!(oversize.body, Value::Null);
    let notification = log
        .iter()
        .find(|e| e.body["method"] == "notifications/cancelled")
        .unwrap();
    assert_eq!(
        notification.body["params"]["requestId"], 7,
        "PR-16-12 reads this"
    );
    for (i, entry) in log.iter().enumerate() {
        assert_eq!(entry.seq, i as u64);
        assert_eq!(entry.t_ms, 1_000);
    }
    for response in log.iter().filter(|e| e.dir == Direction::S2c) {
        let request = &log[usize::try_from(response.request_seq.unwrap()).unwrap()];
        assert_eq!(request.dir, Direction::C2s);
        assert_eq!(response.headers["cache-control"], "no-store");
    }
}

#[test]
fn a_forced_rejection_answers_every_mcp_request() {
    let fx = fixture();
    *fx.shared.controls.write().unwrap() = ServerControls {
        forced_rejection: Some(Rejection::ForbiddenOrigin),
        ..ServerControls::default()
    };
    let reply = fx.post(&initialize("2025-11-25"));
    assert_eq!(reply.status, 403);
    assert_eq!(reply.json()["error"]["message"], "forbidden origin");
    *fx.shared.controls.write().unwrap() = ServerControls::default();
    assert_eq!(fx.post(&initialize("2025-11-25")).status, 200);
}

#[test]
fn the_slow_effect_is_offered_only_while_its_switch_is_on() {
    let fx = fixture();
    let names = || -> Vec<String> {
        let reply = fx
            .post(&json!({"jsonrpc": "2.0", "id": 3, "method": "tools/list"}))
            .json();
        let tools = reply["result"]["tools"].as_array().unwrap().clone();
        tools
            .iter()
            .map(|t| t["name"].as_str().unwrap().to_owned())
            .collect()
    };
    let arguments = json!({"line": "slow", "seconds": 30});
    assert_eq!(names(), super::tools::expected_tools());
    assert_eq!(
        fx.call(PROBE_SLOW_EFFECT, &arguments)["error"]["code"],
        -32602
    );
    assert!(!fx.dir.join("server.effects").exists());

    fx.shared.controls.write().unwrap().slow_effect = true;
    assert_eq!(names().last().unwrap(), PROBE_SLOW_EFFECT);
    assert_eq!(names().len(), TOOLS.len() + 1);
    let listed = fx
        .post(&json!({"jsonrpc": "2.0", "id": 3, "method": "tools/list"}))
        .json();
    assert_eq!(
        listed["result"]["tools"][TOOLS.len()]["annotations"],
        json!({"readOnlyHint": false, "destructiveHint": true, "idempotentHint": false, "openWorldHint": false})
    );
    let result = fx.call(PROBE_SLOW_EFFECT, &arguments);
    assert_eq!(result["result"]["isError"], false, "{result}");
    assert_eq!(*fx.sleeper.calls.lock().unwrap(), [Duration::from_secs(30)]);
    for bad in [
        json!({"line": "x"}),
        json!({"line": "x", "seconds": 601}),
        json!({"line": "x", "seconds": 1, "z": 1}),
    ] {
        assert_eq!(
            fx.call(PROBE_SLOW_EFFECT, &bad)["result"]["isError"],
            true,
            "{bad}"
        );
    }
    let effects = std::fs::read_to_string(fx.dir.join("server.effects")).unwrap();
    assert_eq!(effects, "slow\n", "one line per accepted call");
}

#[test]
fn the_schema_tools_are_offered_only_while_their_switch_is_on_and_do_nothing() {
    let fx = fixture();
    let listed = || -> Vec<Value> {
        let reply = fx
            .post(&json!({"jsonrpc": "2.0", "id": 3, "method": "tools/list"}))
            .json();
        reply["result"]["tools"].as_array().unwrap().clone()
    };
    let exec = "probe_schema_workspace_exec";
    let arguments = json!({"command": "true", "env": {"PROBE": "1"}});
    assert_eq!(listed().len(), TOOLS.len());
    assert_eq!(fx.call(exec, &arguments)["error"]["code"], -32602);

    fx.shared.controls.write().unwrap().schema_tools = true;
    let tools = listed();
    let names: Vec<&str> = tools.iter().map(|t| t["name"].as_str().unwrap()).collect();
    assert_eq!(names[..TOOLS.len()], super::tools::expected_tools());
    assert_eq!(names[TOOLS.len()..], super::schemas::schema_tool_names());
    let published = super::schemas::published().unwrap();
    let (_, schema) = published
        .iter()
        .find(|(n, _)| n == "workspace_exec")
        .unwrap();
    let offered = tools.iter().find(|t| t["name"] == exec).unwrap();
    assert_eq!(offered["inputSchema"], Value::Object(schema.clone()));
    assert_eq!(
        offered["annotations"],
        json!({"readOnlyHint": true, "destructiveHint": false, "idempotentHint": true, "openWorldHint": false})
    );
    for args in [arguments, json!({"anything": [1, 2]})] {
        let result = fx.call(exec, &args);
        assert_eq!(result["result"]["isError"], false, "{result}");
        assert_eq!(
            result["result"]["content"][0]["text"],
            super::schemas::SCHEMA_TOOL_TEXT
        );
    }
    assert!(!fx.dir.join("server.effects").exists());
    fx.shared.controls.write().unwrap().schema_tools = false;
    assert_eq!(listed().len(), TOOLS.len());
}

#[test]
fn only_the_first_running_call_is_dropped_and_a_fast_one_keeps_its_answer() {
    // The tool never ends, the drop comes at once.
    let fx = fixture_with(Vec::new(), Some(Arc::new(NeverSleeper)));
    *fx.shared.controls.write().unwrap() = ServerControls {
        slow_effect: true,
        drop_call: Some(DropCall {
            tool: PROBE_SLOW_EFFECT,
            after_ms: 0,
        }),
        ..ServerControls::default()
    };
    fx.call(PROBE_ECHO, &json!({"text": "another tool"}));
    assert!(fx.shared.controls.read().unwrap().drop_call.is_some());
    let call = json!({
        "jsonrpc": "2.0", "id": 7, "method": "tools/call",
        "params": {"name": PROBE_SLOW_EFFECT, "arguments": {"line": "x", "seconds": 30}},
    });
    fx.post(&call);
    assert!(
        fx.shared.controls.read().unwrap().drop_call.is_none(),
        "used up"
    );
    let log = fx.log();
    let dropped: Vec<&LogEntry> = log.iter().filter(|e| e.dropped).collect();
    assert_eq!(dropped.len(), 1);
    assert_eq!((dropped[0].dir, dropped[0].status), (Direction::S2c, None));
    assert_eq!(dropped[0].body, Value::Null);
    let request = log
        .iter()
        .find(|e| Some(e.seq) == dropped[0].request_seq)
        .unwrap();
    assert_eq!(request.body["params"]["name"], PROBE_SLOW_EFFECT);

    // A call that ends before the drop is answered.
    let fx = fixture();
    *fx.shared.controls.write().unwrap() = ServerControls {
        slow_effect: true,
        drop_call: Some(DropCall {
            tool: PROBE_SLOW_EFFECT,
            after_ms: 60_000,
        }),
        ..ServerControls::default()
    };
    assert_eq!(fx.post(&call).status, 200);
    assert!(fx.log().iter().all(|e| !e.dropped));
    assert!(
        fx.shared.controls.read().unwrap().drop_call.is_some(),
        "left to the next call"
    );
}

#[test]
fn an_sse_tool_with_a_progress_token_streams_progress_then_the_result() {
    let fx = fixture();
    fx.shared.controls.write().unwrap().sse_tools = vec![PROBE_SLEEP.to_owned()];
    let reply = fx.post(&json!({
        "jsonrpc": "2.0", "id": 9, "method": "tools/call",
        "params": {"name": PROBE_SLEEP, "arguments": {"seconds": 61}, "_meta": {"progressToken": "p9"}},
    }));
    assert_eq!(reply.status, 200);
    assert!(
        reply.headers["content-type"]
            .to_str()
            .unwrap()
            .starts_with("text/event-stream")
    );
    assert_eq!(reply.headers["x-accel-buffering"], "no");
    assert_eq!(reply.headers["cache-control"], "no-store");
    let events = reply.events();
    let progress: Vec<(f64, &str)> = events
        .iter()
        .filter(|e| e["method"] == "notifications/progress")
        .map(|e| {
            (
                e["params"]["progress"].as_f64().unwrap(),
                e["params"]["message"].as_str().unwrap(),
            )
        })
        .collect();
    assert_eq!(
        progress,
        [(0.0, "started"), (30.0, "running"), (60.0, "running")]
    );
    let last = events.last().unwrap();
    assert_eq!(last["id"], 9);
    assert_eq!(last["result"]["structuredContent"]["slept_seconds"], 61);
    assert_eq!(
        *fx.sleeper.calls.lock().unwrap(),
        [30, 30, 1].map(Duration::from_secs)
    );

    let log = fx.log();
    let streamed = log.iter().find(|e| e.stream).unwrap();
    assert_eq!(streamed.status, Some(200));
    assert_eq!(streamed.body, Value::Array(events));

    assert_eq!(streamed.sse, Some(SseMechanism::Progress));
}

/// A `probe_sleep` call without a progress token while the tool is to be streamed.
fn streamed_call(fx: &Fixture, headers: &[(&str, &str)], id: u64, meta: Option<Value>) -> Reply {
    let mut params = json!({"name": PROBE_SLEEP, "arguments": {"seconds": 2}});
    if let Some(meta) = meta {
        params["_meta"] = meta;
    }
    fx.post_with(
        headers,
        &json!({"jsonrpc": "2.0", "id": id, "method": "tools/call", "params": params}),
    )
}

#[test]
fn without_a_progress_token_the_server_tries_one_mechanism_per_era_and_logs_it() {
    let fx = fixture();
    fx.shared.controls.write().unwrap().sse_tools = vec![PROBE_SLEEP.to_owned()];
    let legacy = streamed_call(&fx, &[("mcp-protocol-version", "2025-11-25")], 20, None);
    let modern = streamed_call(
        &fx,
        &[
            ("mcp-protocol-version", MODERN),
            ("mcp-method", "tools/call"),
            ("mcp-name", PROBE_SLEEP),
        ],
        21,
        Some(modern_meta()),
    );
    for (reply, id) in [(&legacy, 20), (&modern, 21)] {
        assert_eq!(reply.status, 200);
        let content_type = reply.headers["content-type"].to_str().unwrap();
        assert!(content_type.starts_with("text/event-stream"), "{id}");
        let events = reply.events();
        let last = events.last().unwrap();
        assert_eq!(last["id"], id);
        assert_eq!(last["result"]["content"][0]["text"], "slept 2 s");
    }
    assert_eq!(
        legacy.events().len(),
        1,
        "only the result: no invented message"
    );
    assert_eq!(modern.events()[0]["method"], OPEN_NOTIFICATION);

    let log = fx.log();
    let streamed: Vec<&LogEntry> = log.iter().filter(|e| e.stream).collect();
    assert_eq!(
        streamed.iter().map(|e| e.sse).collect::<Vec<_>>(),
        [
            Some(SseMechanism::ServiceMode),
            Some(SseMechanism::Notification)
        ]
    );
    assert_eq!(streamed[0].body, Value::Array(legacy.events()));
    assert_eq!(streamed[1].body, Value::Array(modern.events()));
    assert!(streamed.iter().all(|e| e.head_ms.is_some()));

    // Other tools, and the tool itself in another variant, answer in JSON as before.
    let echo = fx.call(PROBE_ECHO, &json!({"text": "x"}));
    assert_eq!(echo["result"]["isError"], false);
    fx.shared.controls.write().unwrap().sse_tools.clear();
    let json = fx.call(PROBE_SLEEP, &json!({"seconds": 2}));
    assert_eq!(json["result"]["content"][0]["text"], "slept 2 s");
    assert!(fx.log().last().unwrap().sse.is_none());
}

#[test]
fn no_secret_reaches_the_log_wherever_the_client_puts_it() {
    let fx = fixture();
    let token = fx.token.expose().to_owned();
    let send = |uri: String, headers: &[(&str, &str)], content_type: &str, body: String| {
        let mut builder = Request::builder()
            .method("POST")
            .uri(uri)
            .header("host", HOST)
            .header("content-type", content_type);
        for (name, value) in headers {
            builder = builder.header(*name, *value);
        }
        fx.send(builder.body(Body::from(body)).unwrap());
    };
    // The places a client under test may try after a 401.
    send(
        format!("/mcp?access_token={token}"),
        &[],
        "application/json",
        initialize("2025-11-25").to_string(),
    );
    send(
        "/token".to_owned(),
        &[
            ("proxy-authorization", "hunter-1"),
            ("x-api-key", "hunter-2"),
        ],
        "application/x-www-form-urlencoded",
        format!("grant_type=authorization_code&code=hunter-3&client_secret=hunter-4&t={token}"),
    );
    send(
        "/register".to_owned(),
        &[("cookie", "sid=hunter-5"), ("x-custom", token.as_str())],
        "application/json",
        json!({"client_secret": "hunter-6", "refresh_token": "hunter-7", "note": token})
            .to_string(),
    );
    fx.post(&json!({
        "jsonrpc": "2.0", "id": 3, "method": "tools/call",
        "params": {"name": PROBE_ECHO, "arguments": {"text": token}},
    }));
    let text = fx.log_text();
    assert!(!text.contains(&token), "{text}");
    assert!(!text.contains("dmcp_"), "{text}");
    assert!(!text.contains("hunter"), "{text}");
    // What the probes read is still there.
    let log = fx.log();
    assert_eq!(log[0].path.as_deref(), Some("/mcp?access_token=REDACTED"));
    assert_eq!(log[0].body["params"]["protocolVersion"], "2025-11-25");
    assert!(text.contains("grant_type=authorization_code"), "{text}");
}

#[test]
fn probe_sleep_stops_when_the_server_cancels() {
    let fx = fixture_with(Vec::new(), Some(Arc::new(NeverSleeper)));
    let shared = Arc::clone(&fx.shared);
    let request = Request::builder()
        .method("POST")
        .uri("/mcp")
        .header("host", HOST)
        .header("authorization", fx.bearer())
        .header("content-type", "application/json")
        .header("accept", ACCEPT)
        .body(Body::from(
            json!({
                "jsonrpc": "2.0", "id": 11, "method": "tools/call",
                "params": {"name": PROBE_SLEEP, "arguments": {"seconds": 600}},
            })
            .to_string(),
        ))
        .unwrap();
    let status = fx.runtime.block_on(async move {
        let token = shared.mcp.config.cancellation_token.clone();
        let call = tokio::spawn(serve(Arc::clone(&shared), request));
        for _ in 0..8 {
            tokio::task::yield_now().await;
        }
        assert!(!call.is_finished(), "the sleep never ends on its own");
        token.cancel();
        call.await.unwrap().status()
    });
    assert_ne!(status, 200);
}

#[test]
fn sleep_or_cancel_reports_which_side_won() {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    runtime.block_on(async {
        let instant = RecordingSleeper::default();
        assert!(sleep_or_cancel(&instant, Duration::from_secs(5), std::future::pending()).await);
        assert!(!sleep_or_cancel(&NeverSleeper, Duration::from_secs(5), async {}).await);
    });
}

#[test]
fn generated_tokens_have_the_production_shape_and_differ() {
    let a = ProbeToken::generate().unwrap();
    let b = ProbeToken::generate().unwrap();
    assert_ne!(a, b);
    for token in [&a, &b] {
        assert_eq!(token.expose().len(), ProbeToken::LEN);
        assert!(token.expose().starts_with(ProbeToken::PREFIX));
        assert!(
            token.expose()[5..]
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || c == b'-' || c == b'_')
        );
    }
}

#[test]
fn the_handler_needs_an_existing_effect_directory() {
    let dir = crate::verify::exec::scratch_dir("probe-effect-dir");
    let config = ServerConfig {
        port: 0,
        token: ProbeToken::from_bytes(&[0; 32]),
        allowed_origins: Vec::new(),
        log_path: dir.join("server.jsonl"),
        effect_path: dir.join("missing/server.effects"),
        controls: ServerControls::default(),
    };
    let log = Arc::new(RequestLog::open(&config.log_path, || 0).unwrap());
    assert!(super::router(&config, PORT, log).is_err());
    assert_eq!(
        super::effect_path_for(&dir.join("server-1.jsonl")),
        dir.join("server-1.effects")
    );
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn probe_effect_never_follows_a_symlink() {
    let fx = fixture();
    let effects = fx.dir.join("server.effects");
    let target = fx.dir.join("owner-file");
    let call = || fx.call(PROBE_EFFECT, &json!({"line": "leak"}));
    // An existing target, then one that does not exist yet.
    std::fs::write(&target, "owner data").unwrap();
    std::os::unix::fs::symlink(&target, &effects).unwrap();
    assert_eq!(call()["result"]["isError"], true);
    assert_eq!(std::fs::read_to_string(&target).unwrap(), "owner data");
    std::fs::remove_file(&target).unwrap();
    assert_eq!(call()["result"]["isError"], true);
    assert!(!target.exists());
    // A regular file is appended to.
    std::fs::remove_file(&effects).unwrap();
    std::fs::write(&effects, "before\n").unwrap();
    assert_eq!(call()["result"]["isError"], false);
    assert_eq!(std::fs::read_to_string(&effects).unwrap(), "before\nleak\n");
}

#[test]
fn probe_effect_writes_no_secret() {
    let fx = fixture();
    let token = fx.token.expose().to_owned();
    for line in [
        token.clone(),
        format!("Bearer {token}"),
        "key sk-abcdefghijkl".to_owned(),
        "kept as it is".to_owned(),
    ] {
        let answer = fx.call(PROBE_EFFECT, &json!({ "line": line }));
        assert_eq!(answer["result"]["isError"], false);
    }
    let text = std::fs::read_to_string(fx.dir.join("server.effects")).unwrap();
    assert!(!text.contains(&token) && !text.contains("sk-abc"), "{text}");
    assert_eq!(text.lines().count(), 4, "{text}");
    assert!(text.contains("kept as it is"), "{text}");
}

mod slow {
    //! The same server over a real loopback socket (spec 11 Tests, slow tier).

    use std::io::{Read as _, Write as _};
    use std::net::TcpStream;

    use super::*;

    /// One HTTP/1.1 exchange with `Connection: close`; returns the status and the body text.
    fn exchange(
        port: u16,
        authorization: Option<&str>,
        extra: &[(&str, &str)],
        body: &str,
    ) -> (u16, String) {
        let mut stream = TcpStream::connect(("127.0.0.1", port)).unwrap();
        let mut head = format!(
            "POST /mcp HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nContent-Type: application/json\r\n\
             Accept: {ACCEPT}\r\nContent-Length: {}\r\nConnection: close\r\n",
            body.len()
        );
        if let Some(value) = authorization {
            head.push_str(&format!("Authorization: {value}\r\n"));
        }
        for (name, value) in extra {
            head.push_str(&format!("{name}: {value}\r\n"));
        }
        head.push_str("\r\n");
        stream.write_all(head.as_bytes()).unwrap();
        stream.write_all(body.as_bytes()).unwrap();
        let mut response = String::new();
        stream.read_to_string(&mut response).unwrap();
        let status = response[9..12].parse().unwrap();
        let body = response
            .split_once("\r\n\r\n")
            .map(|(_, b)| b.to_owned())
            .unwrap_or_default();
        (status, body)
    }

    #[test]
    fn conformance_over_a_loopback_socket() {
        let dir = crate::verify::exec::scratch_dir("probe-server-socket");
        let token = super::super::ProbeToken::generate().unwrap();
        let handle = super::super::start(ServerConfig {
            port: 0,
            token: token.clone(),
            allowed_origins: Vec::new(),
            log_path: dir.join("server.jsonl"),
            effect_path: dir.join("server.effects"),
            controls: ServerControls::default(),
        })
        .unwrap();
        let port = handle.endpoint.port;
        assert_eq!(handle.endpoint.url, format!("http://127.0.0.1:{port}/mcp"));
        assert_eq!(handle.log_mark().unwrap(), 0);
        let bearer = format!("Bearer {}", token.expose());

        // Legacy era (spec 16 §3.2): both served revisions, and the fallback for an unknown one.
        for (asked, answered) in [
            ("2025-11-25", "2025-11-25"),
            ("2025-06-18", "2025-06-18"),
            ("2024-01-01", super::super::LATEST_LEGACY_VERSION),
        ] {
            let (status, body) = exchange(port, Some(&bearer), &[], &initialize(asked).to_string());
            assert_eq!(status, 200);
            assert!(
                body.contains(&format!("\"protocolVersion\":\"{answered}\"")),
                "{asked}: {body}"
            );
        }
        // Modern era (spec 16 §3.3): server/discover takes the place of initialize.
        let modern =
            |method: &'static str| [("MCP-Protocol-Version", MODERN), ("Mcp-Method", method)];
        let discover = json!({
            "jsonrpc": "2.0", "id": 2, "method": "server/discover",
            "params": {"_meta": modern_meta()},
        })
        .to_string();
        let (status, body) = exchange(port, Some(&bearer), &modern("server/discover"), &discover);
        assert_eq!(status, 200, "{body}");
        for version in PROTOCOL_VERSIONS {
            assert!(body.contains(version), "{version}: {body}");
        }
        assert!(body.contains("\"resultType\":\"complete\""), "{body}");

        // tools/list in both eras.
        let list = json!({"jsonrpc": "2.0", "id": 3, "method": "tools/list"}).to_string();
        let modern_list = json!({
            "jsonrpc": "2.0", "id": 4, "method": "tools/list",
            "params": {"_meta": modern_meta()},
        })
        .to_string();
        let modern_headers = modern("tools/list");
        for (headers, request) in [(&[][..], &list), (&modern_headers[..], &modern_list)] {
            let (status, body) = exchange(port, Some(&bearer), headers, request);
            assert_eq!(status, 200, "{body}");
            for tool in TOOLS {
                assert!(body.contains(tool.name), "{}: {body}", tool.name);
            }
            assert!(body.contains("\"destructiveHint\":true"), "{body}");
        }

        // tools/call for each probe tool.
        for (name, arguments, expected) in [
            (
                PROBE_ECHO,
                json!({"text": "socket"}),
                "text-view: socket".to_owned(),
            ),
            (PROBE_SLEEP, json!({"seconds": 1}), "slept 1 s".to_owned()),
            (PROBE_BIG, json!({"chars": 49_000}), probe_big_tail(49_000)),
            (
                PROBE_EFFECT,
                json!({"line": "socket"}),
                "appended".to_owned(),
            ),
        ] {
            let call = json!({
                "jsonrpc": "2.0", "id": 5, "method": "tools/call",
                "params": {"name": name, "arguments": arguments},
            })
            .to_string();
            let (status, body) = exchange(port, Some(&bearer), &[], &call);
            assert_eq!(status, 200, "{name}");
            assert!(body.contains(&expected), "{name}");
            assert!(body.contains("\"isError\":false"), "{name}");
        }

        assert_eq!(exchange(port, Some("Bearer dmcp_wrong"), &[], &list).0, 401);
        assert_eq!(exchange(port, None, &[], &list).0, 401);
        assert_eq!(
            exchange(
                port,
                Some(&bearer),
                &[("Origin", "http://evil.example")],
                &list
            )
            .0,
            403
        );

        let mark = handle.log_mark().unwrap();
        assert_eq!(mark, 26, "thirteen requests, thirteen responses");
        handle
            .set_controls(ServerControls {
                forced_rejection: Some(Rejection::Unauthorized),
                ..ServerControls::default()
            })
            .unwrap();
        assert_eq!(exchange(port, Some(&bearer), &[], &list).0, 401);
        let slice = handle.log_since(mark).unwrap();
        assert_eq!(slice.len(), 2);
        assert_eq!(slice[1].status, Some(401));
        let log_path = handle.log_path.clone();
        handle.shutdown().unwrap();

        let text = std::fs::read_to_string(&log_path).unwrap();
        assert!(!text.contains(token.expose()));
        assert_eq!(
            std::fs::read_to_string(dir.join("server.effects")).unwrap(),
            "socket\n"
        );
        assert!(
            TcpStream::connect(("127.0.0.1", port)).is_err(),
            "listener closed"
        );
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// Over a real socket: the client sees the connection end without a byte, and its next call is answered.
    #[test]
    fn a_dropped_call_ends_its_connection_without_an_answer() {
        use std::io::{Read as _, Write as _};
        let dir = crate::verify::exec::scratch_dir("probe-server-drop");
        let token = ProbeToken::generate().unwrap();
        let handle = super::super::start(ServerConfig {
            port: 0,
            token: token.clone(),
            allowed_origins: Vec::new(),
            log_path: dir.join("server.jsonl"),
            effect_path: dir.join("server.effects"),
            controls: ServerControls {
                slow_effect: true,
                drop_call: Some(DropCall {
                    tool: PROBE_SLOW_EFFECT,
                    after_ms: 300,
                }),
                ..ServerControls::default()
            },
        })
        .unwrap();
        let port = handle.endpoint.port;
        let send = |seconds: u64| -> (String, Duration) {
            let body = json!({
                "jsonrpc": "2.0", "id": 5, "method": "tools/call",
                "params": {"name": PROBE_SLOW_EFFECT, "arguments": {"line": "drop", "seconds": seconds}},
            })
            .to_string();
            let mut stream = TcpStream::connect(("127.0.0.1", port)).unwrap();
            stream
                .set_read_timeout(Some(Duration::from_secs(20)))
                .unwrap();
            let close = if seconds == 0 {
                "Connection: close\r\n"
            } else {
                ""
            };
            let head = format!(
                "POST /mcp HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nAuthorization: Bearer {}\r\nContent-Type: application/json\r\nAccept: {ACCEPT}\r\n{close}Content-Length: {}\r\n\r\n",
                token.expose(),
                body.len()
            );
            stream.write_all(head.as_bytes()).unwrap();
            stream.write_all(body.as_bytes()).unwrap();
            let started = std::time::Instant::now();
            let mut got = Vec::new();
            // A reset is an end too; a timeout is not.
            if let Err(err) = stream.read_to_end(&mut got) {
                assert_eq!(err.kind(), std::io::ErrorKind::ConnectionReset, "{err}");
            }
            (
                String::from_utf8_lossy(&got).into_owned(),
                started.elapsed(),
            )
        };
        let (answer, took) = send(600);
        assert_eq!(answer, "", "no byte of an answer");
        assert!(took >= Duration::from_millis(250), "the call ran: {took:?}");
        let (answer, _) = send(0);
        assert!(answer.starts_with("HTTP/1.1 200"), "{answer}");
        // Nothing is left open: the slice of a variant can be cut.
        let log = handle.finish_log(0).unwrap();
        let seen: Vec<(Direction, bool, Option<u16>)> =
            log.iter().map(|e| (e.dir, e.dropped, e.status)).collect();
        assert_eq!(
            seen,
            [
                (Direction::C2s, false, None),
                (Direction::S2c, true, None),
                (Direction::C2s, false, None),
                (Direction::S2c, false, Some(200)),
            ]
        );
        assert_eq!(
            std::fs::read_to_string(dir.join("server.effects")).unwrap(),
            "drop\ndrop\n",
            "the dropped call had its effect"
        );
        handle.shutdown().unwrap();
        std::fs::remove_dir_all(dir).unwrap();
    }

    const SERVER_CHILD: &str = "XTASK_PROBE_SERVER_CHILD";

    /// Not a test of its own: the body of the process that the next test starts and signals.
    #[test]
    fn foreground_server_child() {
        let Some(dir) = std::env::var_os(SERVER_CHILD).map(PathBuf::from) else {
            return;
        };
        super::super::run_cli(super::super::ServerArgs {
            log: Some(dir.join("server.jsonl")),
            token_file: Some(dir.join("token")),
            port: 0,
            allowed_origins: Vec::new(),
        })
        .unwrap();
    }

    #[test]
    fn a_signal_stops_the_foreground_server_and_removes_its_token_file() {
        for signal in ["-TERM", "-HUP", "-INT", "-QUIT"] {
            let dir = crate::verify::exec::scratch_dir("probe-server-fg");
            let token = dir.join("token");
            let mut child = std::process::Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "probes::server::conformance::slow::foreground_server_child",
                ])
                .env(SERVER_CHILD, &dir)
                .env("HOME", &dir)
                .stdout(std::process::Stdio::null())
                .spawn()
                .unwrap();
            let deadline = std::time::Instant::now() + Duration::from_secs(30);
            while !token.exists() && std::time::Instant::now() < deadline {
                std::thread::sleep(Duration::from_millis(20));
            }
            assert!(token.exists(), "the server started");
            // The signals are handled before the token file exists.
            let sent = std::process::Command::new("/bin/kill")
                .args([signal, &child.id().to_string()])
                .status()
                .unwrap();
            assert!(sent.success());
            assert!(child.wait().unwrap().success(), "{signal}");
            assert!(!token.exists(), "{signal}: the token file is removed");
            std::fs::remove_dir_all(dir).unwrap();
        }
    }

    #[test]
    fn a_line_that_is_being_written_is_not_an_error_of_the_log() {
        let dir = crate::verify::exec::scratch_dir("probe-server-partial");
        let token = super::super::ProbeToken::generate().unwrap();
        let handle = super::super::start(ServerConfig {
            port: 0,
            token: token.clone(),
            allowed_origins: Vec::new(),
            log_path: dir.join("server.jsonl"),
            effect_path: dir.join("server.effects"),
            controls: ServerControls::default(),
        })
        .unwrap();
        let list = json!({"jsonrpc": "2.0", "id": 3, "method": "tools/list"}).to_string();
        let bearer = format!("Bearer {}", token.expose());
        let port = handle.endpoint.port;
        assert_eq!(exchange(port, Some(&bearer), &[], &list).0, 200);
        let whole = handle.log_since(0).unwrap();
        assert_eq!(whole.len(), 2);
        // Half a line, as the log looks while another request is being appended.
        let append = |text: &[u8]| {
            std::fs::File::options()
                .append(true)
                .open(dir.join("server.jsonl"))
                .unwrap()
                .write_all(text)
                .unwrap();
        };
        let next = LogEntry {
            seq: 2,
            body: json!("half a character: \u{e9}"),
            ..whole[0].clone()
        };
        let line = format!("{}\n", serde_json::to_string(&next).unwrap());
        let cut = line.find('\u{e9}').unwrap() + 1;
        append(&line.as_bytes()[..cut]);
        assert_eq!(handle.log_since(0).unwrap(), whole);
        append(&line.as_bytes()[cut..]);
        assert_eq!(handle.log_since(0).unwrap().len(), 3);
        assert_eq!(handle.log_since(2).unwrap(), [next]);
        // A complete line that does not parse stays an error.
        append(b"{\"dir\":\"c2s\"}\n");
        let err = handle.log_since(0).unwrap_err().to_string();
        assert!(err.ends_with(":4: not a request log entry"), "{err}");
        handle.shutdown().unwrap();
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// A server for one test, and its bearer.
    fn server(name: &str, deps: Deps) -> (super::super::ServerHandle, String, PathBuf) {
        let dir = crate::verify::exec::scratch_dir(name);
        let token = super::super::ProbeToken::generate().unwrap();
        let config = ServerConfig {
            port: 0,
            token: token.clone(),
            allowed_origins: Vec::new(),
            log_path: dir.join("server.jsonl"),
            effect_path: dir.join("server.effects"),
            controls: ServerControls::default(),
        };
        let handle = super::super::start_with(config, deps).unwrap();
        (handle, format!("Bearer {}", token.expose()), dir)
    }

    fn list() -> String {
        json!({"jsonrpc": "2.0", "id": 3, "method": "tools/list"}).to_string()
    }

    #[test]
    fn a_line_that_could_not_be_written_is_an_error_of_the_next_look_at_the_log() {
        let (handle, bearer, dir) = server("probe-server-lost", Deps::production());
        let port = handle.endpoint.port;
        assert_eq!(exchange(port, Some(&bearer), &[], &list()).0, 200);
        assert_eq!(handle.log_mark().unwrap(), 2);
        handle.log.break_for_test();
        assert_eq!(exchange(port, Some(&bearer), &[], &list()).0, 200);
        for err in [
            handle.log_since(0).map(drop),
            handle.log_mark().map(drop),
            handle.finish_log(2).map(drop),
        ] {
            let err = format!("{:#}", err.unwrap_err());
            assert!(err.contains("lost a request-log line"), "{err}");
        }
        assert!(handle.shutdown().is_err());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_hole_in_the_log_is_an_error_once_the_client_is_gone() {
        for hole in ["a line is missing", "half a line at the end"] {
            let (handle, bearer, dir) = server("probe-server-hole", Deps::production());
            let path = dir.join("server.jsonl");
            let port = handle.endpoint.port;
            for _ in 0..2 {
                assert_eq!(exchange(port, Some(&bearer), &[], &list()).0, 200);
            }
            assert_eq!(handle.finish_log(0).unwrap().len(), 4, "{hole}");
            let text = std::fs::read_to_string(&path).unwrap();
            let lines: Vec<&str> = text.lines().collect();
            let cut = match hole {
                "a line is missing" => format!("{}\n{}\n{}\n", lines[0], lines[2], lines[3]),
                _ => format!("{text}{}", &lines[0][..20]),
            };
            std::fs::write(&path, cut).unwrap();
            let err = handle.finish_log(0);
            assert!(err.is_err(), "{hole}");
            // What was before the mark does not matter.
            if hole == "a line is missing" {
                assert_eq!(handle.finish_log(2).unwrap().len(), 2);
            }
            handle.shutdown().unwrap();
            std::fs::remove_dir_all(dir).unwrap();
        }
    }

    /// A sleeper that keeps the server's one thread busy until it is told to go on.
    #[derive(Debug, Default)]
    struct BlockingSleeper {
        state: Mutex<(bool, bool)>,
        changed: std::sync::Condvar,
    }

    impl BlockingSleeper {
        fn wait_until(&self, done: impl Fn(&(bool, bool)) -> bool) {
            let state = self.state.lock().unwrap();
            let _state = self.changed.wait_while(state, |s| !done(s)).unwrap();
        }

        fn set(&self, f: impl FnOnce(&mut (bool, bool))) {
            f(&mut self.state.lock().unwrap());
            self.changed.notify_all();
        }
    }

    impl Sleeper for BlockingSleeper {
        fn sleep(&self, _duration: Duration) -> Pin<Box<dyn Future<Output = ()> + Send + 'static>> {
            self.set(|s| s.0 = true);
            self.wait_until(|s| s.1);
            Box::pin(std::future::ready(()))
        }
    }

    /// The bytes of one request, for a client that does not wait for the answer.
    fn request(port: u16, bearer: &str, body: &str) -> Vec<u8> {
        format!(
            "POST /mcp HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nContent-Type: application/json\r\n\
             Accept: {ACCEPT}\r\nAuthorization: {bearer}\r\nContent-Length: {}\r\n\r\n{body}",
            body.len()
        )
        .into_bytes()
    }

    #[test]
    fn what_a_client_sent_before_it_exited_is_in_its_own_slice() {
        let sleeper = Arc::new(BlockingSleeper::default());
        let deps = Deps {
            sleeper: sleeper.clone(),
            clock: || 1_000,
        };
        let (handle, bearer, dir) = server("probe-server-late", deps);
        let port = handle.endpoint.port;
        let call = json!({"jsonrpc": "2.0", "id": 7, "method": "tools/call",
            "params": {"name": PROBE_SLEEP, "arguments": {"seconds": 60}}});
        let cancel = json!({"jsonrpc": "2.0", "method": "notifications/cancelled",
            "params": {"requestId": 7}});
        let mut first = TcpStream::connect(("127.0.0.1", port)).unwrap();
        first
            .write_all(&request(port, &bearer, &call.to_string()))
            .unwrap();
        sleeper.wait_until(|s| s.0);
        // The server's thread is busy. The client sends one more request and exits.
        let mut second = TcpStream::connect(("127.0.0.1", port)).unwrap();
        second
            .write_all(&request(port, &bearer, &cancel.to_string()))
            .unwrap();
        drop((first, second));
        let slice = std::thread::scope(|scope| {
            scope.spawn(|| {
                // Passing needs no luck: the pause only gives a slice that does not wait the time to be cut.
                std::thread::sleep(Duration::from_millis(300));
                sleeper.set(|s| s.1 = true);
            });
            handle.finish_log(0).unwrap()
        });
        let methods = |slice: &[LogEntry]| -> Vec<String> {
            slice
                .iter()
                .filter(|e| e.dir == Direction::C2s)
                .map(|e| e.body["method"].as_str().unwrap().to_owned())
                .collect()
        };
        assert_eq!(methods(&slice), ["tools/call", "notifications/cancelled"]);
        // Nothing of it turns up in the next client's slice.
        let mark = handle.log_mark().unwrap();
        assert_eq!(handle.finish_log(mark).unwrap(), []);
        handle.shutdown().unwrap();
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// The same on a connection that the server accepted long ago: the request and the client's end are both there
    /// when the server's thread gets its turn, and the end must not take the request with it.
    #[test]
    fn a_request_on_an_open_connection_of_a_client_that_exits_is_logged() {
        use std::io::Read as _;
        let sleeper = Arc::new(BlockingSleeper::default());
        let deps = Deps {
            sleeper: sleeper.clone(),
            clock: || 1_000,
        };
        let (handle, bearer, dir) = server("probe-server-kept-alive", deps);
        let port = handle.endpoint.port;
        let call = json!({"jsonrpc": "2.0", "id": 7, "method": "tools/call",
            "params": {"name": PROBE_SLEEP, "arguments": {"seconds": 60}}});
        let cancel = json!({"jsonrpc": "2.0", "method": "notifications/cancelled",
            "params": {"requestId": 7}});
        // Accepted, used and kept open.
        let mut idle = Vec::new();
        for _ in 0..8 {
            let mut kept = TcpStream::connect(("127.0.0.1", port)).unwrap();
            let list = list().to_string();
            kept.write_all(&request(port, &bearer, &list)).unwrap();
            assert!(kept.read(&mut [0; 4096]).unwrap() > 0);
            idle.push(kept);
        }
        let mark = handle.log_mark().unwrap();
        let mut busy = TcpStream::connect(("127.0.0.1", port)).unwrap();
        busy.write_all(&request(port, &bearer, &call.to_string()))
            .unwrap();
        sleeper.wait_until(|s| s.0);
        for kept in &mut idle {
            kept.write_all(&request(port, &bearer, &cancel.to_string()))
                .unwrap();
        }
        drop((busy, idle));
        let slice = std::thread::scope(|scope| {
            scope.spawn(|| {
                std::thread::sleep(Duration::from_millis(300));
                sleeper.set(|s| s.1 = true);
            });
            handle.finish_log(mark).unwrap()
        });
        let cancelled = slice
            .iter()
            .filter(|e| e.dir == Direction::C2s)
            .filter(|e| e.body["method"] == "notifications/cancelled");
        assert_eq!(cancelled.count(), 8);
        handle.shutdown().unwrap();
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// A connection that ends in the middle of a request holds nothing up.
    #[test]
    fn half_a_request_does_not_keep_the_connection_open() {
        let (handle, bearer, dir) = server("probe-server-half", Deps::production());
        let port = handle.endpoint.port;
        let mut half = TcpStream::connect(("127.0.0.1", port)).unwrap();
        let bytes = request(port, &bearer, &list().to_string());
        half.write_all(&bytes[..40]).unwrap();
        drop(half);
        let begun = std::time::Instant::now();
        assert_eq!(handle.finish_log(0).unwrap(), []);
        assert!(begun.elapsed() < Duration::from_secs(20));
        handle.shutdown().unwrap();
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_late_answer_is_not_booked_to_the_next_client() {
        let (handle, bearer, dir) = server("probe-server-answer", Deps::production());
        let port = handle.endpoint.port;
        let late = LogEntry {
            seq: 2,
            request_seq: Some(0),
            ..{
                assert_eq!(exchange(port, Some(&bearer), &[], &list()).0, 200);
                handle.finish_log(0).unwrap()[1].clone()
            }
        };
        let mark = handle.log_mark().unwrap();
        assert_eq!(handle.log.next_seq(), 2);
        handle.log.append(&late).unwrap();
        assert_eq!(handle.finish_log(mark).unwrap(), []);
        handle.shutdown().unwrap();
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_connection_that_stays_open_is_not_waited_for_for_ever() {
        let (mut handle, _, dir) = server("probe-server-open", Deps::production());
        handle.drain_wait = Duration::from_millis(100);
        let open = TcpStream::connect(("127.0.0.1", handle.endpoint.port)).unwrap();
        let err = format!("{:#}", handle.finish_log(0).unwrap_err());
        assert!(err.contains("still open"), "{err}");
        drop(open);
        handle.drain_wait = Duration::from_secs(60);
        assert_eq!(handle.finish_log(0).unwrap(), []);
        handle.shutdown().unwrap();
        std::fs::remove_dir_all(dir).unwrap();
    }

    const REFUSED_CHILD: &str = "XTASK_PROBE_SERVER_REFUSED_CHILD";
    const REFUSED_LOG: &str = "XTASK_PROBE_SERVER_REFUSED_LOG";

    /// Not a test of its own: starts the foreground server with the log that the environment names and
    /// writes down how that ended.
    #[test]
    fn refused_server_child() {
        let Some(dir) = std::env::var_os(REFUSED_CHILD).map(PathBuf::from) else {
            return;
        };
        let outcome = super::super::run_cli(super::super::ServerArgs {
            log: std::env::var_os(REFUSED_LOG).map(PathBuf::from),
            token_file: Some(dir.join("token")),
            port: 0,
            allowed_origins: Vec::new(),
        });
        let text = outcome.map_or_else(|err| format!("{err:#}"), |()| "started".to_owned());
        std::fs::write(dir.join("outcome"), text).unwrap();
    }

    /// How the foreground server started in `dir` (its working directory and home) with `--log` ended;
    /// a server that starts is stopped at once.
    fn outcome_with_log(dir: &std::path::Path, log: &str, home: bool) -> String {
        let mut command = std::process::Command::new(std::env::current_exe().unwrap());
        command
            .args([
                "--exact",
                "probes::server::conformance::slow::refused_server_child",
            ])
            .current_dir(dir)
            .env(REFUSED_CHILD, dir)
            .env(REFUSED_LOG, log)
            .stdout(std::process::Stdio::null());
        if home {
            command.env("HOME", dir);
        } else {
            command.env_remove("HOME");
        }
        let mut child = command.spawn().unwrap();
        while child.try_wait().unwrap().is_none() {
            if dir.join("token").exists() {
                let _ = std::process::Command::new("/bin/kill")
                    .args(["-TERM", &child.id().to_string()])
                    .status()
                    .unwrap();
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        let outcome = dir.join("outcome");
        let text = std::fs::read_to_string(&outcome).unwrap();
        std::fs::remove_file(outcome).unwrap();
        assert!(!dir.join("token").exists(), "{log}");
        text
    }

    #[test]
    fn the_foreground_server_refuses_a_log_that_leads_into_the_vendor_home() {
        use std::os::unix::fs::symlink;
        let dir = crate::verify::exec::scratch_dir("probe-server-log");
        let dir = dir.canonicalize().unwrap();
        let vendor = dir.join(".claude");
        std::fs::create_dir(&vendor).unwrap();
        std::fs::write(vendor.join("settings.json"), "{}").unwrap();
        let listing = || {
            let mut names: Vec<String> = walkdir::WalkDir::new(&vendor)
                .into_iter()
                .flatten()
                .map(|e| e.path().display().to_string())
                .collect();
            names.sort();
            (
                names,
                std::fs::read_to_string(vendor.join("settings.json")).unwrap(),
            )
        };
        let before = listing();
        symlink(&vendor, dir.join("to-claude")).unwrap();
        symlink(vendor.join("settings.json"), dir.join("to-file.jsonl")).unwrap();
        symlink(vendor.join("new.jsonl"), dir.join("to-new.jsonl")).unwrap();
        std::fs::write(dir.join("plain"), "").unwrap();
        symlink(dir.join("plain"), dir.join("harmless.jsonl")).unwrap();
        // The log is fine, but the effect file next to it is not.
        symlink(
            vendor.join("settings.json"),
            dir.join("effects-link.effects"),
        )
        .unwrap();
        let mut wrong = Vec::new();
        for (log, needle) in [
            (".claude/server.jsonl", "inside"),
            (".Claude/server.jsonl", "inside"),
            (".codex/server.jsonl", "inside"),
            ("missing/../.claude/server.jsonl", "`..`"),
            ("to-claude/server.jsonl", "inside"),
            ("to-file.jsonl", "inside"),
            ("to-new.jsonl", "cannot be resolved"),
            ("harmless.jsonl", "symlink"),
            ("effects-link.jsonl", "effect file"),
        ] {
            let outcome = outcome_with_log(&dir, log, true);
            if !outcome.contains(needle) || listing() != before {
                wrong.push(format!("{log}: {outcome}; {:?}", listing()));
            }
        }
        assert!(wrong.is_empty(), "{wrong:#?}");
        for untouched in ["missing", ".codex", "effects-link.jsonl"] {
            assert!(!dir.join(untouched).exists(), "{untouched}");
        }
        let outcome = outcome_with_log(&dir, "server.jsonl", false);
        assert!(outcome.contains("HOME"), "{outcome}");
        assert!(!dir.join("server.jsonl").exists());
        // A relative path is resolved against the working directory; a regular log is appended to.
        for _ in 0..2 {
            assert_eq!(outcome_with_log(&dir, "logs/server.jsonl", true), "started");
            assert!(dir.join("logs/server.jsonl").is_file());
        }
        std::fs::remove_dir_all(dir).unwrap();
    }
}
