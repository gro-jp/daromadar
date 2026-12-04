//! SEC-NET-01 to SEC-NET-04 and SEC-NET-11 (spec 14 §10, INV-15): the MCP server answers only a fresh bearer
//! of a live turn attempt, from this host, without an `Origin`, and offers no OAuth discovery. Every request
//! goes through the router with `tower::ServiceExt::oneshot` (no socket).

use crate::test_support::{PORT, RowState, Setup, send, tools_list};
use axum::body::Body;
use axum::http::header::{self, HeaderValue};
use axum::http::{Request, StatusCode};
use daromadar_types::dispatch::{AttemptRevocations as _, McpToken, TokenHash};

fn assert_401(status: StatusCode, headers: &axum::http::HeaderMap, body: &[u8]) {
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    assert_eq!(
        headers.get(header::WWW_AUTHENTICATE).unwrap(),
        r#"Bearer error="invalid_token""#
    );
    assert!(body.is_empty());
}

#[tokio::test]
async fn sec_net_01_missing_wrong_ended_and_foreign_bearers_get_401() {
    let s = Setup::new();
    let router = s.router();

    // No bearer.
    let reply = send(&router, tools_list(None)).await;
    assert_401(reply.status, &reply.headers, &reply.body);

    // A wrong bearer: well-formed, unknown.
    let (wrong, _) = McpToken::generate(&*s.entropy);
    let reply = send(&router, tools_list(Some(wrong.expose()))).await;
    assert_401(reply.status, &reply.headers, &reply.body);

    // The bearer of an ended attempt, also after it authenticated while the attempt ran.
    let (ended, ended_hash) = s.mint_row(RowState::Running);
    assert_eq!(
        send(&router, tools_list(Some(ended.expose()))).await.status,
        StatusCode::OK
    );
    s.creds.set_state(&ended_hash, RowState::Finished);
    s.watch.attempt_ended(s.creds.binding(&ended_hash).turn_id);
    let reply = send(&router, tools_list(Some(ended.expose()))).await;
    assert_401(reply.status, &reply.headers, &reply.body);

    // The bearer of another turn, used with this turn's session id: the server keeps no sessions, the session
    // header selects nothing, and the other turn's ended attempt decides.
    let (this_turn, _) = s.mint_row(RowState::Running);
    let (other_turn, other_hash) = s.mint_row(RowState::Running);
    s.creds.set_state(&other_hash, RowState::Abandoned);
    assert_eq!(
        send(&router, tools_list(Some(this_turn.expose())))
            .await
            .status,
        StatusCode::OK
    );
    let mut req = tools_list(Some(other_turn.expose()));
    req.headers_mut().insert(
        "mcp-session-id",
        HeaderValue::from_static("session-of-this-turn"),
    );
    let reply = send(&router, req).await;
    assert_401(reply.status, &reply.headers, &reply.body);

    // A live bearer of another turn authenticates as that turn, never as this one.
    let (live_other, live_other_hash) = s.mint_row(RowState::Running);
    send(&router, tools_list(Some(live_other.expose()))).await;
    let forwarded = s.inner.seen();
    let last = forwarded.last().unwrap().auth.clone().unwrap();
    assert_eq!(
        last.principal,
        crate::Principal::Turn(s.creds.binding(&live_other_hash))
    );
    assert_eq!(forwarded.len(), 3, "no refused request was forwarded");
}

#[tokio::test]
async fn sec_net_02_foreign_host_gets_403() {
    let s = Setup::new();
    let (token, _) = s.mint_row(RowState::Running);
    let mut req = tools_list(Some(token.expose()));
    req.headers_mut().insert(
        header::HOST,
        HeaderValue::from_str(&format!("attacker.example:{PORT}")).unwrap(),
    );
    let reply = send(&s.router(), req).await;
    assert_eq!(reply.status, StatusCode::FORBIDDEN);
    assert_eq!(reply.json()["error"]["message"], "forbidden host");
    assert!(s.inner.seen().is_empty());
    assert_eq!(
        s.creds.lookups(),
        0,
        "refused before the bearer is looked at"
    );
}

#[tokio::test]
async fn sec_net_03_any_origin_gets_403() {
    let s = Setup::new(); // mcp.allowed_origins = [] (the default)
    let (token, _) = s.mint_row(RowState::Running);
    for origin in [
        "http://evil.example".to_owned(),
        "null".to_owned(),
        format!("http://127.0.0.1:{PORT}"),
        format!("http://localhost:{PORT}"),
    ] {
        let mut req = tools_list(Some(token.expose()));
        req.headers_mut()
            .insert(header::ORIGIN, HeaderValue::from_str(&origin).unwrap());
        let reply = send(&s.router(), req).await;
        assert_eq!(reply.status, StatusCode::FORBIDDEN, "{origin}");
        assert_eq!(reply.json()["error"]["message"], "forbidden origin");
    }
    assert!(s.inner.seen().is_empty());
}

#[tokio::test]
async fn sec_net_04_no_oauth_metadata_and_no_resource_metadata_on_401() {
    let s = Setup::new();
    for path in [
        "/.well-known/oauth-protected-resource",
        "/.well-known/oauth-protected-resource/mcp",
        "/.well-known/oauth-authorization-server",
        "/.well-known/openid-configuration",
    ] {
        let req = Request::builder()
            .method("GET")
            .uri(path)
            .header(header::HOST, format!("127.0.0.1:{PORT}"))
            .body(Body::empty())
            .unwrap();
        let reply = send(&s.router(), req).await;
        assert_eq!(reply.status, StatusCode::NOT_FOUND, "{path}");
        assert!(reply.body.is_empty());
    }
    let reply = send(&s.router(), tools_list(None)).await;
    let www = reply.header("www-authenticate").unwrap();
    assert!(!www.contains("resource_metadata"), "{www}");
}

#[test]
fn sec_net_11_token_compare_is_constant_time() {
    // The comparator returns subtle::Choice, the constant-time primitive; a short-circuiting `==` cannot hide
    // behind it.
    let a = TokenHash([0x5a; 32]);
    let choice: subtle::Choice = crate::auth::token_hash_eq(&a, &a);
    assert_eq!(choice.unwrap_u8(), 1);
    for i in [0, 15, 31] {
        let mut b = a;
        b.0[i] = 0;
        assert_eq!(
            crate::auth::token_hash_eq(&a, &b).unwrap_u8(),
            0,
            "byte {i}"
        );
    }
}
