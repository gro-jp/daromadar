//! spec 16 Tests, "daromadar-mcp perimeter", the perimeter half of "Tokens and authentication", and
//! `legacy_request_refused_400_32600` (decision 69). Every response goes through [`send`], which asserts that
//! no response carries `Mcp-Session-Id` and every one carries `Cache-Control: no-store`.

use super::*;
use crate::test_support::{
    Forwarded, Hook, InnerReply, PORT, Reply, RowState, Setup, TOOLS_LIST, post, send, tools_list,
};
use axum::http::header::HeaderValue;
use daromadar_types::ProviderId;
use daromadar_types::dispatch::{AttemptRevocations as _, CanaryTokens as _, McpToken};
use std::sync::Mutex as StdMutex;

fn request(method: &str, uri: &str) -> Request<Body> {
    Request::builder()
        .method(method)
        .uri(uri)
        .header(header::HOST, format!("127.0.0.1:{PORT}"))
        .body(Body::empty())
        .unwrap()
}

fn assert_empty(reply: &Reply, status: StatusCode) {
    assert_eq!(reply.status, status);
    assert!(reply.body.is_empty(), "empty body for {status}");
}

fn assert_jsonrpc(reply: &Reply, status: StatusCode, code: i64, message: Option<&str>) {
    assert_eq!(reply.status, status);
    assert_eq!(reply.header("content-type"), Some("application/json"));
    let body = reply.json();
    assert_eq!(body["jsonrpc"], "2.0");
    assert_eq!(body["error"]["code"], code);
    if let Some(message) = message {
        assert_eq!(body["error"]["message"], message);
    }
}

/// A forwarded request carries the auth context, the meta and an instance, and neither the bearer nor a
/// session id.
fn assert_forwarded_cleanly(seen: &Forwarded) {
    assert!(seen.auth.is_some() && seen.meta.is_some() && seen.instance.is_some());
    assert!(seen.headers.get(header::AUTHORIZATION).is_none());
    assert!(seen.headers.get("mcp-session-id").is_none());
}

// ---- paths and methods ----

#[tokio::test]
async fn get_mcp_is_405_with_allow_post() {
    let s = Setup::new();
    let reply = send(&s.router(), request("GET", "/mcp")).await;
    assert_empty(&reply, StatusCode::METHOD_NOT_ALLOWED);
    assert_eq!(reply.header("allow"), Some("POST"));
}

#[tokio::test]
async fn delete_mcp_is_405() {
    let s = Setup::new();
    let reply = send(&s.router(), request("DELETE", "/mcp")).await;
    assert_empty(&reply, StatusCode::METHOD_NOT_ALLOWED);
    assert_eq!(reply.header("allow"), Some("POST"));
}

#[tokio::test]
async fn put_mcp_is_405() {
    let s = Setup::new();
    let reply = send(&s.router(), request("PUT", "/mcp")).await;
    assert_empty(&reply, StatusCode::METHOD_NOT_ALLOWED);
}

#[tokio::test]
async fn post_other_path_is_404() {
    let s = Setup::new();
    for path in ["/", "/other", "/mcp/", "/MCP", "/mcp/x", "/mcpx"] {
        let reply = send(&s.router(), request("POST", path)).await;
        assert_empty(&reply, StatusCode::NOT_FOUND);
    }
    assert!(s.inner.seen().is_empty());
}

#[tokio::test]
async fn well_known_oauth_protected_resource_is_404() {
    let s = Setup::new();
    for method in ["GET", "POST"] {
        let reply = send(
            &s.router(),
            request(method, "/.well-known/oauth-protected-resource"),
        )
        .await;
        assert_empty(&reply, StatusCode::NOT_FOUND);
    }
}

#[tokio::test]
async fn well_known_oauth_authorization_server_is_404() {
    let s = Setup::new();
    let reply = send(
        &s.router(),
        request("GET", "/.well-known/oauth-authorization-server"),
    )
    .await;
    assert_empty(&reply, StatusCode::NOT_FOUND);
}

// ---- Host and Origin ----

fn with_host(host: &str) -> Request<Body> {
    let mut req = tools_list(None);
    req.headers_mut()
        .insert(header::HOST, HeaderValue::from_str(host).unwrap());
    req
}

