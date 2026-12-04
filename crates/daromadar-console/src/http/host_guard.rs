//! The Host guard, the DNS-rebinding defence on every route (spec 09 §2.1, spec 14 INV-15).
//!
//! `Host` must be `127.0.0.1:<port>`, `localhost:<port>` or `[::1]:<port>`. The canonical form passes; the other
//! two get `308` to the same path on `http://127.0.0.1:<port>`, before any cookie could be set; anything else,
//! a missing `Host` included, gets `421 Misdirected Request` with an empty body.

use super::headers;
use axum::body::Body;
use axum::extract::{Request, State};
use axum::http::{HeaderValue, StatusCode, header};
use axum::middleware::Next;
use axum::response::Response;

/// What the guard does with one `Host` value.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum HostVerdict {
    /// `127.0.0.1:<port>`.
    Canonical,
    /// `localhost:<port>` or `[::1]:<port>`: redirect to the canonical origin.
    Redirect,
    /// Anything else: 421.
    Misdirected,
}

/// Judges a `Host` value against the console's port (ASCII case-insensitive, as host names are).
pub(crate) fn judge(host: Option<&str>, port: u16) -> HostVerdict {
    let Some(host) = host else {
        return HostVerdict::Misdirected;
    };
    let host = host.to_ascii_lowercase();
    let port = port.to_string();
    let Some((name, given_port)) = host.rsplit_once(':') else {
        return HostVerdict::Misdirected;
    };
    if given_port != port {
        return HostVerdict::Misdirected;
    }
    match name {
        "127.0.0.1" => HostVerdict::Canonical,
        "localhost" | "[::1]" => HostVerdict::Redirect,
        _ => HostVerdict::Misdirected,
    }
}

/// Middleware: applies [`judge`] to the request's `Host` header. Its own answers carry the security headers too.
pub(crate) async fn host_guard(State(port): State<u16>, req: Request, next: Next) -> Response {
    let host = req
        .headers()
        .get(header::HOST)
        .and_then(|v| v.to_str().ok());
    let mut response = match judge(host, port) {
        HostVerdict::Canonical => return next.run(req).await,
        HostVerdict::Redirect => {
            let path = req.uri().path_and_query().map_or("/", |p| p.as_str());
            let location = HeaderValue::try_from(format!("http://127.0.0.1:{port}{path}"))
                .unwrap_or_else(|_| HeaderValue::from_static("/"));
            let mut r = Response::new(Body::empty());
            *r.status_mut() = StatusCode::PERMANENT_REDIRECT;
            r.headers_mut().insert(header::LOCATION, location);
            r
        }
        HostVerdict::Misdirected => {
            let mut r = Response::new(Body::empty());
            *r.status_mut() = StatusCode::MISDIRECTED_REQUEST;
            r
        }
    };
    headers::apply(response.headers_mut());
    response
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn host_values() {
        use HostVerdict::*;
        for (host, verdict) in [
            (Some("127.0.0.1:3939"), Canonical),
            (Some("localhost:3939"), Redirect),
            (Some("LOCALHOST:3939"), Redirect),
            (Some("[::1]:3939"), Redirect),
            (Some("127.0.0.1"), Misdirected),
            (Some("127.0.0.1:3940"), Misdirected),
            (Some("evil.example:3939"), Misdirected),
            (Some("127.0.0.1.evil.example:3939"), Misdirected),
            (Some("[::ffff:127.0.0.1]:3939"), Misdirected),
            (Some("127.0.0.2:3939"), Misdirected),
            (Some(""), Misdirected),
            (None, Misdirected),
        ] {
            assert_eq!(judge(host, 3939), verdict, "{host:?}");
        }
    }
}
