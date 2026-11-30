//! The probe server's perimeter: spec 16 §2.3's checks, in its order, first failure answers.
//!
//! | # | check | failure |
//! |---|---|---|
//! | 1 | path is exactly `/mcp` | 404, empty body |
//! | 2 | method is `POST` | 405, `Allow: POST`, empty body |
//! | 3 | `Host` is `127.0.0.1:<port>` or `localhost:<port>` (ASCII case-insensitive, exact port) | 403, JSON-RPC error without `id`, `-32600` `"forbidden host"` |
//! | 4 | `Origin` absent, or byte-equal to an allowed origin | 403, `-32600` `"forbidden origin"` |
//! | 5 | `Authorization: Bearer <token>` (scheme case-insensitive, one space) equals the server token | 401, `WWW-Authenticate: Bearer error="invalid_token"` (no `resource_metadata`), empty body |
//! | 6 | `Content-Type` media type is `application/json` | 415, empty body |
//! | 7 | body ≤ [`super::MAX_REQUEST_BYTES`], read with a hard limit | 413, empty body |
//! | 8 | body is not a JSON array (batch) | 400, `-32600` `"batching is not supported"` |
//! | 9 | body is valid JSON | 400, `-32700` |
//! | 10 | a notification or response (no `method` with `id`) | 202, empty body |
//! | 11 | otherwise | forwarded to rmcp |
//!
//! Every response carries `Cache-Control: no-store` (and `X-Accel-Buffering: no` on SSE); the
//! perimeter never sets `Mcp-Session-Id` and ignores an inbound one. Unlike production, rejected
//! requests are logged (with `Authorization` redacted), because the probes read them.
//!
//! The probe server has one token and no token store, so production's 503 (`CredentialLookupError`)
//! cannot occur.

use axum::body::Body;
use axum::http::{HeaderMap, HeaderName, HeaderValue, Method, StatusCode, header};
use axum::response::Response;

use super::log::AuthSeen;
use super::{MCP_PATH, ProbeToken};

/// The media type check 6 requires.
const JSON_MEDIA_TYPE: &str = "application/json";

/// JSON-RPC `-32600` (invalid request), the code of checks 3, 4 and 8.
const INVALID_REQUEST: i64 = -32600;

/// JSON-RPC `-32700` (parse error), the code of check 9.
const PARSE_ERROR: i64 = -32700;

/// The first failing perimeter check, or the 202 short-cut of check 10.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Rejection {
    /// Check 1: 404.
    NotFound,
    /// Check 2: 405 with `Allow: POST`.
    MethodNotAllowed,
    /// Check 3: 403 `"forbidden host"`.
    ForbiddenHost,
    /// Check 4: 403 `"forbidden origin"`.
    ForbiddenOrigin,
    /// Check 5: 401 with `WWW-Authenticate: Bearer error="invalid_token"`.
    Unauthorized,
    /// Check 6: 415.
    UnsupportedMediaType,
    /// Check 7: 413.
    TooLarge,
    /// Check 8: 400 `-32600` `"batching is not supported"`.
    Batch,
    /// Check 9: 400 `-32700`.
    ParseError,
    /// Check 10: 202, empty body (a notification or a response; `notifications/cancelled` is
    /// logged like everything else, which is what PR-16-12 reads).
    Accepted,
}

impl Rejection {
    /// The HTTP status of this outcome.
    pub const fn status(self) -> u16 {
        match self {
            Self::NotFound => 404,
            Self::MethodNotAllowed => 405,
            Self::ForbiddenHost | Self::ForbiddenOrigin => 403,
            Self::Unauthorized => 401,
            Self::UnsupportedMediaType => 415,
            Self::TooLarge => 413,
            Self::Batch | Self::ParseError => 400,
            Self::Accepted => 202,
        }
    }
}

/// What the perimeter compares against.
#[derive(Debug, Clone)]
pub struct PerimeterConfig {
    /// The bound port (check 3 requires the exact port).
    pub port: u16,
    /// The server token (check 5).
    pub token: ProbeToken,
    /// Accepted `Origin` values (check 4).
    pub allowed_origins: Vec<String>,
    /// Body limit (check 7).
    pub max_request_bytes: usize,
}

