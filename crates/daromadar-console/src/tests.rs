//! Router tests over the fakes (spec 09 Tests, fast tier): `tower::ServiceExt::oneshot`, no socket.

use crate::services::{ConflictKind, Dependency, Health, ServiceError};
use crate::test_util::{FakeCall, FakeConsole, FakeRun, approval_fixture};
use crate::wire::{
    ApprovalState, DecisionKind, ErrorEnvelope, NotificationView, OpenQuestion, ReadState,
    RunStatus, Severity, TranscriptEvent, WaitView,
};
use axum::body::{Body, to_bytes};
use axum::http::{HeaderMap, Method, Request, StatusCode, header};
use daromadar_types::{ApprovalId, NotificationId, RunId, TaintSet, TrustLevel, WorkspaceId};
use serde_json::{Value, json};
use tower::ServiceExt;

const HOST: &str = "127.0.0.1:3939";

struct Resp {
    status: StatusCode,
    headers: HeaderMap,
    body: Vec<u8>,
}

impl Resp {
    fn json(&self) -> Value {
        serde_json::from_slice(&self.body).unwrap_or(Value::Null)
    }

    /// The error code of an error answer.
    fn code(&self) -> String {
        serde_json::from_slice::<ErrorEnvelope>(&self.body)
            .map(|e| e.error.code)
            .unwrap_or_default()
    }
}

async fn send(app: &FakeConsole, req: Request<Body>) -> Resp {
    let resp = app.router().oneshot(req).await.unwrap();
    let status = resp.status();
    let headers = resp.headers().clone();
    let body = to_bytes(resp.into_body(), usize::MAX)
        .await
        .unwrap()
        .to_vec();
    Resp {
        status,
        headers,
        body,
    }
}

fn builder(method: Method, path: &str) -> axum::http::request::Builder {
    Request::builder()
        .method(method)
        .uri(path)
        .header(header::HOST, HOST)
}

/// An authenticated request without a body.
async fn call(app: &FakeConsole, method: Method, path: &str) -> Resp {
    let req = builder(method, path)
        .header(header::AUTHORIZATION, app.bearer())
        .body(Body::empty())
        .unwrap();
    send(app, req).await
}

/// An authenticated request with a JSON body.
async fn call_json(app: &FakeConsole, method: Method, path: &str, body: &Value) -> Resp {
    let req = builder(method, path)
        .header(header::AUTHORIZATION, app.bearer())
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(serde_json::to_vec(body).unwrap()))
        .unwrap();
    send(app, req).await
}

fn add_run(app: &FakeConsole) -> RunId {
    let id = app.new_id();
    app.services.insert_run(FakeRun::new(
        app.workspace_id,
        id,
        "task",
        FakeConsole::START_MS,
    ));
    id
}

fn digest_text(b: u8) -> String {
    format!("sha256:{}", format!("{b:02x}").repeat(32))
}

/// `Content-Security-Policy`, copied from the spec 09 §2.2 table, not from the crate's constant.
pub(crate) const SPEC_CSP: &str = "default-src 'self'; script-src 'self'; style-src 'self'; img-src 'self' data:; connect-src 'self'; font-src 'self'; object-src 'none'; base-uri 'none'; form-action 'self'; frame-ancestors 'none'";

/// `Permissions-Policy`, copied from the spec 09 §2.2 table.
pub(crate) const SPEC_PERMISSIONS_POLICY: &str =
    "camera=(), microphone=(), geolocation=(), clipboard-read=()";

#[tokio::test]
async fn api_auth() {
    let app = FakeConsole::new();
    let ok = call(&app, Method::GET, "/api/v1/runs").await;
    assert_eq!(ok.status, StatusCode::OK);
    assert_eq!(app.auth.touches().len(), 1, "first use is recorded");

    let plain = |auth: Option<String>, cookie: bool| {
        let mut b = builder(Method::GET, "/api/v1/runs");
        if let Some(a) = auth {
            b = b.header(header::AUTHORIZATION, a);
        }
        if cookie {
            b = b.header(header::COOKIE, "daromadar_session=abc");
        }
        b.body(Body::empty()).unwrap()
    };
    let unknown = format!("Bearer dmd1_{}", "A".repeat(43));
    for (auth, cookie) in [
        (None, false),
        (None, true),
        (Some("Bearer".to_owned()), false),
        (Some(format!("Basic {}", app.token())), false),
        (Some("Bearer dmd1_short".to_owned()), false),
        (Some(app.token().to_owned()), false),
        (Some(unknown), false),
    ] {
        let r = send(&app, plain(auth.clone(), cookie)).await;
        assert_eq!(
            r.status,
            StatusCode::UNAUTHORIZED,
            "{auth:?} cookie={cookie}"
        );
        assert_eq!(r.code(), "unauthenticated");
        assert_eq!(r.headers[header::WWW_AUTHENTICATE], "Bearer");
    }
    let lower = send(&app, plain(Some(format!("bearer {}", app.token())), false)).await;
    assert_eq!(
        lower.status,
        StatusCode::OK,
        "the scheme is case-insensitive"
    );

    // last_used_at_ms at most once per 60 s.
    app.clock.advance_ms(59_000);
    call(&app, Method::GET, "/api/v1/runs").await;
    assert_eq!(app.auth.touches().len(), 1);
    app.clock.advance_ms(1_000);
    call(&app, Method::GET, "/api/v1/runs").await;
    assert_eq!(app.auth.touches().len(), 2);

    let hash = app.token_row.token_hash;
    app.auth.update(hash, |r| {
        r.expires_at_ms = Some(FakeConsole::START_MS + 60_000)
    });
    assert_eq!(
        call(&app, Method::GET, "/api/v1/runs").await.status,
        StatusCode::UNAUTHORIZED,
        "expired"
    );
}

