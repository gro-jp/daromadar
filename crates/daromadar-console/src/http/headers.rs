//! Security headers on every response (spec 09 §2.2) and the sensitive-header marking.

use axum::extract::Request;
use axum::http::{HeaderMap, HeaderName, HeaderValue, header};
use axum::middleware::Next;
use axum::response::Response;

/// The exact `Content-Security-Policy` of spec 09 §2.2.
pub(crate) const CSP: &str = "default-src 'self'; script-src 'self'; style-src 'self'; img-src 'self' data:; \
                       connect-src 'self'; font-src 'self'; object-src 'none'; base-uri 'none'; \
                       form-action 'self'; frame-ancestors 'none'";

/// `Permissions-Policy` of spec 09 §2.2.
pub(crate) const PERMISSIONS_POLICY: &str =
    "camera=(), microphone=(), geolocation=(), clipboard-read=()";

/// The re-authentication header of spec 09 §3.6.
pub(crate) const X_DAROMADAR_REAUTH: HeaderName = HeaderName::from_static("x-daromadar-reauth");

/// Headers marked sensitive for every request and response (spec 09 §2.2, decision 56).
pub(crate) fn sensitive_headers() -> [HeaderName; 4] {
    [
        header::AUTHORIZATION,
        header::COOKIE,
        header::SET_COOKIE,
        X_DAROMADAR_REAUTH,
    ]
}

/// Sets the spec 09 §2.2 headers. Every response at M2 is dynamic, so all carry `Cache-Control: no-store`
/// (the `immutable` static files arrive with `m7-console`). No CORS header is ever sent.
pub(crate) fn apply(headers: &mut HeaderMap) {
    let fixed = [
        (header::CONTENT_SECURITY_POLICY, CSP),
        (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
        (header::X_FRAME_OPTIONS, "DENY"),
        (header::REFERRER_POLICY, "no-referrer"),
        (
            HeaderName::from_static("cross-origin-opener-policy"),
            "same-origin",
        ),
        (
            HeaderName::from_static("cross-origin-resource-policy"),
            "same-origin",
        ),
        (
            HeaderName::from_static("permissions-policy"),
            PERMISSIONS_POLICY,
        ),
        (header::CACHE_CONTROL, "no-store"),
    ];
    for (name, value) in fixed {
        headers.insert(name, HeaderValue::from_static(value));
    }
}

/// Middleware: the security headers on the inner response.
pub(crate) async fn security_headers(req: Request, next: Next) -> Response {
    let mut response = next.run(req).await;
    apply(response.headers_mut());
    response
}