/// Checks 1–6 on the request head.
///
/// # Errors
///
/// Returns the first failing check.
pub fn check_head(
    config: &PerimeterConfig,
    method: &Method,
    path: &str,
    headers: &HeaderMap,
) -> Result<(), Rejection> {
    if path != MCP_PATH {
        return Err(Rejection::NotFound);
    }
    if method != Method::POST {
        return Err(Rejection::MethodNotAllowed);
    }
    let host = single(headers, &header::HOST).and_then(|v| v.to_str().ok());
    if headers.get_all(header::HOST).iter().count() > 1 || !host_allowed(host, config.port) {
        return Err(Rejection::ForbiddenHost);
    }
    let origins = headers.get_all(header::ORIGIN).iter().count();
    let origin = single(headers, &header::ORIGIN).map(HeaderValue::as_bytes);
    if origins > 1 || !origin_allowed(origin, &config.allowed_origins) {
        return Err(Rejection::ForbiddenOrigin);
    }
    if bearer_of(headers, &config.token) != AuthSeen::Valid {
        return Err(Rejection::Unauthorized);
    }
    let media_type = single(headers, &header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .map(|v| v.split(';').next().unwrap_or_default().trim());
    if !media_type.is_some_and(|m| m.eq_ignore_ascii_case(JSON_MEDIA_TYPE)) {
        return Err(Rejection::UnsupportedMediaType);
    }
    Ok(())
}

/// The value of a header that is present exactly once.
fn single<'a>(headers: &'a HeaderMap, name: &HeaderName) -> Option<&'a HeaderValue> {
    let mut values = headers.get_all(name).iter();
    let first = values.next()?;
    values.next().is_none().then_some(first)
}

/// Check 5's classification of a request's `Authorization` headers (two or more are
/// [`AuthSeen::Malformed`]).
pub fn bearer_of(headers: &HeaderMap, token: &ProbeToken) -> AuthSeen {
    let count = headers.get_all(header::AUTHORIZATION).iter().count();
    match count {
        0 => AuthSeen::Missing,
        1 => classify_bearer(
            headers
                .get(header::AUTHORIZATION)
                .map(HeaderValue::as_bytes),
            token,
        ),
        _ => AuthSeen::Malformed,
    }
}

/// Checks 7–10 on the body bytes (already read with the hard limit of check 7).
///
/// # Errors
///
/// Returns the first failing check, or [`Rejection::Accepted`] for a notification or response.
pub fn check_body(config: &PerimeterConfig, body: &[u8]) -> Result<(), Rejection> {
    if body.len() > config.max_request_bytes {
        return Err(Rejection::TooLarge);
    }
    if body.iter().find(|b| !b.is_ascii_whitespace()) == Some(&b'[') {
        return Err(Rejection::Batch);
    }
    let value: serde_json::Value =
        serde_json::from_slice(body).map_err(|_| Rejection::ParseError)?;
    let is_request = value
        .as_object()
        .is_some_and(|o| o.contains_key("method") && o.contains_key("id"));
    if is_request {
        Ok(())
    } else {
        Err(Rejection::Accepted)
    }
}

/// Check 3: `127.0.0.1:<port>` or `localhost:<port>`, ASCII case-insensitive, exact port.
pub fn host_allowed(host: Option<&str>, port: u16) -> bool {
    let Some(host) = host else { return false };
    let host = host.to_ascii_lowercase();
    host == format!("127.0.0.1:{port}") || host == format!("localhost:{port}")
}

/// Check 4: absent, or byte-equal to an entry of `allowed`.
pub fn origin_allowed(origin: Option<&[u8]>, allowed: &[String]) -> bool {
    origin.is_none_or(|o| allowed.iter().any(|a| a.as_bytes() == o))
}

/// Check 5's classification: `Bearer` (scheme case-insensitive) + exactly one space + token, compared
/// in constant time against the server token.
pub fn classify_bearer(header: Option<&[u8]>, token: &ProbeToken) -> AuthSeen {
    const SCHEME: &[u8] = b"bearer ";
    let Some(value) = header else {
        return AuthSeen::Missing;
    };
    let Some((scheme, presented)) = value.split_at_checked(SCHEME.len()) else {
        return AuthSeen::Malformed;
    };
    let well_formed = scheme.eq_ignore_ascii_case(SCHEME)
        && !presented.is_empty()
        && !presented.iter().any(u8::is_ascii_whitespace);
    if !well_formed {
        AuthSeen::Malformed
    } else if constant_time_eq(presented, token.expose().as_bytes()) {
        AuthSeen::Valid
    } else {
        AuthSeen::Wrong
    }
}

/// Byte equality whose time depends only on the lengths (the token length is public: 48).
fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