#[tokio::test]
async fn api_auth_refuses_rows_that_do_not_admit() {
    for change in [
        (|r: &mut crate::services::ApiTokenRow| r.revoked_at_ms = Some(1)) as fn(&mut _),
        |r| r.kind = crate::services::ApiTokenKind::Device,
        |r| r.scopes = vec!["runs:read".into()],
        |r| r.token_hash = [9; 32],
    ] {
        let fresh = FakeConsole::new();
        fresh.auth.update(fresh.token_row.token_hash, change);
        let r = call(&fresh, Method::GET, "/api/v1/runs").await;
        assert_eq!(r.status, StatusCode::UNAUTHORIZED);
        assert!(
            fresh.services.calls().is_empty(),
            "no service call without a caller"
        );
    }
}

#[tokio::test]
async fn auth_rows_mac_verified_and_store_errors() {
    let app = FakeConsole::new();
    app.auth.fail_mac(app.token_row.token_hash);
    let r = call(&app, Method::GET, "/api/v1/runs").await;
    assert_eq!(r.status, StatusCode::UNAUTHORIZED);
    assert_eq!(
        app.auth.mac_invalid_count(),
        1,
        "one auth.mac_invalid per failed lookup"
    );
    assert!(app.services.calls().is_empty());

    let app = FakeConsole::new();
    app.auth
        .fail_lookups(Some(ServiceError::Unavailable(Dependency::Postgres)));
    let r = call(&app, Method::GET, "/api/v1/runs").await;
    assert_eq!(r.status, StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(r.json()["error"]["details"]["dependency"], "postgres");

    let app = FakeConsole::new();
    app.auth.fail_lookups(Some(ServiceError::NotFound));
    let r = call(&app, Method::GET, "/api/v1/runs").await;
    assert_eq!(
        r.status,
        StatusCode::UNAUTHORIZED,
        "any other store error fails closed"
    );

    let app = FakeConsole::new();
    app.auth
        .fail_touches(Some(ServiceError::Unavailable(Dependency::Postgres)));
    assert_eq!(
        call(&app, Method::GET, "/api/v1/runs").await.status,
        StatusCode::OK,
        "a failed touch does not fail the request"
    );
}

#[tokio::test]
async fn api_content_type() {
    let app = FakeConsole::new();
    for ct in ["text/plain", "application/x-www-form-urlencoded"] {
        let req = builder(Method::POST, "/api/v1/runs")
            .header(header::AUTHORIZATION, app.bearer())
            .header(header::CONTENT_TYPE, ct)
            .body(Body::from("prompt=x"))
            .unwrap();
        let r = send(&app, req).await;
        assert_eq!(r.status, StatusCode::UNSUPPORTED_MEDIA_TYPE, "{ct}");
        assert_eq!(r.code(), "unsupported_media_type");
    }
    let no_type = builder(Method::POST, "/api/v1/runs")
        .header(header::AUTHORIZATION, app.bearer())
        .body(Body::from("{\"prompt\":\"x\"}"))
        .unwrap();
    assert_eq!(
        send(&app, no_type).await.status,
        StatusCode::UNSUPPORTED_MEDIA_TYPE
    );
    assert!(app.services.calls().is_empty());
    let ok = call_json(&app, Method::POST, "/api/v1/runs", &json!({"prompt": "x"})).await;
    assert_eq!(ok.status, StatusCode::CREATED);
}

#[tokio::test]
async fn host_guard() {
    misdirected_on(&["/api/v1/health", "/api/v1/runs"]).await;
}

#[tokio::test]
async fn host_guard_static_and_unknown_routes() {
    misdirected_on(&["/static/htmx-2.0.11.min.js", "/nowhere"]).await;
}

/// Every foreign or missing `Host` gets 421 with an empty body and the security headers, before any auth.
async fn misdirected_on(paths: &[&str]) {
    let app = FakeConsole::new();
    for &path in paths {
        for host in ["evil.example:3939", "127.0.0.1:3940", "127.0.0.1"] {
            let req = Request::builder()
                .uri(path)
                .header(header::HOST, host)
                .header(header::AUTHORIZATION, app.bearer())
                .body(Body::empty())
                .unwrap();
            let r = send(&app, req).await;
            assert_eq!(r.status, StatusCode::MISDIRECTED_REQUEST, "{path} {host}");
            assert!(r.body.is_empty());
            assert_eq!(r.headers["x-frame-options"], "DENY");
        }
        let no_host = Request::builder().uri(path).body(Body::empty()).unwrap();
        assert_eq!(
            send(&app, no_host).await.status,
            StatusCode::MISDIRECTED_REQUEST
        );
    }
    assert!(app.services.calls().is_empty());
}

#[tokio::test]
async fn host_guard_redirects_localhost() {
    let app = FakeConsole::new();
    for host in ["localhost:3939", "[::1]:3939"] {
        let req = Request::builder()
            .uri("/api/v1/runs?limit=5")
            .header(header::HOST, host)
            .body(Body::empty())
            .unwrap();
        let r = send(&app, req).await;
        assert_eq!(r.status, StatusCode::PERMANENT_REDIRECT, "{host}");
        assert_eq!(
            r.headers[header::LOCATION],
            "http://127.0.0.1:3939/api/v1/runs?limit=5"
        );
        assert!(r.headers.get(header::SET_COOKIE).is_none());
    }
    assert!(app.services.calls().is_empty());
}

#[tokio::test]
async fn security_headers_everywhere() {
    let app = FakeConsole::new();
    let unauth = send(
        &app,
        builder(Method::GET, "/api/v1/runs")
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    let public = send(
        &app,
        builder(Method::GET, "/api/v1/health")
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    for r in [
        call(&app, Method::GET, "/api/v1/runs").await,
        call(&app, Method::GET, "/api/v1/nope").await,
        unauth,
        public,
    ] {
        let h = &r.headers;
        assert_eq!(h[header::CONTENT_SECURITY_POLICY], SPEC_CSP);
        assert_eq!(h[header::X_CONTENT_TYPE_OPTIONS], "nosniff");
        assert_eq!(h[header::X_FRAME_OPTIONS], "DENY");
        assert_eq!(h[header::REFERRER_POLICY], "no-referrer");
        assert_eq!(h["cross-origin-opener-policy"], "same-origin");
        assert_eq!(h["cross-origin-resource-policy"], "same-origin");
        assert_eq!(h["permissions-policy"], SPEC_PERMISSIONS_POLICY);
        assert_eq!(h[header::CACHE_CONTROL], "no-store");
        assert!(h.get(header::ACCESS_CONTROL_ALLOW_ORIGIN).is_none());
    }
}

#[tokio::test]
async fn body_limit_413() {
    let cfg = crate::ConsoleConfig {
        max_body_size: daromadar_types::config::ByteSize::from_bytes(64),
        ..Default::default()
    };
    let app = FakeConsole::with_config(cfg);
    let big = json!({"prompt": "x".repeat(100)});
    let r = call_json(&app, Method::POST, "/api/v1/runs", &big).await;
    assert_eq!(r.status, StatusCode::PAYLOAD_TOO_LARGE);
    assert_eq!(r.code(), "payload_too_large");
    assert!(app.services.calls().is_empty());
}

#[tokio::test]
async fn health_and_meta() {
    let app = FakeConsole::new();
    let r = send(
        &app,
        builder(Method::GET, "/api/v1/health")
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK);
    assert_eq!(
        r.json(),
        json!({"status": "ok"}),
        "no dev_build key in a release build"
    );
    app.services.set_dev_build(true);
    app.services
        .set_health(Health::Degraded(vec![Dependency::Provider]));
    let r = send(
        &app,
        builder(Method::GET, "/api/v1/health")
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(r.json(), json!({"status": "degraded", "dev_build": true}));
    for (h, s) in [
        (Health::Starting, "starting"),
        (Health::Stopping, "stopping"),
    ] {
        app.services.set_health(h);
        let r = send(
            &app,
            builder(Method::GET, "/api/v1/health")
                .body(Body::empty())
                .unwrap(),
        )
        .await;
        assert_eq!(r.json()["status"], s);
    }

    let unauth = send(
        &app,
        builder(Method::GET, "/api/v1/meta")
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(
        unauth.status,
        StatusCode::UNAUTHORIZED,
        "meta needs the token"
    );
    let m = call(&app, Method::GET, "/api/v1/meta").await.json();
    assert_eq!(m["api_version"], 1);
    assert_eq!(m["workspace_id"], app.workspace_id.to_string());
    assert_eq!(m["console_url"], "http://127.0.0.1:3939");
    assert_eq!(m["dev_build"], true);
    assert_eq!(m["schema_versions"]["daromadar"], 9);
}

#[tokio::test]
async fn idempotent_run_create() {
    let app = FakeConsole::new();
    let send_key = |key: &'static str| {
        builder(Method::POST, "/api/v1/runs")
            .header(header::AUTHORIZATION, app.bearer())
            .header(header::CONTENT_TYPE, "application/json")
            .header("Idempotency-Key", key)
            .body(Body::from(r#"{"prompt":"hello","title":"t"}"#))
            .unwrap()
    };
    let first = send(&app, send_key("0190a1b2-c3d4")).await;
    assert_eq!(first.status, StatusCode::CREATED);
    let second = send(&app, send_key("0190a1b2-c3d4")).await;
    assert_eq!(second.status, StatusCode::OK);
    assert_eq!(first.json()["run_id"], second.json()["run_id"]);
    assert_eq!(first.json()["status"], "queued");
    let list = call(&app, Method::GET, "/api/v1/runs").await.json();
    assert_eq!(list["items"].as_array().unwrap().len(), 1, "one run");
    assert!(matches!(
        &app.services.calls()[0],
        FakeCall::Create { idempotency_key: Some(k), .. } if k == "0190a1b2-c3d4"
    ));
    for bad in ["has space", "", "ä"] {
        let req = builder(Method::POST, "/api/v1/runs")
            .header(header::AUTHORIZATION, app.bearer())
            .header(header::CONTENT_TYPE, "application/json")
            .header(
                "Idempotency-Key",
                axum::http::HeaderValue::from_bytes(bad.as_bytes()).unwrap(),
            )
            .body(Body::from(r#"{"prompt":"hello"}"#))
            .unwrap();
        let r = send(&app, req).await;
        assert_eq!(r.status, StatusCode::UNPROCESSABLE_ENTITY, "{bad:?}");
        assert_eq!(r.json()["error"]["details"]["field"], "idempotency_key");
    }
    let long = send(&app, send_key(Box::leak("k".repeat(65).into_boxed_str()))).await;
    assert_eq!(long.status, StatusCode::UNPROCESSABLE_ENTITY);
    let unknown = call_json(
        &app,
        Method::POST,
        "/api/v1/runs",
        &json!({"prompt": "x", "pins": []}),
    )
    .await;
    assert_eq!(unknown.status, StatusCode::UNPROCESSABLE_ENTITY);
    let empty = call(&app, Method::POST, "/api/v1/runs").await;
    assert_eq!(empty.json()["error"]["details"]["field"], "body");
}

#[tokio::test]
async fn runs_list_filters_and_pages() {
    let app = FakeConsole::new();
    let ids: Vec<RunId> = (0..3).map(|_| add_run(&app)).collect();
    app.services
        .update_run(ids[1], |r| r.detail.summary.status = RunStatus::Completed);
    let page1 = call(&app, Method::GET, "/api/v1/runs?limit=2").await.json();
    assert_eq!(
        page1["items"][0]["run_id"],
        ids[2].to_string(),
        "newest first"
    );
    let cursor = page1["next_cursor"].as_str().unwrap().to_owned();
    let page2 = call(
        &app,
        Method::GET,
        &format!("/api/v1/runs?limit=2&cursor={cursor}"),
    )
    .await
    .json();
    assert_eq!(page2["items"].as_array().unwrap().len(), 1);
    assert_eq!(page2["next_cursor"], Value::Null);
    let done = call(
        &app,
        Method::GET,
        "/api/v1/runs?status=completed&origin=interactive&provider=claude",
    )
    .await;
    assert_eq!(done.json()["items"].as_array().unwrap().len(), 1);
    assert!(matches!(
        app.services.calls().last(),
        Some(FakeCall::List(q)) if q.status == Some(RunStatus::Completed) && q.page.limit == 50
    ));
}

#[tokio::test]
async fn runs_list_rejects_bad_queries() {
    let app = FakeConsole::new();
    for (q, field) in [
        ("status=done", "status"),
        ("origin=web", "origin"),
        ("provider=Claude", "provider"),
        ("since_ms=yesterday", "since_ms"),
        ("limit=500", "limit"),
        ("cursor=%2F", "cursor"),
        ("colour=red", "query"),
    ] {
        let r = call(&app, Method::GET, &format!("/api/v1/runs?{q}")).await;
        assert_eq!(r.status, StatusCode::UNPROCESSABLE_ENTITY, "{q}");
        assert_eq!(r.json()["error"]["details"]["field"], field, "{q}");
    }
}

fn notification(app: &FakeConsole, run: RunId, at: i64, trust: TrustLevel) -> NotificationView {
    NotificationView {
        notification_id: app.new_id(),
        run_id: Some(run),
        kind: "notice".into(),
        severity: Severity::Info,
        title: "progress".into(),
        body: "step done".into(),
        trust,
        source_taint: if trust == TrustLevel::Untrusted {
            TaintSet::WEB
        } else {
            TaintSet::EMPTY
        },
        read_state: ReadState::Unread,
        response_state: None,
        created_at_ms: at,
    }
}

#[tokio::test]
async fn run_detail_wait_and_notifications() {
    let app = FakeConsole::new();
    let run = add_run(&app);
    let idle = call(&app, Method::GET, &format!("/api/v1/runs/{run}"))
        .await
        .json();
    assert_eq!(idle["wait"], Value::Null, "a run that waits on nothing");
    assert_eq!(idle["notifications"], json!([]));

    let notes: Vec<_> = (0..104)
        .map(|i| {
            let trust = if i % 2 == 0 {
                TrustLevel::Untrusted
            } else {
                TrustLevel::Daemon
            };
            notification(&app, run, 1_000 + i, trust)
        })
        .collect();
    app.services.update_run(run, |r| {
        r.detail.summary.status = RunStatus::WaitingUser;
        r.detail.wait = Some(WaitView {
            key: "resume:4".into(),
            deadline_ms: None,
        });
        r.detail.notifications = notes.clone();
    });
    let d = call(&app, Method::GET, &format!("/api/v1/runs/{run}"))
        .await
        .json();
    assert_eq!(d["wait"], json!({"key": "resume:4", "deadline_ms": null}));
    let got = d["notifications"].as_array().unwrap();
    assert_eq!(got.len(), 100, "the newest 100");
    assert_eq!(got[0]["created_at_ms"], 1_103);
    assert_eq!(got[99]["created_at_ms"], 1_004);
    assert_eq!(got[1]["trust"], "untrusted");
    assert_eq!(got[1]["source_taint"], json!(["web"]));
    assert_eq!(got[0]["trust"], "daemon");

    app.services.update_run(run, |r| {
        r.detail.wait = Some(WaitView {
            key: "answer:q".into(),
            deadline_ms: Some(9_000),
        });
    });
    let d = call(&app, Method::GET, &format!("/api/v1/runs/{run}"))
        .await
        .json();
    assert_eq!(d["wait"]["deadline_ms"], 9_000);
}

#[tokio::test]
async fn transcript_tool_calls_usage() {
    let app = FakeConsole::new();
    let run = add_run(&app);
    app.services.update_run(run, |r| {
        r.transcript = (1..=5)
            .map(|seq| TranscriptEvent {
                seq,
                turn_no: Some(1),
                attempt: Some(1),
                kind: "assistant_text".into(),
                trust: TrustLevel::Untrusted,
                text: Some(format!("line {seq}")),
                call_id: None,
                approval_id: None,
                artifact_id: None,
                truncated: false,
                created_at_ms: 1,
            })
            .collect();
    });
    let t = call(
        &app,
        Method::GET,
        &format!("/api/v1/runs/{run}/transcript?after_seq=2&limit=2"),
    )
    .await
    .json();
    assert_eq!(t["items"].as_array().unwrap().len(), 2);
    assert_eq!(t["items"][0]["seq"], 3);
    assert_eq!(t["next_after_seq"], 4);
    let rest = call(
        &app,
        Method::GET,
        &format!("/api/v1/runs/{run}/transcript?after_seq=5"),
    )
    .await
    .json();
    assert_eq!(rest, json!({"items": [], "next_after_seq": 5}));
    assert!(matches!(
        app.services.calls().last(),
        Some(FakeCall::Transcript {
            limit: 200,
            after_seq: 5,
            ..
        })
    ));
    let bad = call(
        &app,
        Method::GET,
        &format!("/api/v1/runs/{run}/transcript?limit=0"),
    )
    .await;
    assert_eq!(bad.status, StatusCode::UNPROCESSABLE_ENTITY);

    let calls = call(
        &app,
        Method::GET,
        &format!("/api/v1/runs/{run}/tool-calls?limit=10"),
    )
    .await;
    assert_eq!(calls.json(), json!({"items": [], "next_cursor": null}));
    let usage = call(&app, Method::GET, &format!("/api/v1/runs/{run}/usage"))
        .await
        .json();
    assert_eq!(usage["turns"], json!([]));
    assert_eq!(usage["totals"]["source"], "unavailable");
}

#[tokio::test]
async fn cancel_run() {
    let app = FakeConsole::new();
    let run = add_run(&app);
    let r = call_json(
        &app,
        Method::POST,
        &format!("/api/v1/runs/{run}/cancel"),
        &json!({"reason": "enough"}),
    )
    .await;
    assert_eq!(r.status, StatusCode::ACCEPTED);
    assert_eq!(r.json()["status"], "cancelled");
    assert!(matches!(
        &app.services.calls()[0],
        FakeCall::Cancel { reason: Some(why), with_schedules: false, .. } if why == "enough"
    ));
    let again = call(&app, Method::POST, &format!("/api/v1/runs/{run}/cancel")).await;
    assert_eq!(again.status, StatusCode::CONFLICT);
    assert_eq!(again.json()["error"]["details"]["kind"], "run_terminal");
}

#[tokio::test]
async fn runs_resume_and_cancel_with_schedules() {
    let app = FakeConsole::new();
    let breaker = add_run(&app);
    app.services.update_run(breaker, |r| {
        r.detail.summary.status = RunStatus::WaitingUser;
        r.detail.wait = Some(WaitView {
            key: "resume:2".into(),
            deadline_ms: None,
        });
    });
    let r = call(
        &app,
        Method::POST,
        &format!("/api/v1/runs/{breaker}/resume"),
    )
    .await;
    assert_eq!(r.status, StatusCode::ACCEPTED);
    assert_eq!(r.json()["status"], "running");
    let resumes = |app: &FakeConsole, run: RunId| {
        app.services
            .calls()
            .iter()
            .filter(|c| **c == FakeCall::Resume(run))
            .count()
    };
    assert_eq!(resumes(&app, breaker), 1, "RunService::resume called once");

    // Any other run: a waiting_user run on an answer, a running run, the resumed one again.
    let question = add_run(&app);
    app.services.update_run(question, |r| {
        r.detail.summary.status = RunStatus::WaitingUser;
        r.detail.wait = Some(WaitView {
            key: "answer:q".into(),
            deadline_ms: None,
        });
    });
    for run in [question, breaker, add_run(&app)] {
        let r = call(&app, Method::POST, &format!("/api/v1/runs/{run}/resume")).await;
        assert_eq!(r.status, StatusCode::CONFLICT);
        assert_eq!(r.json()["error"]["code"], "conflict");
        assert_eq!(r.json()["error"]["details"]["kind"], "not_resumable");
    }
    // Another workspace's run in the same store, waiting on a breaker: 404, never 403, and it stays waiting.
    let foreign: RunId = app.new_id();
    let mut theirs = FakeRun::new(app.new_id(), foreign, "theirs", FakeConsole::START_MS);
    theirs.detail.summary.status = RunStatus::WaitingUser;
    theirs.detail.wait = Some(WaitView {
        key: "resume:1".into(),
        deadline_ms: None,
    });
    app.services.insert_run(theirs);
    let r = call(
        &app,
        Method::POST,
        &format!("/api/v1/runs/{foreign}/resume"),
    )
    .await;
    assert_eq!(r.status, StatusCode::NOT_FOUND);
    assert_eq!(r.code(), "not_found");
    let r = call(&app, Method::GET, &format!("/api/v1/runs/{foreign}")).await;
    assert_eq!(r.status, StatusCode::NOT_FOUND);
    assert_eq!(r.code(), "not_found");
    let after = app.services.run(foreign).unwrap();
    assert_eq!(after.detail.summary.status, RunStatus::WaitingUser);
    assert!(after.detail.wait.is_some());
}

#[tokio::test]
async fn answer_uses_notification_id() {
    let app = FakeConsole::new();
    let run = add_run(&app);
    let qid: NotificationId = app.new_id();
    app.services.update_run(run, |r| {
        r.detail.summary.status = RunStatus::WaitingUser;
        r.detail.wait = Some(WaitView {
            key: format!("answer:{qid}"),
            deadline_ms: None,
        });
        r.detail.open_question = Some(OpenQuestion {
            question_id: qid,
            text: "Which file?".into(),
            options: vec![],
            trust: TrustLevel::Daemon,
            asked_at_ms: 1,
            deadline_ms: None,
        });
    });
    let detail = call(&app, Method::GET, &format!("/api/v1/runs/{run}"))
        .await
        .json();
    assert_eq!(detail["open_question"]["question_id"], qid.to_string());
    let stale: NotificationId = app.new_id();
    let r = call_json(
        &app,
        Method::POST,
        &format!("/api/v1/runs/{run}/answer"),
        &json!({"question_id": stale, "text": "a.txt"}),
    )
    .await;
    assert_eq!(r.status, StatusCode::CONFLICT);
    assert_eq!(r.json()["error"]["details"]["kind"], "no_open_question");
    let r = call_json(
        &app,
        Method::POST,
        &format!("/api/v1/runs/{run}/answer"),
        &json!({"question_id": qid, "text": "a.txt"}),
    )
    .await;
    assert_eq!(r.status, StatusCode::ACCEPTED);
    assert!(r.body.is_empty());
    assert!(app.services.calls().contains(&FakeCall::Answer {
        run,
        question_id: qid,
        text: "a.txt".into()
    }));
    assert_eq!(app.services.run(run).unwrap().detail.open_question, None);
    let missing = call_json(
        &app,
        Method::POST,
        &format!("/api/v1/runs/{run}/answer"),
        &json!({"text": "x"}),
    )
    .await;
    assert_eq!(missing.status, StatusCode::UNPROCESSABLE_ENTITY);
}

fn add_approval(app: &FakeConsole, digest: u8) -> (RunId, ApprovalId) {
    let run = add_run(app);
    let id: ApprovalId = app.new_id();
    app.services.insert_approval(
        app.workspace_id,
        approval_fixture(id, run, [digest; 32], FakeConsole::START_MS),
    );
    (run, id)
}

async fn decide(app: &FakeConsole, id: ApprovalId, body: Value) -> Resp {
    call_json(
        app,
        Method::POST,
        &format!("/api/v1/approvals/{id}/decision"),
        &body,
    )
    .await
}

#[tokio::test]
async fn approval_decision_rules() {
    let app = FakeConsole::new();
    let (_, id) = add_approval(&app, 7);
    let stale = decide(
        &app,
        id,
        json!({"decision": "allow_once", "expected_call_digest": digest_text(8)}),
    )
    .await;
    assert_eq!(stale.status, StatusCode::CONFLICT);
    assert_eq!(stale.json()["error"]["details"]["kind"], "digest_mismatch");

    let no_feedback = decide(
        &app,
        id,
        json!({"decision": "deny", "expected_call_digest": digest_text(7)}),
    )
    .await;
    assert_eq!(no_feedback.status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(no_feedback.json()["error"]["details"]["field"], "feedback");
    let null_feedback = decide(
        &app,
        id,
        json!({"decision": "deny", "feedback": null, "expected_call_digest": digest_text(7)}),
    )
    .await;
    assert_eq!(null_feedback.status, StatusCode::UNPROCESSABLE_ENTITY);

    let ok = decide(
        &app,
        id,
        json!({"decision": "allow_once", "expected_call_digest": digest_text(7)}),
    )
    .await;
    assert_eq!(ok.status, StatusCode::OK);
    let body = ok.json();
    assert_eq!(body["approval"]["state"], "approved");
    assert_eq!(
        body["approval"]["decided"]["by_actor_id"],
        app.actor_id.to_string()
    );
    assert!(body["grant_id"].is_string());

    let same = decide(
        &app,
        id,
        json!({"decision": "allow_once", "expected_call_digest": digest_text(7)}),
    )
    .await;
    assert_eq!(same.status, StatusCode::OK, "the same decision repeated");
    assert_eq!(same.json()["approval"], body["approval"]);

    let other = decide(
        &app,
        id,
        json!({"decision": "deny", "feedback": "", "expected_call_digest": digest_text(7)}),
    )
    .await;
    assert_eq!(other.status, StatusCode::CONFLICT);
    let err = other.json();
    assert_eq!(err["error"]["details"]["kind"], "already_decided");
    assert_eq!(
        err["error"]["details"]["approval"]["decided"]["decision"], "allow_once",
        "the winner"
    );

    let expired: ApprovalId = app.new_id();
    let mut card = approval_fixture(expired, add_run(&app), [3; 32], FakeConsole::START_MS);
    card.expires_at_ms = Some(FakeConsole::START_MS + 10);
    app.services.insert_approval(app.workspace_id, card);
    app.clock.advance_ms(10);
    let gone = decide(
        &app,
        expired,
        json!({"decision": "deny", "feedback": "no", "expected_call_digest": digest_text(3)}),
    )
    .await;
    assert_eq!(gone.status, StatusCode::GONE);
    assert_eq!(gone.code(), "expired");

    // Another workspace's card in the same store: 404, never 403, and it stays pending (spec 09 §3.9).
    let foreign_ws: WorkspaceId = app.new_id();
    let foreign_run: RunId = app.new_id();
    app.services.insert_run(FakeRun::new(
        foreign_ws,
        foreign_run,
        "theirs",
        FakeConsole::START_MS,
    ));
    let foreign: ApprovalId = app.new_id();
    app.services.insert_approval(
        foreign_ws,
        approval_fixture(foreign, foreign_run, [7; 32], FakeConsole::START_MS),
    );
    let r = decide(
        &app,
        foreign,
        json!({"decision": "allow_once", "expected_call_digest": digest_text(7)}),
    )
    .await;
    assert_eq!(
        r.status,
        StatusCode::NOT_FOUND,
        "another workspace's approval"
    );
    assert_eq!(r.code(), "not_found");
    let r = call(&app, Method::GET, &format!("/api/v1/approvals/{foreign}")).await;
    assert_eq!(r.status, StatusCode::NOT_FOUND);
    assert_eq!(r.code(), "not_found");
    let all = call(&app, Method::GET, "/api/v1/approvals?state=all")
        .await
        .json();
    assert!(
        all["items"]
            .as_array()
            .unwrap()
            .iter()
            .all(|a| a["approval_id"] != foreign.to_string()),
        "not listed"
    );
    let card = app.services.approval(foreign).unwrap();
    assert_eq!(card.state, ApprovalState::Pending);
    assert!(card.decided.is_none());
}

#[tokio::test]
async fn refused_flags_name_their_milestone() {
    let app = FakeConsole::new();
    let (_, id) = add_approval(&app, 5);
    for decision in ["allow_for_run", "always_allow_scoped"] {
        let r = decide(
            &app,
            id,
            json!({"decision": decision, "expected_call_digest": digest_text(5)}),
        )
        .await;
        assert_eq!(r.status, StatusCode::UNPROCESSABLE_ENTITY, "{decision}");
        let err = r.json();
        assert_eq!(err["error"]["code"], "decision_not_offered");
        assert_eq!(err["error"]["details"]["milestone"], "m4-policy");
        assert!(
            err["error"]["message"]
                .as_str()
                .unwrap()
                .contains("m4-policy")
        );
    }
    assert_eq!(
        app.services.approval(id).unwrap().state,
        ApprovalState::Pending,
        "the approval stays pending"
    );
    assert!(
        !app.services
            .calls()
            .iter()
            .any(|c| matches!(c, FakeCall::Decide { .. })),
        "nothing is written: the service is not called"
    );
}

#[tokio::test]
async fn control_mac_routes_sealed() {
    let app = FakeConsole::new();
    app.services.set_vault_sealed(true);
    let (_, id) = add_approval(&app, 1);
    let r = decide(
        &app,
        id,
        json!({"decision": "allow_once", "expected_call_digest": digest_text(1)}),
    )
    .await;
    assert_eq!(r.status, StatusCode::LOCKED);
    assert_eq!(r.code(), "vault_sealed");
    assert_eq!(
        app.services.approval(id).unwrap().state,
        ApprovalState::Pending
    );
    let r = decide(
        &app,
        id,
        json!({"decision": "deny", "feedback": "not now", "expected_call_digest": digest_text(1)}),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "a deny works while sealed");
    assert_eq!(r.json()["approval"]["decided"]["feedback"], "not now");
    assert!(app.services.calls().contains(&FakeCall::Decide {
        id,
        decision: DecisionKind::Deny
    }));
}

#[tokio::test]
async fn approvals_list_and_get() {
    let app = FakeConsole::new();
    let (run, id) = add_approval(&app, 2);
    let (_, decided) = add_approval(&app, 4);
    decide(
        &app,
        decided,
        json!({"decision": "deny", "feedback": "x", "expected_call_digest": digest_text(4)}),
    )
    .await;
    let pending = call(&app, Method::GET, "/api/v1/approvals").await.json();
    assert_eq!(
        pending["items"].as_array().unwrap().len(),
        1,
        "pending by default"
    );
    assert_eq!(pending["items"][0]["call_digest"], digest_text(2));
    let all = call(&app, Method::GET, "/api/v1/approvals?state=all")
        .await
        .json();
    assert_eq!(all["items"].as_array().unwrap().len(), 2);
    let done = call(&app, Method::GET, "/api/v1/approvals?state=decided")
        .await
        .json();
    assert_eq!(done["items"][0]["state"], "rejected");
    let by_run = call(
        &app,
        Method::GET,
        &format!("/api/v1/approvals?state=all&run_id={run}"),
    )
    .await
    .json();
    assert_eq!(by_run["items"].as_array().unwrap().len(), 1);
    let bad = call(&app, Method::GET, "/api/v1/approvals?state=open").await;
    assert_eq!(bad.json()["error"]["details"]["field"], "state");
    let one = call(&app, Method::GET, &format!("/api/v1/approvals/{id}")).await;
    assert_eq!(one.status, StatusCode::OK);
    assert_eq!(one.json()["approval_id"], id.to_string());
    let missing: ApprovalId = app.new_id();
    assert_eq!(
        call(&app, Method::GET, &format!("/api/v1/approvals/{missing}"))
            .await
            .status,
        StatusCode::NOT_FOUND
    );
}

#[tokio::test]
async fn service_errors_reach_the_wire() {
    let app = FakeConsole::new();
    let run = add_run(&app);
    for (err, status, code) in [
        (
            ServiceError::Unavailable(Dependency::Postgres),
            503,
            "unavailable",
        ),
        (
            ServiceError::Internal {
                error_id: "e-9".into(),
            },
            500,
            "internal",
        ),
        (ServiceError::VaultSealed, 423, "vault_sealed"),
        (
            ServiceError::Conflict(ConflictKind::RunTerminal),
            409,
            "conflict",
        ),
    ] {
        app.services.fail_next(err);
        let r = call(&app, Method::GET, &format!("/api/v1/runs/{run}/usage")).await;
        assert_eq!(r.status.as_u16(), status);
        assert_eq!(r.code(), code);
    }
    app.services.fail_next(ServiceError::Internal {
        error_id: "e-9".into(),
    });
    let r = call(&app, Method::GET, "/api/v1/runs").await;
    assert_eq!(r.json()["error"]["error_id"], "e-9");
}

#[tokio::test]
async fn error_bodies_have_no_input_echo() {
    let app = FakeConsole::new();
    let marker = "SECRETMARKER";
    let run = add_run(&app);
    let cases = [
        call_json(
            &app,
            Method::POST,
            "/api/v1/runs",
            &json!({"prompt": 1, marker: marker}),
        )
        .await,
        call_json(
            &app,
            Method::POST,
            "/api/v1/runs",
            &json!({"prompt": [marker]}),
        )
        .await,
        call(
            &app,
            Method::GET,
            &format!("/api/v1/runs?status={marker}&{marker}=1"),
        )
        .await,
        call(&app, Method::GET, &format!("/api/v1/runs/{marker}")).await,
        call(
            &app,
            Method::GET,
            &format!("/api/v1/runs/{run}/transcript?after_seq={marker}"),
        )
        .await,
        call_json(
            &app,
            Method::POST,
            &format!("/api/v1/runs/{run}/answer"),
            &json!({"question_id": marker, "text": marker}),
        )
        .await,
        call_json(
            &app,
            Method::POST,
            &format!("/api/v1/approvals/{marker}/decision"),
            &json!({"decision": marker, "expected_call_digest": marker}),
        )
        .await,
    ];
    for r in cases {
        assert!(r.status.is_client_error(), "{}", r.status);
        let text = String::from_utf8(r.body).unwrap();
        assert!(!text.contains(marker), "{text}");
    }
}

#[tokio::test]
async fn unknown_routes_bad_ids_and_methods() {
    let app = FakeConsole::new();
    let r = call(&app, Method::GET, "/api/v1/devices/pair/start").await;
    assert_eq!(r.status, StatusCode::NOT_FOUND);
    assert_eq!(r.code(), "not_found");
    let unauth_unknown = send(
        &app,
        builder(Method::GET, "/api/v1/nothing")
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(unauth_unknown.status, StatusCode::NOT_FOUND);
    for (path, field) in [
        ("/api/v1/runs/not-a-uuid", "run_id"),
        ("/api/v1/runs/%FF%FE/usage", "run_id"),
        ("/api/v1/approvals/%FF", "approval_id"),
    ] {
        let r = call(&app, Method::GET, path).await;
        assert_eq!(r.status, StatusCode::UNPROCESSABLE_ENTITY, "{path}");
        assert_eq!(r.json()["error"]["details"]["field"], field, "{path}");
    }
    let missing: RunId = app.new_id();
    assert_eq!(
        call(&app, Method::GET, &format!("/api/v1/runs/{missing}"))
            .await
            .status,
        StatusCode::NOT_FOUND
    );
    let wrong_method = call(&app, Method::DELETE, "/api/v1/runs").await;
    assert_eq!(wrong_method.status, StatusCode::METHOD_NOT_ALLOWED);
    let resume_body = call_json(
        &app,
        Method::POST,
        &format!("/api/v1/runs/{missing}/resume"),
        &json!({"x": 1}),
    )
    .await;
    assert_eq!(
        resume_body.status,
        StatusCode::UNPROCESSABLE_ENTITY,
        "resume takes no fields"
    );
}