#[tokio::test]
async fn host_wrong_name_403() {
    let s = Setup::new();
    for host in [
        format!("attacker.example:{PORT}"),
        format!("[::1]:{PORT}"),
        format!("127.0.0.2:{PORT}"),
        "127.0.0.1".to_owned(),
    ] {
        let reply = send(&s.router(), with_host(&host)).await;
        assert_jsonrpc(
            &reply,
            StatusCode::FORBIDDEN,
            -32600,
            Some("forbidden host"),
        );
        assert!(reply.json().get("id").is_none(), "no id");
    }
    // No Host header at all, and two of them.
    let mut req = tools_list(None);
    req.headers_mut().remove(header::HOST);
    let reply = send(&s.router(), req).await;
    assert_eq!(reply.status, StatusCode::FORBIDDEN);
    let mut req = with_host(&format!("127.0.0.1:{PORT}"));
    req.headers_mut().append(
        header::HOST,
        HeaderValue::from_str(&format!("localhost:{PORT}")).unwrap(),
    );
    assert_eq!(send(&s.router(), req).await.status, StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn host_wrong_port_403() {
    let s = Setup::new();
    for host in [
        format!("127.0.0.1:{}", PORT + 1),
        format!("localhost:{}", PORT - 1),
        format!("127.0.0.1:0{PORT}"),
    ] {
        let reply = send(&s.router(), with_host(&host)).await;
        assert_jsonrpc(
            &reply,
            StatusCode::FORBIDDEN,
            -32600,
            Some("forbidden host"),
        );
    }
    // An absolute-form target naming another authority is refused even with a good Host header.
    let mut req = tools_list(None);
    *req.uri_mut() = format!("http://attacker.example:{PORT}/mcp")
        .parse()
        .unwrap();
    assert_eq!(send(&s.router(), req).await.status, StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn host_localhost_and_127_accepted() {
    let s = Setup::new();
    let (token, _) = s.mint_row(RowState::Running);
    for host in [
        format!("127.0.0.1:{PORT}"),
        format!("localhost:{PORT}"),
        format!("LocalHost:{PORT}"),
    ] {
        let mut req = tools_list(Some(token.expose()));
        req.headers_mut()
            .insert(header::HOST, HeaderValue::from_str(&host).unwrap());
        assert_eq!(
            send(&s.router(), req).await.status,
            StatusCode::OK,
            "{host}"
        );
    }
    let mut req = tools_list(Some(token.expose()));
    *req.uri_mut() = format!("http://localhost:{PORT}/mcp").parse().unwrap();
    assert_eq!(send(&s.router(), req).await.status, StatusCode::OK);
    assert_eq!(s.inner.seen().len(), 4);
}

fn with_origin(token: &str, origins: &[&str]) -> Request<Body> {
    let mut req = tools_list(Some(token));
    for origin in origins {
        req.headers_mut()
            .append(header::ORIGIN, HeaderValue::from_str(origin).unwrap());
    }
    req
}

#[tokio::test]
async fn origin_absent_passes() {
    let s = Setup::new();
    let (token, _) = s.mint_row(RowState::Running);
    let reply = send(&s.router(), with_origin(token.expose(), &[])).await;
    assert_eq!(reply.status, StatusCode::OK);
}

#[tokio::test]
async fn origin_present_not_allowed_403() {
    let s = Setup::new();
    let (token, _) = s.mint_row(RowState::Running);
    for origin in [
        "http://evil.example",
        "null",
        &format!("http://127.0.0.1:{PORT}"),
        &format!("http://localhost:{PORT}"),
    ] {
        let reply = send(&s.router(), with_origin(token.expose(), &[origin])).await;
        assert_jsonrpc(
            &reply,
            StatusCode::FORBIDDEN,
            -32600,
            Some("forbidden origin"),
        );
        assert!(reply.json().get("id").is_none());
    }
    assert!(s.inner.seen().is_empty());
    assert_eq!(
        s.creds.lookups(),
        0,
        "the Origin check comes before the bearer"
    );
}

#[tokio::test]
async fn origin_allowlisted_passes() {
    let s = Setup::new();
    let (token, _) = s.mint_row(RowState::Running);
    let router = s.router_with(&["http://app.example"], 4 * 1024 * 1024);
    let ok = send(
        &router,
        with_origin(token.expose(), &["http://app.example"]),
    )
    .await;
    assert_eq!(ok.status, StatusCode::OK);
    // Byte-equal only: no case folding, no trailing slash, and one header only.
    for origins in [
        &["http://APP.example"][..],
        &["http://app.example/"],
        &["http://app.example", "http://app.example"],
    ] {
        let reply = send(&router, with_origin(token.expose(), origins)).await;
        assert_eq!(reply.status, StatusCode::FORBIDDEN, "{origins:?}");
    }
}

// ---- authentication ----

fn with_authorization(value: &str) -> Request<Body> {
    let mut req = tools_list(None);
    req.headers_mut()
        .insert(header::AUTHORIZATION, HeaderValue::from_str(value).unwrap());
    req
}

fn assert_401(reply: &Reply) {
    assert_empty(reply, StatusCode::UNAUTHORIZED);
    assert_eq!(
        reply.header("www-authenticate"),
        Some(r#"Bearer error="invalid_token""#)
    );
}

#[tokio::test]
async fn auth_missing_401() {
    let s = Setup::new();
    assert_401(&send(&s.router(), tools_list(None)).await);
    assert!(s.inner.seen().is_empty());
}

#[tokio::test]
async fn auth_wrong_scheme_401() {
    let s = Setup::new();
    let (token, _) = s.mint_row(RowState::Running);
    let t = token.expose();
    for value in [
        format!("Basic {t}"),
        format!("Token {t}"),
        format!("Bearer  {t}"),
        format!("Bearer\t{t}"),
        format!("Bearer{t}"),
        format!("Bearer {t} "),
        t.to_owned(),
        "Bearer".to_owned(),
    ] {
        assert_401(&send(&s.router(), with_authorization(&value)).await);
    }
    // The scheme is case-insensitive.
    let reply = send(&s.router(), with_authorization(&format!("bEaReR {t}"))).await;
    assert_eq!(reply.status, StatusCode::OK);
    // Two Authorization headers are refused even when one is right.
    let mut req = with_authorization(&format!("Bearer {t}"));
    req.headers_mut().append(
        header::AUTHORIZATION,
        HeaderValue::from_str(&format!("Bearer {t}")).unwrap(),
    );
    assert_401(&send(&s.router(), req).await);
}

#[tokio::test]
async fn auth_malformed_length_401() {
    let s = Setup::new();
    let (token, _) = s.mint_row(RowState::Running);
    let t = token.expose();
    for value in [
        &t[..47],
        &format!("{t}A"),
        &format!("xmcp_{}", &t[5..]),
        "dmcp_",
        &format!("dmcp_{}", "=".repeat(43)),
    ] {
        assert_401(&send(&s.router(), tools_list(Some(value))).await);
    }
    assert_eq!(
        s.creds.lookups(),
        0,
        "a malformed bearer never reaches the store"
    );
}

#[tokio::test]
async fn auth_unknown_401() {
    let s = Setup::new();
    let (unknown, _) = McpToken::generate(&*s.entropy);
    assert_401(&send(&s.router(), tools_list(Some(unknown.expose()))).await);
    assert_eq!(s.creds.lookups(), 1);
}

#[tokio::test]
async fn auth_expired_401() {
    let s = Setup::new();
    let (token, _) = s.mint_row_expiring(RowState::Running, s.now() + 10);
    assert_eq!(
        send(&s.router(), tools_list(Some(token.expose())))
            .await
            .status,
        StatusCode::OK
    );
    s.clock.advance_ms(10);
    assert_401(&send(&s.router(), tools_list(Some(token.expose()))).await);
}

#[tokio::test]
async fn auth_ended_attempt_401() {
    let s = Setup::new();
    let (token, hash) = s.mint_row(RowState::Running);
    assert_eq!(
        send(&s.router(), tools_list(Some(token.expose())))
            .await
            .status,
        StatusCode::OK
    );
    s.creds.set_state(&hash, RowState::Finished);
    s.watch.attempt_ended(s.creds.binding(&hash).turn_id);
    assert_401(&send(&s.router(), tools_list(Some(token.expose()))).await);
}

#[tokio::test]
async fn auth_401_has_no_resource_metadata() {
    let s = Setup::new();
    let reply = send(&s.router(), tools_list(None)).await;
    let value = reply.header("www-authenticate").unwrap();
    assert!(!value.contains("resource_metadata"));
    assert_eq!(value, r#"Bearer error="invalid_token""#);
}

#[tokio::test]
async fn auth_responses_identical_for_all_failures() {
    let s = Setup::new();
    let (expired, _) = s.mint_row_expiring(RowState::Running, s.now() - 1);
    let (ended, _) = s.mint_row(RowState::Abandoned);
    let (closed, closed_hash) = s.mint_row(RowState::Running);
    s.creds.close_gate(&closed_hash);
    let (unknown, _) = McpToken::generate(&*s.entropy);
    let requests = vec![
        tools_list(None),
        with_authorization(&format!("Basic {}", unknown.expose())),
        tools_list(Some(&unknown.expose()[..40])),
        tools_list(Some(unknown.expose())),
        tools_list(Some(expired.expose())),
        tools_list(Some(ended.expose())),
        tools_list(Some(closed.expose())),
    ];
    let mut replies = Vec::new();
    for req in requests {
        replies.push(send(&s.router(), req).await);
    }
    for reply in &replies[1..] {
        assert_eq!(reply.status, replies[0].status);
        assert_eq!(reply.headers, replies[0].headers);
        assert_eq!(reply.body, replies[0].body);
    }
    assert_401(&replies[0]);
}

#[tokio::test]
async fn auth_store_error_503() {
    let s = Setup::new();
    let (token, _) = s.mint_row(RowState::Running);
    s.creds.set_store_down(true);
    let reply = send(&s.router(), tools_list(Some(token.expose()))).await;
    assert_empty(&reply, StatusCode::SERVICE_UNAVAILABLE);
    assert!(reply.header("www-authenticate").is_none());
    // A cached positive entry still serves for at most the cache age while the store is down…
    s.creds.set_store_down(false);
    send(&s.router(), tools_list(Some(token.expose()))).await;
    s.creds.set_store_down(true);
    assert_eq!(
        send(&s.router(), tools_list(Some(token.expose())))
            .await
            .status,
        StatusCode::OK
    );
    // …and once it ages out, the store is asked again: 503.
    s.clock.advance_ms(5_001);
    let reply = send(&s.router(), tools_list(Some(token.expose()))).await;
    assert_empty(&reply, StatusCode::SERVICE_UNAVAILABLE);
}

#[tokio::test]
async fn lookup_store_error_is_503_not_401() {
    let s = Setup::new();
    let (unknown, _) = McpToken::generate(&*s.entropy);
    s.creds.set_store_down(true);
    let reply = send(&s.router(), tools_list(Some(unknown.expose()))).await;
    assert_eq!(reply.status, StatusCode::SERVICE_UNAVAILABLE);
}

#[tokio::test]
async fn token_valid_while_attempt_starting() {
    let s = Setup::new();
    let (token, _) = s.mint_row(RowState::Starting);
    // tools/list (modern) is authenticated and forwarded.
    let reply = send(&s.router(), tools_list(Some(token.expose()))).await;
    assert_eq!(reply.status, StatusCode::OK);
    // initialize (a legacy request) passes authentication too: it gets the era refusal, not 401.
    let init = r#"{"jsonrpc":"2.0","id":0,"method":"initialize","params":{"protocolVersion":"2025-11-25"}}"#;
    let req = post(Some(token.expose())).body(Body::from(init)).unwrap();
    let reply = send(&s.router(), req).await;
    assert_jsonrpc(&reply, StatusCode::BAD_REQUEST, -32600, None);
    let seen = s.inner.seen();
    assert_eq!(seen.len(), 1);
    assert_eq!(seen[0].meta.as_ref().unwrap().method, "tools/list");
}

#[tokio::test]
async fn closed_gate_is_401_while_store_row_is_unrevoked() {
    let s = Setup::new();
    let (token, hash) = s.mint_row(RowState::Running);
    assert_eq!(
        send(&s.router(), tools_list(Some(token.expose())))
            .await
            .status,
        StatusCode::OK
    );
    // A stop begins: the harness closes the gate and the runtime calls attempt_ended at once. The row is still
    // `running` and unrevoked.
    s.creds.close_gate(&hash);
    s.watch.attempt_ended(s.creds.binding(&hash).turn_id);
    assert_401(&send(&s.router(), tools_list(Some(token.expose()))).await);
    assert_401(&send(&s.router(), tools_list(Some(token.expose()))).await);
}

#[tokio::test]
async fn closed_gate_is_401_while_store_is_down() {
    let s = Setup::new();
    let (token, hash) = s.mint_row(RowState::Running);
    assert_eq!(
        send(&s.router(), tools_list(Some(token.expose())))
            .await
            .status,
        StatusCode::OK
    );
    s.creds.close_gate(&hash);
    s.watch.attempt_ended(s.creds.binding(&hash).turn_id);
    s.creds.set_store_down(true);
    // The closed registry entry answers first: 401, never 503, and never a re-admission.
    assert_401(&send(&s.router(), tools_list(Some(token.expose()))).await);
}

#[tokio::test]
async fn canary_bearer_is_served_as_canary_and_never_reaches_cache_or_store() {
    let s = Setup::new();
    s.canary.set_serving(format!("http://127.0.0.1:{PORT}/mcp"));
    let endpoint = s
        .canary
        .open(&ProviderId::claude(), s.now() + 60_000)
        .unwrap();
    let bearer = endpoint.bearer.expose().to_owned();
    let reply = send(&s.router(), tools_list(Some(&bearer))).await;
    assert_eq!(reply.status, StatusCode::OK);
    let seen = s.inner.seen();
    assert_eq!(
        seen[0].auth.as_ref().unwrap().principal,
        Principal::Canary(ProviderId::claude())
    );
    assert_eq!(s.creds.lookups(), 0);
    assert_eq!(s.cache.len(), 0);
    drop(endpoint);
    assert_401(&send(&s.router(), tools_list(Some(&bearer))).await);
}

#[tokio::test]
async fn canary_hash_never_in_auth_cache_or_store_lookup() {
    let s = Setup::new();
    s.canary.set_serving(format!("http://127.0.0.1:{PORT}/mcp"));
    let endpoint = s
        .canary
        .open(&ProviderId::claude(), s.now() + 1_000)
        .unwrap();
    let bearer = endpoint.bearer.expose().to_owned();
    for _ in 0..3 {
        assert_eq!(
            send(&s.router(), tools_list(Some(&bearer))).await.status,
            StatusCode::OK
        );
    }
    // Expired: 401 like any unknown token, answered by the registry. Neither the cache nor the runtime's
    // lookup ever saw the hash, before or after.
    s.clock.advance_ms(1_000);
    assert_401(&send(&s.router(), tools_list(Some(&bearer))).await);
    drop(endpoint);
    assert_401(&send(&s.router(), tools_list(Some(&bearer))).await);
    assert_eq!(s.cache.len(), 0);
    assert_eq!(s.creds.lookups(), 0);
}

// ---- content type, size, JSON ----

#[tokio::test]
async fn content_type_not_json_415() {
    let s = Setup::new();
    let (token, _) = s.mint_row(RowState::Running);
    for content_type in [
        Some("text/plain"),
        Some("application/jsonx"),
        Some("application/json-seq"),
        Some("multipart/form-data"),
        None,
    ] {
        let mut req = tools_list(Some(token.expose()));
        match content_type {
            Some(ct) => {
                req.headers_mut()
                    .insert(header::CONTENT_TYPE, HeaderValue::from_static(ct));
            }
            None => {
                req.headers_mut().remove(header::CONTENT_TYPE);
            }
        }
        assert_empty(
            &send(&s.router(), req).await,
            StatusCode::UNSUPPORTED_MEDIA_TYPE,
        );
    }
    for content_type in ["application/json; charset=utf-8", "Application/JSON"] {
        let mut req = tools_list(Some(token.expose()));
        req.headers_mut()
            .insert(header::CONTENT_TYPE, HeaderValue::from_static(content_type));
        assert_eq!(send(&s.router(), req).await.status, StatusCode::OK);
    }
}

#[tokio::test]
async fn body_over_limit_413() {
    let s = Setup::new();
    let (token, _) = s.mint_row(RowState::Running);
    let limit = TOOLS_LIST.len() as u64;
    let router = s.router_with(&[], limit);
    // Exactly at the limit passes.
    assert_eq!(
        send(&router, tools_list(Some(token.expose()))).await.status,
        StatusCode::OK
    );
    // One byte over, without a Content-Length header (read with the hard limit).
    let body = format!("{TOOLS_LIST} ");
    let req = post(Some(token.expose()))
        .body(Body::from(body.clone()))
        .unwrap();
    assert_empty(&send(&router, req).await, StatusCode::PAYLOAD_TOO_LARGE);
    // A declared length over the limit is refused before reading, also across chunks.
    let req = post(Some(token.expose()))
        .header(header::CONTENT_LENGTH, body.len().to_string())
        .body(Body::from(body))
        .unwrap();
    assert_empty(&send(&router, req).await, StatusCode::PAYLOAD_TOO_LARGE);
    let chunks: Vec<Result<&'static str, std::io::Error>> =
        (0..10).map(|_| Ok("{\"jsonrpc\":\"2.0\",")).collect();
    let req = post(Some(token.expose()))
        .body(Body::from_stream(futures::stream::iter(chunks)))
        .unwrap();
    assert_empty(&send(&router, req).await, StatusCode::PAYLOAD_TOO_LARGE);
    assert_eq!(s.inner.seen().len(), 1);
}

#[tokio::test]
async fn broken_body_stream_is_400() {
    let s = Setup::new();
    let (token, _) = s.mint_row(RowState::Running);
    let chunks: Vec<Result<&'static str, std::io::Error>> =
        vec![Ok("{"), Err(std::io::Error::other("reset"))];
    let req = post(Some(token.expose()))
        .body(Body::from_stream(futures::stream::iter(chunks)))
        .unwrap();
    assert_jsonrpc(
        &send(&s.router(), req).await,
        StatusCode::BAD_REQUEST,
        -32700,
        None,
    );
}

#[tokio::test]
async fn batch_array_400() {
    let s = Setup::new();
    let (token, _) = s.mint_row(RowState::Running);
    for body in [
        format!("[{TOOLS_LIST}]"),
        format!(" \n[{TOOLS_LIST}]"),
        "[]".to_owned(),
    ] {
        let req = post(Some(token.expose())).body(Body::from(body)).unwrap();
        let reply = send(&s.router(), req).await;
        assert_jsonrpc(
            &reply,
            StatusCode::BAD_REQUEST,
            -32600,
            Some("batching is not supported"),
        );
        assert!(reply.json().get("id").is_none());
    }
    assert!(s.inner.seen().is_empty());
}

#[tokio::test]
async fn invalid_json_400() {
    let s = Setup::new();
    let (token, _) = s.mint_row(RowState::Running);
    for body in ["{", "", "{\"a\":1} {\"b\":2}", "\u{feff}{}", "nul"] {
        let req = post(Some(token.expose())).body(Body::from(body)).unwrap();
        let reply = send(&s.router(), req).await;
        assert_jsonrpc(&reply, StatusCode::BAD_REQUEST, -32700, None);
        assert!(reply.json().get("id").is_none());
    }
}

#[tokio::test]
async fn notification_202_empty() {
    let s = Setup::new();
    let (token, hash) = s.mint_row(RowState::Running);
    let initialized = r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#;
    let req = post(Some(token.expose()))
        .body(Body::from(initialized))
        .unwrap();
    assert_empty(&send(&s.router(), req).await, StatusCode::ACCEPTED);
    assert!(s.hooks.calls().is_empty());
    // notifications/cancelled is acted on first: every live entry under this bearer and id.
    for (id, expected) in [
        ("3", JsonRpcId::Num(3)),
        (
            "\"server-discover-probe-1\"",
            JsonRpcId::Str("server-discover-probe-1".into()),
        ),
    ] {
        let cancelled = format!(
            r#"{{"jsonrpc":"2.0","method":"notifications/cancelled","params":{{"requestId":{id},"reason":"x"}}}}"#
        );
        let req = post(Some(token.expose()))
            .body(Body::from(cancelled))
            .unwrap();
        assert_empty(&send(&s.router(), req).await, StatusCode::ACCEPTED);
        assert_eq!(
            s.hooks.calls().last(),
            Some(&Hook::Cancel(TokenKey::of(&hash), expected))
        );
    }
    // A cancel without a usable requestId is ignored.
    let bad = r#"{"jsonrpc":"2.0","method":"notifications/cancelled","params":{"requestId":null}}"#;
    let req = post(Some(token.expose())).body(Body::from(bad)).unwrap();
    assert_empty(&send(&s.router(), req).await, StatusCode::ACCEPTED);
    assert_eq!(s.hooks.calls().len(), 2);
    assert!(s.inner.seen().is_empty(), "nothing is forwarded");
}

#[tokio::test]
async fn client_response_message_202() {
    let s = Setup::new();
    let (token, _) = s.mint_row(RowState::Running);
    for body in [
        r#"{"jsonrpc":"2.0","id":5,"result":{}}"#,
        r#"{"jsonrpc":"2.0","id":5,"error":{"code":-1,"message":"no"}}"#,
        "42",
    ] {
        let req = post(Some(token.expose())).body(Body::from(body)).unwrap();
        assert_empty(&send(&s.router(), req).await, StatusCode::ACCEPTED);
    }
    assert!(s.inner.seen().is_empty());
}

#[tokio::test]
async fn malformed_request_400_32600() {
    let s = Setup::new();
    let (token, _) = s.mint_row(RowState::Running);
    for body in [
        r#"{"jsonrpc":"2.0","id":null,"method":"tools/list"}"#,
        r#"{"jsonrpc":"2.0","id":1.5,"method":"tools/list"}"#,
        r#"{"jsonrpc":"2.0","id":1,"method":7}"#,
    ] {
        let req = post(Some(token.expose()))
            .header("mcp-protocol-version", "2026-07-28")
            .body(Body::from(body))
            .unwrap();
        let reply = send(&s.router(), req).await;
        assert_jsonrpc(
            &reply,
            StatusCode::BAD_REQUEST,
            -32600,
            Some("invalid request"),
        );
    }
    // A repeated protocol version header is not trusted either.
    let req = post(Some(token.expose()))
        .header("mcp-protocol-version", "2026-07-28")
        .header("mcp-protocol-version", "2025-11-25")
        .body(Body::from(TOOLS_LIST))
        .unwrap();
    assert_eq!(send(&s.router(), req).await.status, StatusCode::BAD_REQUEST);
    assert!(s.inner.seen().is_empty());
}

// ---- session ids, forwarding, eras ----

#[tokio::test]
async fn no_mcp_session_id_header_ever() {
    let s = Setup::new();
    let (token, _) = s.mint_row(RowState::Running);
    // The inner service sets one; the perimeter removes it (`send` asserts it is absent).
    let reply = send(&s.router(), tools_list(Some(token.expose()))).await;
    assert_eq!(reply.status, StatusCode::OK);
    assert!(
        reply.header("x-accel-buffering").is_none(),
        "JSON is not SSE"
    );
    // Rejections carry none either.
    send(&s.router(), tools_list(None)).await;
    send(&s.router(), request("GET", "/mcp")).await;
}

#[tokio::test]
async fn inbound_session_id_ignored() {
    let s = Setup::new();
    let (token, _) = s.mint_row(RowState::Running);
    let mut req = tools_list(Some(token.expose()));
    req.headers_mut()
        .insert("mcp-session-id", HeaderValue::from_static("client-session"));
    let reply = send(&s.router(), req).await;
    assert_eq!(reply.status, StatusCode::OK);
    let seen = s.inner.seen();
    assert_eq!(seen.len(), 1);
    assert_forwarded_cleanly(&seen[0]);
}

#[tokio::test]
async fn modern_request_forwarded_with_context() {
    let s = Setup::new();
    let (token, hash) = s.mint_row(RowState::Running);
    let router = s.router();
    send(&router, tools_list(Some(token.expose()))).await;
    // The era also follows from the `_meta` key alone.
    let req = post(Some(token.expose()))
        .body(Body::from(TOOLS_LIST))
        .unwrap();
    send(&router, req).await;
    let seen = s.inner.seen();
    assert_eq!(seen.len(), 2);
    for f in &seen {
        assert_forwarded_cleanly(f);
        let auth = f.auth.as_ref().unwrap();
        assert_eq!(auth.principal, Principal::Turn(s.creds.binding(&hash)));
        assert_eq!(auth.token_key, TokenKey::of(&hash));
        assert_eq!(f.body, TOOLS_LIST.as_bytes());
    }
    let header_meta = seen[0].meta.as_ref().unwrap();
    assert_eq!(header_meta.era, Era::Modern);
    assert_eq!(header_meta.protocol_version.as_deref(), Some("2026-07-28"));
    assert_eq!(header_meta.method, "tools/list");
    assert_eq!(header_meta.id, JsonRpcId::Num(1));
    let meta_only = seen[1].meta.as_ref().unwrap();
    assert_eq!(meta_only.era, Era::Modern);
    assert_eq!(meta_only.protocol_version, None);
    assert_ne!(
        seen[0].instance, seen[1].instance,
        "one instance per request"
    );
    assert!(
        s.hooks.calls().is_empty(),
        "a JSON answer disarms the guard"
    );
}

#[tokio::test]
async fn legacy_request_refused_400_32600() {
    let s = Setup::new();
    let (token, _) = s.mint_row(RowState::Running);
    let initialize = r#"{"jsonrpc":"2.0","id":0,"method":"initialize","params":{"protocolVersion":"2025-11-25","capabilities":{},"clientInfo":{"name":"claude-code","version":"2.1.332"}}}"#;
    let list = r#"{"jsonrpc":"2.0","id":"l-1","method":"tools/list"}"#;
    let cases = [
        // an initialize (Claude with MCP_SDK_GENERATION=v1 sends it without the header)
        (
            post(Some(token.expose()))
                .body(Body::from(initialize))
                .unwrap(),
            JsonRpcId::Num(0),
        ),
        // a request with the legacy header 2025-11-25
        (
            post(Some(token.expose()))
                .header("mcp-protocol-version", "2025-11-25")
                .body(Body::from(list))
                .unwrap(),
            JsonRpcId::Str("l-1".into()),
        ),
        // a request with no protocol version at all
        (
            post(Some(token.expose())).body(Body::from(list)).unwrap(),
            JsonRpcId::Str("l-1".into()),
        ),
        // any other header value without the modern `_meta` key
        (
            post(Some(token.expose()))
                .header("mcp-protocol-version", "2027-01-01")
                .body(Body::from(list))
                .unwrap(),
            JsonRpcId::Str("l-1".into()),
        ),
    ];
    for (req, id) in cases {
        let reply = send(&s.router(), req).await;
        assert_jsonrpc(
            &reply,
            StatusCode::BAD_REQUEST,
            -32600,
            Some("unsupported MCP-Protocol-Version"),
        );
        assert_eq!(reply.json()["id"], id.to_json());
    }
    assert!(
        s.inner.seen().is_empty(),
        "nothing reaches the server or the dispatcher"
    );
    assert!(s.hooks.calls().is_empty());
}

#[tokio::test]
async fn sse_response_guarded_until_its_end() {
    let s = Setup::new();
    let (token, _) = s.mint_row(RowState::Running);
    s.inner.reply_with(InnerReply::Sse);
    let resp = s
        .router()
        .oneshot(tools_list(Some(token.expose())))
        .await
        .unwrap();
    assert_eq!(
        resp.headers().get("x-accel-buffering").unwrap(),
        "no",
        "SSE responses are never buffered by a proxy"
    );
    assert_eq!(
        resp.headers().get(header::CACHE_CONTROL).unwrap(),
        "no-store"
    );
    let instance = s.inner.seen()[0].instance.unwrap();
    // Dropped before its end: a disconnect of a modern request.
    drop(resp);
    assert_eq!(
        s.hooks.calls(),
        vec![Hook::Disconnect(instance, Era::Modern)]
    );
    // Read to its end: nothing.
    let reply = send(&s.router(), tools_list(Some(token.expose()))).await;
    assert_eq!(reply.body, b"data: {}\n\n");
    assert_eq!(s.hooks.calls().len(), 1);
}

#[tokio::test]
async fn dropped_pending_response_reports_disconnect() {
    let s = Setup::new();
    let (token, _) = s.mint_row(RowState::Running);
    // An inner service that never answers: the perimeter's future is dropped while it waits.
    let pending = McpService::new(tower::service_fn(|_req: Request<Body>| {
        futures::future::pending::<Result<Response<Body>, Infallible>>()
    }));
    let router = router(
        PerimeterConfig {
            port: PORT,
            allowed_origins: Vec::new(),
            max_request_size: 1024,
        },
        PerimeterParts {
            auth: s.cache.clone(),
            credentials: s.creds.clone(),
            canary: s.canary.clone(),
            inflight: s.hooks.clone(),
        },
        pending,
    );
    let mut fut = Box::pin(router.oneshot(tools_list(Some(token.expose()))));
    let waker = futures::task::noop_waker();
    let mut cx = Context::from_waker(&waker);
    for _ in 0..8 {
        assert!(fut.as_mut().poll(&mut cx).is_pending());
    }
    drop(fut);
    assert_eq!(
        s.hooks.calls(),
        vec![Hook::Disconnect(RequestInstance(1), Era::Modern)]
    );
}

#[test]
fn perimeter_config_from_mcp_config() {
    let cfg = McpConfig {
        allowed_origins: vec!["http://a.example".into()],
        ..McpConfig::default()
    };
    let p = PerimeterConfig::new(&cfg, 5000);
    assert_eq!(p.port, 5000);
    assert_eq!(p.allowed_origins, vec!["http://a.example".to_owned()]);
    assert_eq!(p.max_request_size, 4 * 1024 * 1024);
    let s = Setup::new();
    let parts = PerimeterParts {
        auth: s.cache.clone(),
        credentials: s.creds.clone(),
        canary: s.canary.clone(),
        inflight: s.hooks.clone(),
    };
    assert!(format!("{parts:?}").contains("PerimeterParts"));
}

// ---- logging ----

/// A minimal subscriber that renders every event's fields, so a test can search the log text.
#[derive(Default)]
struct Capture {
    lines: Arc<StdMutex<Vec<String>>>,
}

struct Fields<'a>(&'a mut String);

impl tracing::field::Visit for Fields<'_> {
    fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn fmt::Debug) {
        use std::fmt::Write as _;
        let _ = write!(self.0, "{}={:?} ", field.name(), value);
    }
}

impl tracing::Subscriber for Capture {
    fn enabled(&self, _: &tracing::Metadata<'_>) -> bool {
        true
    }
    fn max_level_hint(&self) -> Option<tracing::level_filters::LevelFilter> {
        Some(tracing::level_filters::LevelFilter::TRACE)
    }
    fn new_span(&self, _: &tracing::span::Attributes<'_>) -> tracing::span::Id {
        tracing::span::Id::from_u64(1)
    }
    fn record(&self, _: &tracing::span::Id, _: &tracing::span::Record<'_>) {}
    fn record_follows_from(&self, _: &tracing::span::Id, _: &tracing::span::Id) {}
    fn event(&self, event: &tracing::Event<'_>) {
        let mut line = String::new();
        event.record(&mut Fields(&mut line));
        self.lines.lock().unwrap().push(line);
    }
    fn enter(&self, _: &tracing::span::Id) {}
    fn exit(&self, _: &tracing::span::Id) {}
}

#[tokio::test]
async fn rejections_never_log_body() {
    let capture = Capture::default();
    let lines = capture.lines.clone();
    let _default = tracing::subscriber::set_default(capture);

    let s = Setup::new();
    let (token, _) = s.mint_row(RowState::Running);
    let secret = "PLANTED-SECRET-7f3a";
    let body =
        format!(r#"{{"jsonrpc":"2.0","id":1,"method":"tools/list","params":{{"x":"{secret}"}}}}"#);
    let mut cases = Vec::new();
    // 403 host, 403 origin, 401 (bearer and body planted), 415, 413, 400 batch, 400 legacy.
    let mut host = post(Some(token.expose()))
        .body(Body::from(body.clone()))
        .unwrap();
    host.headers_mut().insert(
        header::HOST,
        HeaderValue::from_str(&format!("{secret}:1")).unwrap(),
    );
    cases.push(host);
    let mut origin = post(Some(token.expose()))
        .body(Body::from(body.clone()))
        .unwrap();
    origin
        .headers_mut()
        .insert(header::ORIGIN, HeaderValue::from_str(secret).unwrap());
    cases.push(origin);
    let (unknown, _) = McpToken::generate(&*s.entropy);
    cases.push(
        post(Some(unknown.expose()))
            .body(Body::from(body.clone()))
            .unwrap(),
    );
    let mut ct = post(Some(token.expose()))
        .body(Body::from(body.clone()))
        .unwrap();
    ct.headers_mut()
        .insert(header::CONTENT_TYPE, HeaderValue::from_str(secret).unwrap());
    cases.push(ct);
    cases.push(
        post(Some(token.expose()))
            .body(Body::from(format!("[{body}]")))
            .unwrap(),
    );
    cases.push(
        post(Some(token.expose()))
            .body(Body::from(body.clone()))
            .unwrap(),
    );
    let small = s.router_with(&[], 16);
    for (i, req) in cases.into_iter().enumerate() {
        let reply = send(&s.router(), req).await;
        assert!(reply.status.is_client_error(), "case {i}: {}", reply.status);
    }
    let req = post(Some(token.expose())).body(Body::from(body)).unwrap();
    assert_eq!(
        send(&small, req).await.status,
        StatusCode::PAYLOAD_TOO_LARGE
    );

    let lines = lines.lock().unwrap().clone();
    assert!(lines.len() >= 7, "every refusal logs its reason: {lines:?}");
    for code in [
        "host",
        "origin",
        "auth",
        "content_type",
        "batch",
        "legacy_era",
        "size",
    ] {
        assert!(
            lines
                .iter()
                .any(|l| l.contains(&format!("reason=\"{code}\""))),
            "{code}: {lines:?}"
        );
    }
    let all = lines.join("\n");
    for planted in [secret, token.expose(), unknown.expose()] {
        assert!(!all.contains(planted), "logged: {all}");
    }
}