/// The response for a rejection (status, headers and body as in the module table), with
/// `Cache-Control: no-store`.
pub fn rejection_response(rejection: Rejection) -> Response {
    let body = match rejection {
        Rejection::ForbiddenHost => jsonrpc_error(INVALID_REQUEST, "forbidden host"),
        Rejection::ForbiddenOrigin => jsonrpc_error(INVALID_REQUEST, "forbidden origin"),
        Rejection::Batch => jsonrpc_error(INVALID_REQUEST, "batching is not supported"),
        Rejection::ParseError => jsonrpc_error(PARSE_ERROR, "parse error"),
        _ => None,
    };
    let mut response = match &body {
        Some(text) => Response::new(Body::from(text.clone())),
        None => Response::new(Body::empty()),
    };
    *response.status_mut() =
        StatusCode::from_u16(rejection.status()).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
    let headers = response.headers_mut();
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    if body.is_some() {
        headers.insert(
            header::CONTENT_TYPE,
            HeaderValue::from_static(JSON_MEDIA_TYPE),
        );
    }
    match rejection {
        Rejection::MethodNotAllowed => {
            headers.insert(header::ALLOW, HeaderValue::from_static("POST"));
        }
        Rejection::Unauthorized => {
            headers.insert(
                header::WWW_AUTHENTICATE,
                HeaderValue::from_static("Bearer error=\"invalid_token\""),
            );
        }
        _ => {}
    }
    response
}

/// A JSON-RPC error object without `id` (spec 16 §2.3: "JSON-RPC error without `id`").
fn jsonrpc_error(code: i64, message: &str) -> Option<String> {
    Some(
        serde_json::json!({"jsonrpc": "2.0", "error": {"code": code, "message": message}})
            .to_string(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn host_check_is_exact_port_and_case_insensitive() {
        assert!(host_allowed(Some("127.0.0.1:4000"), 4000));
        assert!(host_allowed(Some("LOCALHOST:4000"), 4000));
        assert!(!host_allowed(Some("127.0.0.1:4001"), 4000));
        assert!(!host_allowed(Some("127.0.0.1"), 4000));
        assert!(!host_allowed(Some("evil.example:4000"), 4000));
        assert!(!host_allowed(None, 4000));
    }

    #[test]
    fn origin_check_allows_absent_and_listed_only() {
        assert!(origin_allowed(None, &[]));
        assert!(!origin_allowed(Some(b"http://evil.example"), &[]));
        let allowed = vec!["http://127.0.0.1:3939".to_owned()];
        assert!(origin_allowed(Some(b"http://127.0.0.1:3939"), &allowed));
        assert!(!origin_allowed(Some(b"http://127.0.0.1:3939/"), &allowed));
    }

    fn config() -> PerimeterConfig {
        PerimeterConfig {
            port: 4000,
            token: ProbeToken::from_bytes(&[7; 32]),
            allowed_origins: vec!["http://127.0.0.1:3939".to_owned()],
            max_request_bytes: 32,
        }
    }

    fn good_headers(config: &PerimeterConfig) -> HeaderMap {
        let mut headers = HeaderMap::new();
        headers.insert(header::HOST, HeaderValue::from_static("127.0.0.1:4000"));
        let bearer = format!("Bearer {}", config.token.expose());
        headers.insert(header::AUTHORIZATION, bearer.parse().unwrap());
        headers.insert(
            header::CONTENT_TYPE,
            HeaderValue::from_static("Application/JSON; charset=utf-8"),
        );
        headers
    }

    #[test]
    fn head_checks_run_in_spec_order() {
        let config = config();
        let ok = good_headers(&config);
        assert_eq!(check_head(&config, &Method::POST, "/mcp", &ok), Ok(()));
        assert_eq!(
            check_head(&config, &Method::GET, "/other", &HeaderMap::new()),
            Err(Rejection::NotFound)
        );
        assert_eq!(
            check_head(&config, &Method::GET, "/mcp", &HeaderMap::new()),
            Err(Rejection::MethodNotAllowed)
        );
        assert_eq!(
            check_head(&config, &Method::POST, "/mcp", &HeaderMap::new()),
            Err(Rejection::ForbiddenHost)
        );
        let mut two_hosts = ok.clone();
        two_hosts.append(header::HOST, HeaderValue::from_static("127.0.0.1:4000"));
        assert_eq!(
            check_head(&config, &Method::POST, "/mcp", &two_hosts),
            Err(Rejection::ForbiddenHost)
        );
        let mut origin = ok.clone();
        origin.insert(
            header::ORIGIN,
            HeaderValue::from_static("http://evil.example"),
        );
        assert_eq!(
            check_head(&config, &Method::POST, "/mcp", &origin),
            Err(Rejection::ForbiddenOrigin)
        );
        origin.insert(
            header::ORIGIN,
            HeaderValue::from_static("http://127.0.0.1:3939"),
        );
        assert_eq!(check_head(&config, &Method::POST, "/mcp", &origin), Ok(()));
        let mut no_auth = ok.clone();
        no_auth.remove(header::AUTHORIZATION);
        assert_eq!(
            check_head(&config, &Method::POST, "/mcp", &no_auth),
            Err(Rejection::Unauthorized)
        );
        let mut text = ok;
        text.insert(header::CONTENT_TYPE, HeaderValue::from_static("text/plain"));
        assert_eq!(
            check_head(&config, &Method::POST, "/mcp", &text),
            Err(Rejection::UnsupportedMediaType)
        );
    }

    #[test]
    fn bearer_classification_follows_check_5() {
        let token = ProbeToken::from_bytes(&[7; 32]);
        let valid = format!("Bearer {}", token.expose());
        assert_eq!(
            classify_bearer(Some(valid.as_bytes()), &token),
            AuthSeen::Valid
        );
        let lower = format!("bearer {}", token.expose());
        assert_eq!(
            classify_bearer(Some(lower.as_bytes()), &token),
            AuthSeen::Valid
        );
        let two_spaces = format!("Bearer  {}", token.expose());
        assert_eq!(
            classify_bearer(Some(two_spaces.as_bytes()), &token),
            AuthSeen::Malformed
        );
        assert_eq!(
            classify_bearer(Some(b"Bearer"), &token),
            AuthSeen::Malformed
        );
        assert_eq!(
            classify_bearer(Some(b"Bearer "), &token),
            AuthSeen::Malformed
        );
        assert_eq!(
            classify_bearer(Some(b"Basic abc"), &token),
            AuthSeen::Malformed
        );
        assert_eq!(
            classify_bearer(Some(b"Bearer dmcp_x"), &token),
            AuthSeen::Wrong
        );
        let other = format!("Bearer {}", ProbeToken::from_bytes(&[8; 32]).expose());
        assert_eq!(
            classify_bearer(Some(other.as_bytes()), &token),
            AuthSeen::Wrong
        );
        assert_eq!(classify_bearer(None, &token), AuthSeen::Missing);
        let mut twice = HeaderMap::new();
        twice.append(header::AUTHORIZATION, valid.parse().unwrap());
        twice.append(header::AUTHORIZATION, valid.parse().unwrap());
        assert_eq!(bearer_of(&twice, &token), AuthSeen::Malformed);
    }

    #[test]
    fn body_checks_run_in_spec_order() {
        let config = config();
        assert_eq!(check_body(&config, br#"{"id":1,"method":"m"}"#), Ok(()));
        assert_eq!(check_body(&config, &[b' '; 33]), Err(Rejection::TooLarge));
        assert_eq!(check_body(&config, b" [1]"), Err(Rejection::Batch));
        assert_eq!(check_body(&config, b"{nope"), Err(Rejection::ParseError));
        assert_eq!(
            check_body(&config, br#"{"method":"m"}"#),
            Err(Rejection::Accepted)
        );
        assert_eq!(
            check_body(&config, br#"{"id":1,"result":{}}"#),
            Err(Rejection::Accepted)
        );
    }

    #[test]
    fn rejection_responses_carry_the_spec_headers_and_bodies() {
        let r = rejection_response(Rejection::Unauthorized);
        assert_eq!(r.status(), 401);
        assert_eq!(
            r.headers()["www-authenticate"],
            "Bearer error=\"invalid_token\""
        );
        assert_eq!(r.headers()["cache-control"], "no-store");
        let r = rejection_response(Rejection::MethodNotAllowed);
        assert_eq!(r.headers()["allow"], "POST");
        for rejection in [
            Rejection::NotFound,
            Rejection::MethodNotAllowed,
            Rejection::ForbiddenHost,
            Rejection::ForbiddenOrigin,
            Rejection::Unauthorized,
            Rejection::UnsupportedMediaType,
            Rejection::TooLarge,
            Rejection::Batch,
            Rejection::ParseError,
            Rejection::Accepted,
        ] {
            let r = rejection_response(rejection);
            assert_eq!(r.status().as_u16(), rejection.status(), "{rejection:?}");
            assert!(!r.headers().contains_key("mcp-session-id"));
        }
    }

    #[test]
    fn statuses_follow_spec_16_section_2_3() {
        assert_eq!(Rejection::NotFound.status(), 404);
        assert_eq!(Rejection::MethodNotAllowed.status(), 405);
        assert_eq!(Rejection::ForbiddenOrigin.status(), 403);
        assert_eq!(Rejection::Unauthorized.status(), 401);
        assert_eq!(Rejection::Accepted.status(), 202);
    }
}
